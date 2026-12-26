//! `fields` and the byte bounds of `db.find` and `db.get` of `ferrobase:server` against the memory limit of a call (lane
//! g123): a find of large rows that lists only a small field fits in the call; the same find with every field throws the
//! catchable `result_too_large` of the default bound, where with no bound it runs out of memory.
//!
//! Test rules: no sleep and no bound on elapsed time; `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::events;
use crate::support;

use std::sync::Arc;

use ferrobase_data::{Authority, CollectionName, Database, Durability, Op, Options, PackageName, Row, Schema, Value, test_id};
use ferrobase_js::{CallError, Pool, PoolSettings, RuntimeSettings};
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
        },
        "marks": {
            "fields": { "seen": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {} }
        },
        "links": {
            "fields": { "note": { "type": "relation", "target": "notes", "onDelete": "cascade", "required": false } },
            "indexes": [{ "fields": ["note"], "unique": false }],
            "rules": { "read": {}, "create": {} }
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

pub(crate) fn note(index: usize, body: &str) -> Op {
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

pub(crate) struct Server {
    _dir: tempfile::TempDir,
    pub(crate) db: Arc<Database>,
    pool: Arc<Pool>,
}

/// The server of the tests: a pool whose shared calls and write runtimes have `support::CALL_MEMORY` (16 MiB), on a
/// database in a private temporary directory.
pub(crate) fn server(body: &str) -> Server {
    server_with_runtime_memory(support::CALL_MEMORY, body)
}

/// [`server`] whose write runtimes have `runtime_memory` bytes; the shared calls keep `support::CALL_MEMORY`.
fn server_with_runtime_memory(runtime_memory: usize, body: &str) -> Server {
    server_of(schema, runtime_memory, &format!("{PRELUDE}{body}"))
}

/// The server of the whole module `source` on the schema that `schema` gives.
fn server_of(schema: fn() -> Schema, runtime_memory: usize, source: &str) -> Server {
    events::start();
    let timer = TestTimer::held();
    let settings = PoolSettings {
        runtime: RuntimeSettings { memory_bytes: runtime_memory, ..RuntimeSettings::default() },
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: support::CALL_MEMORY,
        shared_thread_memory_bytes: 4 * support::CALL_MEMORY,
        after_calls: 4,
        ..PoolSettings::default()
    };
    let pool = match Pool::start_with_timer(bundle(source), Arc::new(schema()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: Durability::Off, hook_timer: timer.clone(), ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    Server { _dir: dir, db, pool }
}

impl Server {
    /// The result of the job `name`, with no payload, as JSON.
    pub(crate) fn ran(&self, name: &str) -> Result<Json, CallError> {
        let runtime = tokio_runtime();
        let (sender, receiver) = std::sync::mpsc::channel();
        let (pool, name_text) = (self.pool.clone(), name.to_string());
        ferrobase_log::spawn_on(runtime.handle(), async move {
            let _ = sender.send(pool.run_for_tests(&name_text, "null").await);
        });
        within_guard(&receiver, &format!("the end of the job {name}")).map(|text| serde_json::from_str(&text).unwrap_or(Json::String(text)))
    }
}

/// Seeds the 100 notes of the proof, each with a body of 1 MiB.
fn seed_large_notes(server: &Server) {
    let body = "x".repeat(BODY_BYTES);
    for first in (0..ROWS).step_by(ROWS_PER_WRITE) {
        server.db.write_as(&Authority::Full, (first..first + ROWS_PER_WRITE).map(|index| note(index, &body)).collect()).unwrap();
    }
}

/// g123 proof: 100 rows with a body of 1 MiB. A find with fields ['title'] in a call of 16 MiB gives 100 titles and no
/// body. The same find with no fields throws the catchable `result_too_large` of the default bound (a quarter of the
/// call memory, Task 8), and the next job runs. The bound is what saves the call: a find whose explicit `maxBytes` is the
/// call memory, with a `limit` of 10 rows (10 MiB, which fit that bound), ends the call out of memory.
#[test]
fn a_find_with_fields_reads_100_titles_where_a_full_find_is_result_too_large() {
    let server = server(&format!(
        "const MEMORY = {memory}
jobs.define('titles', async () => {{
    const rows = await db.find('notes/notes', {{ fields: ['title'] }})
    return [rows.length, rows.filter((r) => 'body' in r).length, rows.every((r) => r.title.startsWith('t'))]
}})
jobs.define('full', async () => {{
    try {{ await db.find('notes/notes') }} catch (e) {{ return e.code }}
    return 'no error'
}})
jobs.define('all-at-ceiling', async () => {{
    try {{ await db.find('notes/notes', {{ maxBytes: MEMORY }}) }} catch (e) {{ return e.code }}
    return 'no error'
}})
jobs.define('ten-at-ceiling', async () => {{
    await db.find('notes/notes', {{ maxBytes: MEMORY, limit: 10 }})
    return 'alive'
}})
",
        memory = support::CALL_MEMORY
    ));
    seed_large_notes(&server);
    assert_eq!(server.ran("titles"), Ok(json!([ROWS, 0, true])));
    assert_eq!(server.ran("full"), Ok(json!("result_too_large")));
    assert_eq!(server.ran("titles"), Ok(json!([ROWS, 0, true])), "the next job runs");
    assert_eq!(server.ran("all-at-ceiling"), Ok(json!("result_too_large")));
    assert_eq!(server.ran("ten-at-ceiling"), Err(CallError::OutOfMemory));
}

/// g123 Task 8 (owner answer O3): an explicit `maxBytes` may be above the default (a quarter of the call memory) but not
/// above the call memory: above it is `invalid_request`, whose message names the memory limit of the call.
#[test]
fn max_bytes_above_the_call_memory_is_invalid_request() {
    let server = server(&format!(
        "const MEMORY = {memory}
jobs.define('ceiling', async () => {{
    const rows = await db.find('notes/notes', {{ maxBytes: MEMORY / 2 }})
    let above = 'no error'
    try {{ await db.find('notes/notes', {{ maxBytes: MEMORY + 1 }}) }} catch (e) {{ above = [e.code, e.message.includes(String(MEMORY))] }}
    return [rows.length, above]
}})
",
        memory = support::CALL_MEMORY
    ));
    server.db.write_as(&Authority::Full, (0..3).map(|index| note(index, "small")).collect()).unwrap();
    assert_eq!(server.ran("ceiling"), Ok(json!([3, ["invalid_request", true]])));
}

/// g123 Task 8: a `db.get` has the same default bound: a row of 5 MiB in a call of 16 MiB (bound 4 MiB) is the catchable
/// `result_too_large`; with `fields: ['title']` the same row is read.
#[test]
fn a_get_of_a_row_above_a_quarter_of_the_call_memory_is_result_too_large() {
    let id = test_id("n0");
    let server = server(&format!(
        "jobs.define('get', async () => {{
    let full = 'no error'
    try {{ await db.get('notes/notes', '{id}') }} catch (e) {{ full = e.code }}
    const title = (await db.get('notes/notes', '{id}', {{ fields: ['title'] }})).title
    return [full, title]
}})
"
    ));
    server.db.write_as(&Authority::Full, vec![note(0, &"x".repeat(5 * BODY_BYTES))]).unwrap();
    assert_eq!(server.ran("get"), Ok(json!(["result_too_large", "t0"])));
}

/// g123 Task 8: a `before` hook runs on a write runtime (a lease): its reads are bounded by a quarter of the memory of
/// that runtime (`RuntimeSettings::memory_bytes`, 16 MiB here), so its find of the 100 notes of 1 MiB throws a catchable
/// `result_too_large` and the write goes on.
#[test]
fn a_find_of_a_hook_is_bounded_by_the_memory_of_its_runtime() {
    let id = test_id("m1");
    let server = server(&format!(
        "hooks.before('notes/marks', 'create', async ({{ record, db }}) => {{
    try {{ await db.find('notes/notes'); record.seen = 'read' }} catch (e) {{ record.seen = e.code }}
}})
jobs.define('mark', async () => {{
    await db.transaction((tx) => tx.create('notes/marks', {{ id: '{id}', seen: 'none' }}))
    return (await db.get('notes/marks', '{id}')).seen
}})
"
    ));
    seed_large_notes(&server);
    assert_eq!(server.ran("mark"), Ok(json!("result_too_large")));
}

