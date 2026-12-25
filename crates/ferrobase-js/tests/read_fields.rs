//! `fields` of `db.find` of `ferrobase:server` against the memory limit of a call (lane g123): a find of large rows that
//! lists only a small field fits in a call where the same find with every field runs out of memory.
//!
//! Test rules: no sleep and no bound on elapsed time; `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::events;
use crate::support;

use std::sync::Arc;

use ferrobase_data::{Authority, CollectionName, Database, Durability, Op, Options, PackageName, Row, Schema, Value, test_id};
use ferrobase_js::{CallError, Pool, PoolSettings};
use serde_json::{Value as Json, json};
use support::{TestTimer, bundle, tokio_runtime, within_guard};

/// One collection whose rows each have a small title and a large body; every row is readable.
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "body": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The rows of the proof, and the bytes of the body of each.
const ROWS: usize = 100;
const BODY_BYTES: usize = 1 << 20;
/// The rows of one seed write.
const ROWS_PER_WRITE: usize = 10;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("notes/notes").unwrap()
}

fn note(index: usize, body: &str) -> Op {
    let row: Row = [
        ("id".to_string(), Value::Text(test_id(&format!("n{index}")))),
        ("title".to_string(), Value::Text(format!("t{index}"))),
        ("body".to_string(), Value::Text(body.to_string())),
    ]
    .into();
    Op::Insert { collection: notes(), row }
}

const PRELUDE: &str = "import { hooks, jobs, db } from 'ferrobase:server'
hooks.before('notes/notes', 'create', async () => {})
";

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
}

/// The server of the tests: a pool whose shared calls have `support::CALL_MEMORY` (16 MiB), on a database in a private
/// temporary directory.
fn server(body: &str) -> Server {
    events::start();
    let timer = TestTimer::held();
    let settings = PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: support::CALL_MEMORY,
        shared_thread_memory_bytes: 4 * support::CALL_MEMORY,
        after_calls: 4,
        ..PoolSettings::default()
    };
    let pool = match Pool::start_with_timer(bundle(&format!("{PRELUDE}{body}")), Arc::new(schema()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options {
        durability: Durability::Off,
        on_commit: Box::new(pool.after_listener()),
        hook_timer: timer.clone(),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    Server { _dir: dir, db, pool }
}

impl Server {
    /// The result of the job `name`, with no payload, as JSON.
    fn ran(&self, name: &str) -> Result<Json, CallError> {
        let runtime = tokio_runtime();
        let (sender, receiver) = std::sync::mpsc::channel();
        let (pool, name_text) = (self.pool.clone(), name.to_string());
        ferrobase_log::spawn_on(runtime.handle(), async move {
            let _ = sender.send(pool.run_for_tests(&name_text, "null").await);
        });
        within_guard(&receiver, &format!("the end of the job {name}")).map(|text| serde_json::from_str(&text).unwrap_or(Json::String(text)))
    }
}

/// g123 proof: 100 rows with a body of 1 MiB. A find with fields ['title'] in a call of 16 MiB gives 100 titles and no
/// body; the same find with no fields ends the call out of memory (the reason for this lane).
#[test]
fn a_find_with_fields_reads_100_titles_where_a_full_find_runs_out_of_memory() {
    let server = server(
        "jobs.define('titles', async () => {
    const rows = await db.find('notes/notes', { fields: ['title'] })
    return [rows.length, rows.filter((r) => 'body' in r).length, rows.every((r) => r.title.startsWith('t'))]
})
jobs.define('full', async () => {
    await db.find('notes/notes')
    return 'alive'
})
",
    );
    let body = "x".repeat(BODY_BYTES);
    for first in (0..ROWS).step_by(ROWS_PER_WRITE) {
        server.db.write_as(&Authority::Full, (first..first + ROWS_PER_WRITE).map(|index| note(index, &body)).collect()).unwrap();
    }
    assert_eq!(server.ran("titles"), Ok(json!([ROWS, 0, true])));
    assert_eq!(server.ran("full"), Err(CallError::OutOfMemory));
}

/// g123 Task 7: the same 100 rows of 1 MiB. A find with `maxBytes` of 4 MiB stops before it copies the fifth row and
/// throws a catchable `result_too_large` that names `maxBytes`, so the call does not run out of memory; with
/// `fields: ['title']` the same bound holds all 100 rows.
#[test]
fn a_find_with_max_bytes_is_result_too_large_and_not_out_of_memory() {
    let server = server(
        "jobs.define('bounded', async () => {
    try { await db.find('notes/notes', { maxBytes: 4 << 20 }) } catch (e) { return [e.code, e.message.includes('maxBytes')] }
    return 'no error'
})
jobs.define('titles', async () => {
    const rows = await db.find('notes/notes', { fields: ['title'], maxBytes: 4 << 20 })
    return [rows.length, rows.filter((r) => 'body' in r).length]
})
",
    );
    let body = "x".repeat(BODY_BYTES);
    for first in (0..ROWS).step_by(ROWS_PER_WRITE) {
        server.db.write_as(&Authority::Full, (first..first + ROWS_PER_WRITE).map(|index| note(index, &body)).collect()).unwrap();
    }
    assert_eq!(server.ran("bounded"), Ok(json!(["result_too_large", true])));
    assert_eq!(server.ran("titles"), Ok(json!([ROWS, 0])));
}
