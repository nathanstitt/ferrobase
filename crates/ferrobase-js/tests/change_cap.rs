//! The cap on the change bytes of one transaction (`writes.maxChangeBytes`) in server code: the write that is over it
//! throws a `FerrobaseError` with the code `write_too_large`, whose message has the count and the cap, and a job that
//! does not catch it fails with that code.
//!
//! Test rules: no sleep, no poll, no time bound; `HANG_GUARD` is a failure path only. The pool and the writer share a
//! held timer: no limit comes by real time.
use crate::data_support;
use crate::support;

use std::sync::{Arc, mpsc};

use ferrobase_data::{CollectionName, Database, Durability, Op, Options, PackageName, Row, Schema, Value, test_id};
use ferrobase_js::{CallError, Pool};
use serde_json::json;
use support::{TestTimer, bundle, shared_settings, tokio_runtime, within_guard};

/// The cap: 2 MiB.
const CAP: u64 = 2 * 1024 * 1024;
/// The job id of the tests: a ULID, as the id of each row of `_jobs` is.
const JOB: &str = "01JKDE1ETEMEM0RY0000000000";

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "items": {
            "fields": { "body": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "seen": {
            "fields": { "error": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const CODE: &str = "
import { jobs, db } from 'ferrobase:server'
const wipe = (ids) => db.transaction(async (tx) => {
    await tx.batch(ids.map((id) => ({ delete: 'notes/items', id })))
})
jobs.define('caught', async ({ payload }) => {
    try {
        await wipe(payload)
    } catch (error) {
        await db.create('notes/seen', { error: `${error.name} ${error.code} ${error.message}` })
        return
    }
    throw new Error('the batch did not fail')
})
jobs.define('uncaught', async ({ payload }) => {
    await wipe(payload)
})
";

struct Fx {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    runtime: tokio::runtime::Runtime,
    ids: Vec<String>,
}

fn name(collection: &str) -> CollectionName {
    CollectionName::parse(&format!("notes/{collection}")).unwrap()
}

impl Fx {
    /// 30 items of 100 KiB, each in its own write: 3 MiB, over the cap in one transaction.
    fn new() -> Fx {
        let schema = Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap();
        let pool = Pool::start_with_timer(bundle(CODE), Arc::new(schema.clone()), shared_settings(1, 8), TestTimer::held())
            .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
        let dir = ferrobase_testlog::private_tempdir();
        let options = Options { durability: Durability::Off, hook_timer: TestTimer::held(), max_change_bytes: CAP, ..Options::default() };
        let db = Database::open(&dir.path().join("data"), schema.clone(), options).unwrap();
        let ddl = data_support::ddl(&schema);
        db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
        let db = Arc::new(db);
        pool.attach(db.clone());
        let ids: Vec<String> = (0..30).map(|n| test_id(&format!("n{n}"))).collect();
        for id in &ids {
            let row = Row::from([("id".to_string(), Value::Text(id.clone())), ("body".to_string(), Value::Text("x".repeat(100 * 1024)))]);
            db.system_write(vec![Op::Insert { collection: name("items"), row }], |_| Ok(())).unwrap();
        }
        Fx { _dir: dir, db, pool, runtime: tokio_runtime(), ids }
    }

    fn job(&self, job: &'static str) -> Result<String, CallError> {
        let (sender, receiver) = mpsc::channel();
        let pool = self.pool.clone();
        let payload = json!(self.ids).to_string();
        ferrobase_log::spawn_on(self.runtime.handle(), async move {
            let _ = sender.send(pool.run_job_for_tests(JOB, job, &payload).await);
        });
        within_guard(&receiver, "the end of the job")
    }

    fn texts(&self, sql: &'static str) -> Vec<String> {
        self.db.read_for_tests(move |conn| conn.prepare(sql)?.query_map([], |row| row.get(0))?.collect::<Result<Vec<String>, _>>()).unwrap()
    }
}

#[test]
fn server_code_catches_write_too_large_and_nothing_of_the_batch_is_stored() {
    let fx = Fx::new();
    let result = fx.job("caught");
    assert!(result.is_ok(), "the job failed: {result:?}");
    let seen = fx.texts("SELECT error FROM notes_seen");
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(seen[0].starts_with("FerrobaseError write_too_large "), "{seen:?}");
    assert!(seen[0].contains("writes.maxChangeBytes") && seen[0].contains("2097152"), "the count and the cap: {seen:?}");
    assert_eq!(fx.texts("SELECT id FROM notes_items").len(), 30, "nothing of the batch is stored");
}

#[test]
fn a_job_that_does_not_catch_write_too_large_fails_with_it() {
    let fx = Fx::new();
    let error = fx.job("uncaught").expect_err("the batch is over the cap");
    assert!(format!("{error:?}").contains("write_too_large"), "{error:?}");
    assert_eq!(fx.texts("SELECT id FROM notes_items").len(), 30, "nothing of the batch is stored");
}