/// g123 Task 8 round 2: a guard reads under the default bound too. Its `db.find` of the 100 rows of 1 MiB, with no
/// `maxBytes`, throws the catchable `result_too_large`, whose message names the default bound and not `maxBytes`; the
/// guard rejects the write with that code and message.
#[test]
fn a_find_of_a_guard_is_bounded_by_the_memory_of_its_runtime() {
    let (id, user) = (test_id("m1"), test_id("u1"));
    let server = server(&format!(
        "import {{ reject }} from 'ferrobase:server'
hooks.guard('notes/marks', 'create', async ({{ db }}) => {{
    try {{ await db.find('notes/notes') }} catch (e) {{ throw reject(e.code, e.message) }}
    throw reject('read', 'no error')
}})
jobs.define('mark', async () => {{
    try {{
        await db.transaction((tx) => tx.as({{ id: '{user}', role: 'member' }}).create('notes/marks', {{ id: '{id}', seen: 'none' }}))
        return 'ran'
    }} catch (e) {{
        return [e.code, e.reason, e.message]
    }}
}})
"
    ));
    seed_large_notes(&server);
    let ran = server.ran("mark");
    let given = ran.as_ref().ok().and_then(Json::as_array).cloned().unwrap_or_default();
    let message = given.get(2).and_then(Json::as_str).unwrap_or_default();
    assert_eq!(given.get(..2), Some(&[json!("rejected"), json!("result_too_large")][..]), "{ran:?}");
    assert!(message.contains("the default read bound") && !message.contains("maxBytes"), "{message}");
}

/// g123 Task 8: each read is bounded by the memory of the runtime that does it. The write runtimes have 64 MiB (bound
/// 16 MiB) and the shared calls 16 MiB (bound 4 MiB): a find of 10 rows of 1 MiB is read by a `before` hook, and in a
/// call it is `result_too_large`.
#[test]
fn a_hook_and_a_call_are_each_bounded_by_the_memory_of_their_own_runtime() {
    let id = test_id("m1");
    let server = server_with_runtime_memory(
        4 * support::CALL_MEMORY,
        &format!(
            "hooks.before('notes/marks', 'create', async ({{ record, db }}) => {{
    try {{ record.seen = String((await db.find('notes/notes', {{ limit: 10 }})).length) }} catch (e) {{ record.seen = e.code }}
}})
jobs.define('mark', async () => {{
    await db.transaction((tx) => tx.create('notes/marks', {{ id: '{id}', seen: 'none' }}))
    return (await db.get('notes/marks', '{id}')).seen
}})
jobs.define('call', async () => {{
    try {{ await db.find('notes/notes', {{ limit: 10 }}) }} catch (e) {{ return e.code }}
    return 'no error'
}})
"
        ),
    );
    seed_large_notes(&server);
    assert_eq!(server.ran("mark"), Ok(json!("10")));
    assert_eq!(server.ran("call"), Ok(json!("result_too_large")));
}

/// g123 Task 8: with `expand`, the related rows are bounded by an eighth of the call memory (2 MiB here). The 3 links
/// are small, and their 3 notes of 1 MiB pass it: a catchable `result_too_large` that names the path, not an
/// out of memory, and the next job runs on the same shared thread.
#[test]
fn a_find_whose_expanded_rows_pass_an_eighth_of_the_call_memory_is_result_too_large() {
    let server = server(
        "jobs.define('expand', async () => {
    try { await db.find('notes/links', { expand: ['note'] }) } catch (e) { return [e.code, e.message.includes('expand path \"note\"')] }
    return 'no error'
})
jobs.define('links', async () => (await db.find('notes/links')).length)
",
    );
    let body = "x".repeat(BODY_BYTES);
    let links = CollectionName::parse("notes/links").unwrap();
    let ops = (0..3).flat_map(|index| {
        let row: Row = [
            ("id".to_string(), Value::Text(test_id(&format!("l{index}")))),
            ("note".to_string(), Value::Text(test_id(&format!("n{index}")))),
        ]
        .into();
        [note(index, &body), Op::Insert { collection: links.clone(), row }]
    });
    server.db.write_as(&Authority::Full, ops.collect()).unwrap();
    assert_eq!(server.ran("expand"), Ok(json!(["result_too_large", true])));
    assert_eq!(server.ran("links"), Ok(json!(3)), "the next job runs");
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

/// Notes whose `body` holds at most 10 bytes of text.
fn limited_schema() -> Schema {
    const LIMITED: &str = r#"{
        "formatVersion": 6,
        "collections": {
            "notes": {
                "fields": {
                    "title": { "type": "text", "required": true },
                    "body": { "type": "text", "required": false, "maxBytes": 10 }
                },
                "indexes": [],
                "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
            }
        }
    }"#;
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), LIMITED).unwrap()
}

#[test]
fn each_write_of_server_code_above_max_bytes_is_invalid_row_with_the_field() {
    let source = format!(
        "import {{ hooks, jobs, db }} from 'ferrobase:server'
const ID = '{id}'
const LONG = 'x'.repeat(11)
hooks.before('notes/notes', 'create', async ({{ record }}) => {{ if (record.title === 'hook') record.body = LONG }})
const refused = async (write) => {{
    try {{ await write() }} catch (e) {{ return [e.code, e.field] }}
    return 'no error'
}}
jobs.define('writes', async () => {{
    await db.create('notes/notes', {{ id: ID, title: 't', body: '0123456789' }})
    const user = {{ id: '{user}', role: 'member' }}
    const codes = [
        await refused(() => db.create('notes/notes', {{ title: 't', body: LONG }})),
        await refused(() => db.transaction((tx) => tx.update('notes/notes', ID, {{ body: LONG }}))),
        await refused(() => db.batch([{{ update: 'notes/notes', id: ID, set: {{ body: LONG }} }}])),
        await refused(() => db.as(user).update('notes/notes', ID, {{ body: LONG }})),
        await refused(() => db.create('notes/notes', {{ title: 'hook', body: 'short' }})),
    ]
    return [codes, (await db.find('notes/notes')).map((r) => r.body)]
}})
",
        id = test_id("n1"),
        user = test_id("u1"),
    );
    let server = server_of(limited_schema, support::CALL_MEMORY, &source);
    let refused = json!(["invalid_row", "body"]);
    assert_eq!(server.ran("writes"), Ok(json!([[refused, refused, refused, refused, refused], ["0123456789"]])));
}

/// Notes whose `data` holds at most 10 bytes of JSON text.
fn limited_json_schema() -> Schema {
    const LIMITED: &str = r#"{
        "formatVersion": 6,
        "collections": {
            "notes": {
                "fields": {
                    "title": { "type": "text", "required": true },
                    "data": { "type": "json", "required": false, "maxBytes": 10 }
                },
                "indexes": [],
                "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
            }
        }
    }"#;
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), LIMITED).unwrap()
}

/// A db write and a batch of server code with a `json` value above `maxBytes` are `invalid_row` with the field, and
/// the `before` hook runs for none of them.
#[test]
fn a_json_value_of_server_code_above_max_bytes_runs_no_hook() {
    let source = format!(
        "import {{ hooks, jobs, db, log }} from 'ferrobase:server'
const ID = '{id}'
const LONG = ['1234567']
hooks.before('notes/notes', 'create', async ({{ record }}) => {{ log.info('ran', `json ${{record.title}}`) }})
hooks.before('notes/notes', 'update', async ({{ record }}) => {{ log.info('ran', `json ${{record.title}}`) }})
hooks.guard('notes/notes', 'create', ({{ values }}) => {{ log.info('ran', `json guard ${{values.title}}`) }})
const refused = async (write) => {{
    try {{ await write() }} catch (e) {{ return [e.code, e.field] }}
    return 'no error'
}}
jobs.define('writes', async () => {{
    await db.create('notes/notes', {{ id: ID, title: 'kept', data: ['123456'] }})
    const codes = [
        await refused(() => db.create('notes/notes', {{ title: 'long', data: LONG }})),
        await refused(() => db.update('notes/notes', ID, {{ data: LONG }})),
        await refused(() => db.batch([{{ create: 'notes/notes', record: {{ title: 'long', data: LONG }} }}])),
        await refused(() => db.batch([{{ update: 'notes/notes', id: ID, set: {{ data: LONG }} }}])),
        // A write as a user runs the guard in the transaction.
        await refused(() => db.as({{ id: '{user}', role: 'member' }}).create('notes/notes', {{ title: 'long', data: LONG }})),
    ]
    return [codes, (await db.find('notes/notes')).map((r) => r.data)]
}})
",
        id = test_id("n1"),
        user = test_id("u1"),
    );
    let server = server_of(limited_json_schema, support::CALL_MEMORY, &source);
    let refused = json!(["invalid_row", "data"]);
    assert_eq!(server.ran("writes"), Ok(json!([[refused, refused, refused, refused, refused], [["123456"]]])));
    let ran = |title: &str| {
        events::with_field("context", "ran").iter().filter(|event| event.fields.get("message").is_some_and(|text| text == title)).count()
    };
    // Only the first create of `kept` ran the hook: no update and no create of a refused value.
    assert_eq!((ran("json kept"), ran("json long"), ran("json guard long")), (1, 0, 0));
}
