//! The database primitive of `ferrobase:server` and the writer scope of a call (docs/specs/2026-12-06-js-runtime-3-design.md,
//! sections 6.3 to 6.7, 8.2 and 8.4 to 8.6; Task 13), on a real `Database`.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. A test waits on a
//! result, on a gate, on a request that the pool's test server recorded, or on `Pool::wait_for_counts`; a wait limit is
//! a small setting with a runtime or a writer that a gate holds. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::events;
use crate::support;

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use ferrobase_data::{
    Authority, CollectionName, Database, Durability, HookLimits, Op, Options, PackageName, Row, RowId, Schema, ServerCode, User, Value,
    WriteError, Written, is_ulid, test_id,
};
use ferrobase_js::{CallError, Pool, PoolSettings, TimeoutOf};
use support::{TestTimer, bundle, on_thread, seen, tokio_runtime, wait_for, within_guard};

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "count": { "type": "int", "required": false }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {},
                "update": { "owner": { "_eq": { "_user": "id" } } },
                "delete": { "owner": { "_eq": { "_user": "id" } } }
            }
        },
        "authors": {
            "fields": { "name": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The imports of each bundle, and `eq(address, field, value)`: a filter object made by hand as the builder of the
/// client makes one, with its JSON writer under `Symbol.for('ferrobase.filter')`.
const PRELUDE: &str = "import { hooks, jobs, db, can, authorize, reject, newId, log } from 'ferrobase:server'
const FILTER = Symbol.for('ferrobase.filter')
const eq = (address, field, value) => {
    const filter = {}
    Object.defineProperty(filter, FILTER, {
        value: Object.freeze(() => {
            if (value === null) throw new Error('toFilterJson: eq compares null with \"eq\"; use isNull(x), or not(isNull(x))')
            return { json: { [field]: { _eq: value } }, address }
        }),
    })
    return filter
}
";

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("notes/notes").unwrap()
}

fn authors() -> CollectionName {
    CollectionName::parse("notes/authors").unwrap()
}

fn user(name: &str) -> User {
    ferrobase_data::test_user(test_id(name), "member")
}

fn alice() -> User {
    user("alice")
}

fn bob() -> User {
    user("bob")
}

/// The JSON text of a user for a payload.
fn user_json(user: &User) -> String {
    format!("{{\"id\":\"{}\",\"role\":\"{}\"}}", user.id.as_str(), user.role)
}

/// A note with the test id of `id`.
fn note(id: &str, owner: &str, private: bool, title: &str) -> Row {
    [
        ("id".to_string(), Value::Text(test_id(id))),
        ("title".to_string(), Value::Text(title.to_string())),
        ("owner".to_string(), Value::Text(test_id(owner))),
        ("private".to_string(), Value::Bool(private)),
    ]
    .into()
}

fn insert(row: Row) -> Op {
    Op::Insert { collection: notes(), row }
}

fn author(id: &str, name: &str) -> Op {
    Op::Insert {
        collection: authors(),
        row: [("id".to_string(), Value::Text(test_id(id))), ("name".to_string(), Value::Text(name.into()))].into(),
    }
}

/// The server of a test: a database in a temporary directory, and a pool of its bundle attached to it. The pool and
/// the writer share `timer`, a held timer (`TestTimer::held`): no limit comes by real time, so no test depends on the
/// speed of the machine. A test about a limit moves the timer past it.
struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    timer: Arc<TestTimer>,
}

/// The settings of the tests: two write runtimes, one shared thread of 4 places, and the default limits, which the
/// held timer holds.
fn settings() -> PoolSettings {
    PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: support::CALL_MEMORY,
        shared_thread_memory_bytes: support::thread_memory(4),
        after_calls: 4,
        ..PoolSettings::default()
    }
}

/// The options of the tests: the default hook limits, which the held timer holds.
fn options() -> Options {
    Options { durability: Durability::Off, ..Options::default() }
}

fn server(body: &str) -> Server {
    server_with(body, settings(), options())
}

/// The server with the pool `settings` and the database `options`; the commits of the database store the `after` runs
/// of the pool, which `settle` runs. The pool and the writer get one held timer.
fn server_with(body: &str, settings: PoolSettings, options: Options) -> Server {
    server_of(bundle(&format!("{PRELUDE}{body}")), settings, options)
}

/// The server of the bundle `bundle`, as `server_with`.
fn server_of(bundle: ferrobase_js::Bundle, settings: PoolSettings, options: Options) -> Server {
    events::start();
    let timer = TestTimer::held();
    let pool = match Pool::start_with_timer(bundle, Arc::new(schema()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { hook_timer: timer.clone(), ..options };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    Server { _dir: dir, db, pool, timer }
}

impl Server {
    /// Moves the held timer by `by`, and wakes the limits and the waits that sleep: a test about a limit moves it past
    /// that limit and not past a longer one.
    fn advance(&self, by: Duration) {
        self.timer.advance(by);
        self.pool.wake_limits_for_tests();
    }

    /// As `advance`, for the wall clock only: time in which the calls and the hooks wait off the CPU.
    fn advance_wall(&self, by: Duration) {
        self.timer.advance_wall(by);
        self.pool.wake_limits_for_tests();
    }
}

/// The server of a test in which the hook of a client write holds the writer, off the CPU, while the clock moves past
/// the call limit of a job: a call limit shorter than the wall limit for hooks, so that the move (`advance_wall`) ends
/// the job's call and no limit of the held hook. Gives the server and its call limit.
fn held_writer_server(body: &str) -> (Server, Duration) {
    let call_limit = Duration::from_secs(1);
    assert!(call_limit < HookLimits::default().wall);
    (server_with(body, PoolSettings { call_limit, ..settings() }, options()), call_limit)
}

impl Server {
    fn seed(&self, ops: Vec<Op>) {
        self.db.write_as(&Authority::Full, ops).unwrap();
    }

    /// A client write of `user`, as the sync server makes it: the session, the guards, then the write.
    fn write(&self, user: &User, ops: Vec<Op>) -> Result<Written, WriteError> {
        write_of(&self.pool, &self.db, user, ops)
    }

    /// `write` on a new thread.
    fn write_on_thread(&self, user: &User, ops: Vec<Op>) -> Receiver<Result<Written, WriteError>> {
        let (pool, db, user) = (self.pool.clone(), self.db.clone(), user.clone());
        on_thread(move || write_of(&pool, &db, &user, ops))
    }

    fn get(&self, collection: &CollectionName, id: &str) -> Option<Row> {
        self.db.get_record(&Authority::Full, collection, &RowId::from(test_id(id))).unwrap()
    }

    fn title(&self, id: &str) -> Option<Value> {
        self.get(&notes(), id).and_then(|row| row.get("title").cloned())
    }

    /// The rows of `_jobs` of the kind `job` (not the `after` runs of the commits): id, name, payload, key and `run_at`,
    /// in the order of their creation.
    fn job_rows(&self) -> Vec<(String, String, String, Option<String>, i64)> {
        self.db
            .read_for_tests(|conn| {
                let mut statement =
                    conn.prepare("SELECT id, name, payload, key, run_at FROM _jobs WHERE kind = 'job' ORDER BY created_at, id")?;
                statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect()
            })
            .unwrap()
    }

    /// The `_seq` of the note `id`.
    fn seq(&self, id: &str) -> i64 {
        let id = test_id(id);
        self.db.read_for_tests(move |conn| conn.query_row("SELECT _seq FROM notes_notes WHERE id = ?1", [id], |row| row.get(0))).unwrap()
    }

    /// Runs the job `name` with `payload` (JSON text) on `runtime`; the receiver gets its result.
    fn job(&self, runtime: &tokio::runtime::Runtime, name: &str, payload: &str) -> Receiver<Result<String, CallError>> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let (pool, name, payload) = (self.pool.clone(), name.to_string(), payload.to_string());
        ferrobase_log::spawn_on(runtime.handle(), async move {
            let _ = sender.send(pool.run_for_tests(&name, &payload).await);
        });
        receiver
    }

    /// Runs the job `name` with `payload` and gives its result.
    fn run(&self, name: &str, payload: &str) -> Result<String, CallError> {
        let runtime = tokio_runtime();
        within_guard(&self.job(&runtime, name, payload), &format!("the end of the job {name}"))
    }
}

fn write_of(pool: &Arc<Pool>, db: &Database, user: &User, ops: Vec<Op>) -> Result<Written, WriteError> {
    let mut session = pool.session(&ops).map_err(|_| WriteError::Busy)?;
    if let Some(session) = session.as_mut() {
        let ids: Vec<(CollectionName, RowId)> = ops
            .iter()
            .map(|op| match op {
                Op::Insert { collection, row } => {
                    let id = match row.get("id") {
                        Some(Value::Text(id)) => id.clone(),
                        _ => String::new(),
                    };
                    (collection.clone(), RowId::from(id))
                }
                Op::Update { collection, id, .. } | Op::Delete { collection, id } => (collection.clone(), id.clone()),
            })
            .collect();
        let stored = db.stored_rows(user, &ids).unwrap();
        let old: Vec<Option<Row>> =
            ops.iter().zip(stored).map(|(op, row)| if matches!(op, Op::Insert { .. }) { None } else { row }).collect();
        pool.guard(session.as_mut(), user, &support::client_origin("primitives-test", user), &ops, &old)?;
    }
    let origin = support::client_origin("primitives-test", user);
    db.write_keyed_with(&Authority::User(user.clone()), origin, None, ops, session)
}

/// The JSON text of a job's result as a value.
fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|error| panic!("the result {text} is not JSON: {error}"))
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

/// The body of the answer of the public route `GET path` of `notes` on `server`; an error answer fails the test.
fn route_body(server: &Server, path: &str) -> String {
    let matched = match server.pool.find_route("notes", "GET", path) {
        ferrobase_js::RouteLookup::Found(found) => found,
        other => panic!("GET {path} finds no route: {other:?}"),
    };
    let request = ferrobase_js::RouteRequest {
        matched,
        method: "GET".to_string(),
        url: format!("https://app.test{path}"),
        headers: Vec::new(),
        caller: None,
        client: None,
        body: None,
        request_id: "request-1".to_string(),
        session_slot: None,
    };
    let limits =
        ferrobase_js::RouteLimits { call: support::HOUR, call_wall: support::HOUR, stream_call: support::HOUR, wait: support::HOUR };
    let pool = server.pool.clone();
    let answer = tokio_runtime().block_on(async move {
        tokio::time::timeout(support::HANG_GUARD, pool.route(request, limits)).await.expect("an answer in HANG_GUARD")
    });
    match answer {
        ferrobase_js::RouteResponse::Head { status: 200, body: ferrobase_js::RouteResponseBody::Bytes(bytes), .. } => {
            String::from_utf8_lossy(&bytes).into_owned()
        }
        ferrobase_js::RouteResponse::Head { status, .. } => panic!("GET {path}: status {status} or a body that is not bytes"),
        ferrobase_js::RouteResponse::Error { status, code, message, .. } => panic!("GET {path}: {status} {code}: {message}"),
    }
}

/// Ruling 17 of user-sql-read: the primitives know the memory limit of their call. A route of a package with
/// `routeMemoryMb: 32` has 32 MiB; a job of the same package has the memory of a call on a shared thread (16 MiB).
#[test]
fn outside_has_the_memory_of_the_call() {
    let memory = "const memory = async () => JSON.parse(await __test.request(JSON.stringify({ op: 'test.memory' }))).memoryBytes
import { routes } from 'ferrobase:server'
routes.get('/memory', async () => new Response(String(await memory())), { public: true })
jobs.define('memory', memory)";
    let mut bundle = bundle(&format!("{PRELUDE}{memory}"));
    bundle.route_memory.insert(PackageName::parse("notes").unwrap(), 32 * 1024 * 1024);
    let server = server_of(bundle, settings(), options());
    assert_eq!(route_body(&server, "/memory"), (32 * 1024 * 1024).to_string(), "a route of a package with routeMemoryMb: 32");
    assert_eq!(server.run("memory", "null"), Ok(support::CALL_MEMORY.to_string()), "a job");
}

#[test]
fn each_read_and_write_of_db_works_in_a_before_hook() {
    let a1 = test_id("a1");
    let a2 = test_id("a2");
    let server = server(&format!(
        "hooks.before('notes/notes', 'create', async ({{ record, db }}) => {{
    const seen = []
    seen.push((await db.get('notes/authors', '{a1}')).name)
    seen.push((await db.find('notes/authors', {{ where: {{ name: {{ _eq: 'ann' }} }} }})).length)
    const made = await db.create('notes/authors', {{ name: 'cat' }})
    seen.push(typeof made.id)
    seen.push((await db.update('notes/authors', made.id, {{ name: 'cy' }})).name)
    await db.delete('notes/authors', '{a1}')
    const none = await db.batch([{{ create: 'notes/authors', record: {{ id: '{a2}', name: 'dee' }} }}, {{ update: 'notes/authors', id: '{a2}', set: {{ name: 'di' }} }}])
    seen.push(String(none))
    seen.push((await db.get('notes/authors', '{a2}')).name)
    record.title = seen.join(',')
}})
"
    ));
    server.seed(vec![author("a1", "ann")]);
    server.write(&alice(), vec![insert(note("n1", "alice", false, "x"))]).unwrap();
    assert_eq!(server.title("n1"), Some(text("ann,1,string,cy,undefined,di")));
    assert!(server.get(&authors(), "a1").is_none(), "the delete of the hook was undone");
    assert_eq!(server.get(&authors(), "a2").and_then(|row| row.get("name").cloned()), Some(text("di")));
    let names: Vec<Value> = server
        .db
        .find_records(&Authority::Full, &authors(), None, &[], None)
        .unwrap()
        .into_iter()
        .filter_map(|row| row.get("name").cloned())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names.contains(&text("cy")));
}

#[test]
fn db_as_user_obeys_the_rules_in_a_hook() {
    let aq = test_id("aq");
    let server = server(&format!(
        "hooks.before('notes/notes', 'create', async ({{ record, user, db }}) => {{
    const mine = await db.as(user).find('notes/notes', {{ where: {{ private: {{ _eq: true }} }} }})
    record.title = mine.map((note) => note.id).join(',')
    if (record.private) await db.as(user).update('notes/notes', '{aq}', {{ title: 'taken' }})
}})
"
    ));
    server.seed(vec![
        insert(note("ap", "alice", true, "ap")),
        insert(note("aq", "alice", false, "aq")),
        insert(note("bp", "bob", true, "bp")),
    ]);
    server.write(&bob(), vec![insert(note("b1", "bob", false, "x"))]).unwrap();
    assert_eq!(server.title("b1"), Some(text(&test_id("bp"))), "bob reads only his own private note");
    let refused = server.write(&bob(), vec![insert(note("b2", "bob", true, "x"))]);
    match refused {
        Err(error) => {
            assert_eq!(error.code(), "rule_denied");
            assert_eq!(error.to_string(), "this write is not permitted");
        }
        Ok(written) => panic!("the write of bob passed: {written:?}"),
    }
    assert!(server.get(&notes(), "b2").is_none());
    assert_eq!(server.title("aq"), Some(text("aq")));
}

#[test]
fn can_and_authorize_agree_with_db_as_user() {
    let server = server(
        "jobs.define('check', async ({ payload }) => {
    const out = []
    for (const [op, id, set] of payload.cases) {
        const record = op === 'create' ? { id: newId(), owner: payload.user.id, private: false, title: 't' } : { id }
        const allowed = await can(payload.user, op, 'notes/notes', record, set)
        let demand = 'ok'
        try { await authorize(payload.user, op, 'notes/notes', record, set) } catch (error) { demand = error.code }
        let write = 'ok'
        try {
            await db.transaction(async (tx) => {
                const view = tx.as(payload.user)
                if (op === 'read') {
                    if ((await view.get('notes/notes', id)) === null) throw Object.assign(new Error('none'), { code: 'none' })
                } else if (op === 'create') await view.create('notes/notes', record)
                else if (op === 'update') await view.update('notes/notes', id, set)
                else await view.delete('notes/notes', id)
                throw Object.assign(new Error('undo'), { code: 'undo' })
            })
        } catch (error) {
            write = error.code === 'undo' ? 'ok' : error.code
        }
        out.push([allowed, demand, write].join(' '))
    }
    return out
})
",
    );
    server.seed(vec![
        insert(note("ap", "alice", true, "ap")),
        insert(note("aq", "alice", false, "aq")),
        insert(note("bq", "bob", false, "bq")),
    ]);
    let (ap, aq, bq) = (test_id("ap"), test_id("aq"), test_id("bq"));
    let payload = format!(
        "{{\"user\":{},\"cases\":[[\"read\",\"{aq}\"],[\"read\",\"{ap}\"],[\"update\",\"{aq}\",{{\"title\":\"x\"}}],[\"update\",\"{bq}\",{{\"title\":\"x\"}}],[\"create\",null],[\"delete\",\"{ap}\"]]}}",
        user_json(&bob())
    );
    let result = server.run("check", &payload).unwrap();
    assert_eq!(
        json(&result),
        serde_json::json!([
            "true ok ok",
            "false rule_denied none",
            "false rule_denied rule_denied",
            "true ok ok",
            "true ok ok",
            "false rule_denied not_found"
        ])
    );
}

/// Spec 7.3 (review I1): a request that a floating promise makes is not served once its hook has returned. Mutation:
/// the engine sends each request at once (not at the end of its turn) → the lease serves the update, and `n0` gets the
/// title `late` with the batch.
#[test]
fn a_floating_request_of_a_hook_is_not_served_and_the_batch_commits_without_it() {
    let n0 = test_id("n0");
    // The pool logs to the subscriber of the thread that starts it.
    let events = support::collect_events();
    let server = server(&format!(
        "hooks.before('notes/notes', 'create', ({{ record, db }}) => {{
    db.update('notes/notes', '{n0}', {{ title: 'late' }})
    db.update('notes/notes', record.id, {{ title: 'late' }})
}})
"
    ));
    server.seed(vec![insert(note("n0", "alice", false, "seeded"))]);
    let written = server.write(&alice(), vec![insert(note("n1", "alice", false, "x"))]);
    assert!(written.is_ok(), "{written:?}");
    assert_eq!((server.title("n0"), server.title("n1")), (Some(text("seeded")), Some(text("x"))));
    assert_eq!(events.named("floating_promise").len(), 1);
}

/// Review M5: a loop of large requests ends the call as out of memory (16 MiB), and the next call works. The bound is
/// the JS heap of the call: `ask` of `ferrobase:server` awaits with its message in its frame, so the text of each request
/// that waits in Rust is held in the JS heap too, and the limit of the call stops the loop after a few requests (this
/// test passed before any change of the part 1 fixes). The answers of a call that queue while its thread runs other JS
/// are not counted; that is open for a ruling (task-1-report.md, "Part 1 fixes").
#[test]
fn the_requests_of_a_call_that_wait_in_rust_count_against_its_memory_limit() {
    let settings = PoolSettings { turn_limit: Duration::from_secs(2), ..settings() };
    let server = server_with(
        "jobs.define('flood', () => { for (;;) db.get('notes/notes', 'x'.repeat(4e6)) })
jobs.define('ok', () => 'ok')
",
        settings,
        options(),
    );
    assert_eq!(server.run("flood", "null"), Err(CallError::OutOfMemory));
    assert_eq!(server.run("ok", "null"), Ok("\"ok\"".to_string()));
}

/// Races, item 5 (the M5 ruling): the answers of a call that queue in its thread's mailbox count against the memory
/// limit of the call (16 MiB). The job sends a `get` and 20 `find`s of about 2 MB each, then holds its thread at a gate
/// from the turn of the `get` on, so that the answers of the `find`s pile up in Rust. The last request, `wait:last`,
/// comes after the 20 `find`s: when the pool has it, each `find` was served, or skipped once the call was over its limit
/// (the caller serves an over call no more). The call ends `OutOfMemory`, and the next
/// call works. Mutation: no count → the answers queue (about 40 MB), the job takes them after the gate, and ends `done`.
#[test]
fn answers_that_queue_for_a_call_count_against_its_memory_limit() {
    let n0 = test_id("n0");
    let server = server(&format!(
        "jobs.define('pile', async () => {{
    const first = db.get('notes/notes', '{n0}')
    const many = []
    for (let i = 0; i < 20; i++) many.push(db.find('notes/notes').then(() => null))
    __test.wait('last')
    await first
    __test.block('g')
    await Promise.all(many)
    return 'done'
}})
jobs.define('ok', () => 'ok')
"
    ));
    let big = "x".repeat(512 * 1024);
    server.seed((0..4).map(|n| insert(note(&format!("n{n}"), "alice", false, &big))).collect());
    let gate = server.pool.shared_gate_for_tests(0, "g");
    let runtime = tokio_runtime();
    let pile = server.job(&runtime, "pile", "null");
    seen(&server.pool, "block:g");
    seen(&server.pool, "wait:last");
    gate.send(()).unwrap();
    assert_eq!(within_guard(&pile, "the end of the job"), Err(CallError::OutOfMemory));
    assert_eq!(server.run("ok", "null"), Ok("\"ok\"".to_string()));
}

/// Review M6: the guards of a `db.as(user)` write of a call on a shared thread end at the end of the call, not at their
/// own limits: the write runtime that they hold is free again soon after the call ended. The guard never ends; its own
/// limits are longer than the call limit, and the test moves the held timer past the wall backstop of the call limit
/// only (the call waits off the CPU, ruling 14 of g88), when the guard holds its server session. Mutation: `guard`
/// with no end of the call → the guard runs to its own limit, which the timer never reaches, the server session stays,
/// and the test fails at the hang guard of `wait_for`.
#[test]
fn the_guards_of_a_db_as_user_write_end_at_the_end_of_the_call() {
    let hour = Duration::from_secs(3600);
    let limits = HookLimits { guard: hour, transaction: hour, ..HookLimits::default() };
    let settings = PoolSettings { guard_limits: limits, ..settings() };
    let call_limit = settings.call_limit;
    let owner = test_id("alice");
    let server = server_with(
        &format!(
            "hooks.guard('notes/notes', 'create', () => {{ for (;;) {{}} }})
jobs.define('guarded', async ({{ payload }}) => {{
    await db.as(payload.user).create('notes/notes', {{ owner: '{owner}', private: false, title: 'g' }})
}})
"
        ),
        settings,
        options(),
    );
    let payload = format!("{{\"user\":{}}}", user_json(&alice()));
    /// Drops its runtime in the background: a blocking task of the write (the guard) must not hold the drop.
    struct Background(Option<tokio::runtime::Runtime>);
    impl Drop for Background {
        fn drop(&mut self) {
            if let Some(runtime) = self.0.take() {
                runtime.shutdown_background();
            }
        }
    }
    let runtime = Background(Some(tokio_runtime()));
    let Some(handle) = runtime.0.as_ref() else { unreachable!("the runtime is set above") };
    let job = server.job(handle, "guarded", &payload);
    wait_for(&server.pool, |counts| counts.server_sessions == 1);
    server.advance(ferrobase_js::call_backstop(call_limit));
    let ended = within_guard(&job, "the end of the job");
    // The guard stops at the end of the call, and the limit of the call ends it at the same moment: the job ends with
    // whichever of the two comes first. The free session below is the proof.
    let hook_timeout = |code: &Option<String>| code.as_deref() == Some("hook_timeout");
    assert!(
        matches!(&ended, Err(CallError::Timeout(TimeoutOf::Call)))
            || matches!(&ended, Err(CallError::Thrown { code, .. }) if hook_timeout(code)),
        "{ended:?}"
    );
    wait_for(&server.pool, |counts| counts.server_sessions == 0);
    drop(runtime);
    assert!(server.db.find_records(&Authority::Full, &notes(), None, &[], None).unwrap().is_empty());
}

/// Review M7: a `db.transaction` that the job does not await, and that is open when the job returns, rolls back: its
/// row is not stored, and the writer goes on. The gate `go` is open before the job: each `__test.wait('go')` is one
/// turn of the job, so the `begin` of the transaction is served before the job returns.
#[test]
fn a_floating_transaction_rolls_back_at_the_end_of_its_call() {
    let (n1, owner) = (test_id("n1"), test_id("alice"));
    let server = server(&format!(
        "{HOOKED}jobs.define('float', async () => {{
    db.transaction(async (tx) => {{
        await tx.create('notes/notes', {{ id: '{n1}', owner: '{owner}', private: false, title: 'floating' }})
        await new Promise(() => {{}})
    }})
    await __test.wait('go')
    await __test.wait('go')
    return 'done'
}})
"
    ));
    server.pool.open_for_tests("go");
    assert_eq!(server.run("float", "null"), Ok("\"done\"".to_string()));
    assert_eq!(server.title("n1"), None, "the floating transaction rolled back");
    server.write(&alice(), vec![insert(note("n2", "alice", false, "after"))]).unwrap();
    assert_eq!(server.title("n2"), Some(text("after")));
    wait_for(&server.pool, |counts| counts.server_sessions == 0);
}

/// The same for a job on a shared thread. Mutation: as above → `n0` gets the title `late`.
#[test]
fn a_floating_request_of_a_job_is_not_served() {
    let n0 = test_id("n0");
    let events = support::collect_events();
    let server = server(&format!(
        "jobs.define('float', () => {{
    db.update('notes/notes', '{n0}', {{ title: 'late' }})
    return 'done'
}})
"
    ));
    server.seed(vec![insert(note("n0", "alice", false, "seeded"))]);
    // The call logs in the context of its caller (spec 12.2, item 4): the caller runs on a runtime whose threads send
    // their events to this capture (this binary also has a global subscriber, `events::start`).
    let runtime = support::tokio_runtime_with(&events);
    let result = within_guard(&server.job(&runtime, "float", "null"), "the end of the job float");
    assert_eq!(result, Ok("\"done\"".to_string()));
    // The job's end is the proof that its runtime is gone: no JS of it runs again, and no request of it is open.
    assert_eq!(server.title("n0"), Some(text("seeded")));
    assert_eq!(events.named("floating_promise").len(), 1, "{:?}", events.all());
}

/// Spec 6.2: a record that the database returned has `_version`, and a write ignores it. Mutation: `_version` kept in
/// the record of a write → each write gives `invalid_row` (the field `_version` does not exist).
#[test]
fn a_write_of_a_record_that_the_database_returned_ignores_its_version() {
    let n1 = test_id("n1");
    let server = server(&format!(
        "jobs.define('again', async ({{ payload }}) => {{
    const note = await db.get('notes/notes', '{n1}')
    const out = [typeof note._version]
    const {{ id, ...rest }} = note
    out.push((await db.update('notes/notes', id, {{ ...rest, title: 'changed' }})).title)
    const copy = await db.create('notes/notes', {{ ...note, id: newId(), title: 'copy' }})
    out.push(copy.title, copy._version)
    out.push(String(await can(payload.user, 'create', 'notes/notes', {{ ...note, id: newId() }})))
    await db.batch([{{ update: 'notes/notes', id, set: {{ ...rest, title: 'batch' }} }}])
    out.push((await db.get('notes/notes', id)).title)
    return out
}})
"
    ));
    server.seed(vec![insert(note("n1", "alice", false, "x"))]);
    let result = server.run("again", &format!("{{\"user\":{}}}", user_json(&alice())));
    assert_eq!(result.map(|text| json(&text)), Ok(serde_json::json!(["number", "changed", "copy", 1, "true", "batch"])));
}

#[test]
fn sql_takes_only_a_template_and_binds_each_value() {
    let server = server(
        "jobs.define('sql', async ({ payload }) => {
    const out = []
    try { await db.sql('SELECT 1') } catch (error) { out.push(error instanceof TypeError) }
    try { await db.sql(['SELECT ', ''], 1) } catch (error) { out.push(error instanceof TypeError) }
    const evil = \"'; DROP TABLE notes_notes; --\"
    const [row] = await db.sql`SELECT ${evil} AS v`
    out.push(row.v === evil)
    const rows = await db.sql`SELECT value FROM json_each(${[1, 2, 3]})`
    out.push(rows.map((r) => r.value).join(','))
    try { await db.as(payload.user).sql`SELECT 1` } catch (error) { out.push(error.code) }
    out.push((await db.sql`SELECT count(*) AS n FROM notes_notes`)[0].n)
    return out
})
",
    );
    server.seed(vec![insert(note("n1", "alice", false, "x"))]);
    let result = server.run("sql", &format!("{{\"user\":{}}}", user_json(&alice()))).unwrap();
    assert_eq!(json(&result), serde_json::json!([true, true, true, "1,2,3", "unavailable_here", 1]));
}

/// A bundle with a `before` hook on `notes/notes`, so that a transaction takes a server session.
const HOOKED: &str = "hooks.before('notes/notes', 'create', async () => {})\n";

#[test]
fn a_transaction_commits_its_result_and_rolls_back_on_a_throw() {
    let (t1, t2) = (test_id("t1"), test_id("t2"));
    let owner = test_id("alice");
    let server = server(&format!(
        "{HOOKED}jobs.define('commit', () => db.transaction(async (tx) => {{
    await tx.create('notes/notes', {{ id: '{t1}', owner: '{owner}', private: false, title: 't1' }})
    return 7
}}))
jobs.define('throw', async () => {{
    try {{
        await db.transaction(async (tx) => {{
            await tx.create('notes/notes', {{ id: '{t2}', owner: '{owner}', private: false, title: 't2' }})
            throw new Error('no')
        }})
    }} catch (error) {{
        return error.message
    }}
}})
"
    ));
    assert_eq!(server.run("commit", "null"), Ok("7".to_string()));
    assert_eq!(server.title("t1"), Some(text("t1")));
    assert_eq!(server.run("throw", "null"), Ok("\"no\"".to_string()));
    assert!(server.get(&notes(), "t2").is_none());
    wait_for(&server.pool, |counts| counts.server_sessions == 0);
}

#[test]
fn a_tx_call_after_the_end_throws_transaction_closed() {
    let n1 = test_id("n1");
    let server = server(&format!(
        "{HOOKED}jobs.define('late', async () => {{
    let saved
    await db.transaction(async (tx) => {{ saved = tx }})
    try {{ await saved.get('notes/notes', '{n1}') }} catch (error) {{ return error.code }}
}})
"
    ));
    assert_eq!(server.run("late", "null"), Ok("\"transaction_closed\"".to_string()));
}

#[test]
fn a_transaction_of_a_bundle_with_no_hook_takes_no_write_runtime() {
    let (t1, owner) = (test_id("t1"), test_id("alice"));
    let server = server(&format!(
        "hooks.after('notes/notes', 'create', () => {{}})
jobs.define('commit', () => db.transaction(async (tx) => {{
    await tx.create('notes/notes', {{ id: '{t1}', owner: '{owner}', private: false, title: 't1' }})
    return 'done'
}}))
"
    ));
    let held = [server.pool.lease().unwrap(), server.pool.lease().unwrap()];
    assert_eq!(server.pool.counts().free_write, 0);
    assert_eq!(server.run("commit", "null"), Ok("\"done\"".to_string()));
    assert_eq!(server.title("t1"), Some(text("t1")));
    assert_eq!(server.pool.counts().server_sessions, 0);
    drop(held);
}

// The base of plan 2 (decision D1), as plan 2's Task 2 left it: a bundle with an `after` hook and a job loads, the
// `after` hook runs after the commit of a client write (Task 1), and `jobs.enqueue` in a job adds a job (Task 2).
#[test]
fn the_base_of_plan_2_an_after_hook_runs_and_enqueue_adds_a_job() {
    let (a1, a2, a3, owner) = (test_id("a1"), test_id("a2"), test_id("a3"), test_id("alice"));
    let server = server(&format!(
        "hooks.after('notes/notes', 'create', async ({{ record, db }}) => {{
    const ids = {{ job: '{a1}', x: '{a3}' }}
    if (ids[record.title]) await db.create('notes/notes', {{ id: ids[record.title], owner: '{owner}', private: false, title: 'after:' + record.title }})
}})
jobs.define('enqueue', async () => {{
    await db.create('notes/notes', {{ id: '{a2}', owner: '{owner}', private: false, title: 'job' }})
    try {{ return await jobs.enqueue('enqueue', {{}}) }} catch (error) {{ return error.code }}
}})
"
    ));
    let id = server.run("enqueue", "null").map(|text| json(&text));
    let rows = server.job_rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(id, Ok(serde_json::json!(rows[0].0)));
    // The write of the job fires the `after` hook: its run writes a1.
    settle(&server);
    assert_eq!((server.title("a2"), server.title("a1")), (Some(text("job")), Some(text("after:job"))));
    // A client write fires it too: its run writes a3.
    server.write(&alice(), vec![insert(note("n1", "alice", false, "x"))]).unwrap();
    settle(&server);
    assert_eq!((server.title("n1"), server.title("a3")), (Some(text("x")), Some(text("after:x"))));
}

/// Runs the `after` rows of the commits of `server` until none runs or is due: an after runner on a runtime of this
/// wait (ruling 8 of g88), which stops at the end of the wait. A wait past `HANG_GUARD` fails the test.
fn settle(server: &Server) {
    tokio_runtime().block_on(async {
        let after = support::after_runner(&server.pool, &server.db);
        support::settle(&after).await;
    });
}

#[test]
fn reject_gives_the_client_code_reason_message_and_field() {
    let server = server(
        "hooks.before('notes/notes', 'create', () => {
    let kind = 'none'
    try { reject('Bad Code', 'm') } catch (error) { kind = error instanceof TypeError ? 'type' : 'other' }
    throw reject('too_long', kind, { field: 'title' })
})
",
    );
    match server.write(&alice(), vec![insert(note("n1", "alice", false, "x"))]) {
        Err(WriteError::Rejected { reason, message, field }) => {
            assert_eq!((reason.as_str(), message.as_str(), field.as_deref()), ("too_long", "type", Some("title")));
        }
        other => panic!("expected the rejection, got {other:?}"),
    }
    assert!(server.get(&notes(), "n1").is_none());
}

/// The probe of the writer scope: the global `db.get`, `fetch` and `setTimeout` (each named in its refusal), then
/// `can`, `authorize`, `newId`, `log.info` and `eq`.
const PROBE: &str = "async function probe(user, id) {
    const out = []
    const tries = [['db.get', () => db.get('notes/notes', id)], ['fetch', () => fetch('https://example.com')], ['setTimeout', () => setTimeout(() => {}, 1)]]
    for (let i = 0; i < tries.length; i++) {
        const [name, run] = tries[i]
        try { await run(); out.push(name + ' ran') } catch (error) { out.push(error.code + (String(error.message).includes(name) ? ' named' : ' ' + error.message)) }
    }
    out.push(String(await can(user, 'read', 'notes/notes', { id })))
    try { await authorize(user, 'read', 'notes/notes', { id }); out.push('authorized') } catch (error) { out.push(error.code) }
    out.push(String(newId().length))
    log.info('probe', 'the probe runs')
    out.push(typeof eq('notes/notes', 'title', 'x'))
    return out
}
";

#[test]
fn the_writer_scope_refuses_the_global_db_fetch_and_the_timers() {
    let (n0, a1) = (test_id("n0"), test_id("a1"));
    let server = server(&format!(
        "{PROBE}hooks.before('notes/notes', 'create', async ({{ record, user }}) => {{
    record.title = (await probe(user, '{n0}')).join('|')
}})
hooks.beforeCommit('notes/notes', async ({{ user, db: tx }}) => {{
    if ((await tx.get('notes/authors', '{a1}')) === null) await tx.create('notes/authors', {{ id: '{a1}', name: (await probe(user, '{n0}')).join('|') }})
}})
jobs.define('tx', ({{ payload }}) => db.transaction(async (tx) => {{
    const out = await probe(payload.user, '{n0}')
    await tx.create('notes/authors', {{ name: 'x' }})
    return out
}}))
"
    ));
    server.seed(vec![insert(note("n0", "alice", false, "n0"))]);
    let expected = "unavailable_here named|unavailable_here named|unavailable_here named|true|authorized|26|object";
    server.write(&alice(), vec![insert(note("n1", "alice", false, "x"))]).unwrap();
    assert_eq!(server.title("n1"), Some(text(expected)), "the before hook");
    assert_eq!(server.get(&authors(), "a1").and_then(|row| row.get("name").cloned()), Some(text(expected)), "the beforeCommit hook");
    let job = server.run("tx", &format!("{{\"user\":{}}}", user_json(&alice()))).unwrap();
    let list: Vec<String> = serde_json::from_str(&job).unwrap();
    assert_eq!(list.join("|"), expected, "the transaction of a job");
    let refusals = [expected, expected, &list.join("|")].iter().map(|text| text.matches("unavailable_here named").count()).sum::<usize>();
    assert_eq!(refusals, 9);
}

#[test]
fn a_filter_of_another_collection_and_a_null_literal_are_refused_with_invalid_expression() {
    let server = server(
        "jobs.define('filters', async ({ payload }) => {
    const out = []
    const hint = /use isNull\\(x\\), or not\\(isNull\\(x\\)\\)/
    for (const view of [db, db.as(payload.user)]) {
        try { await view.find('notes/notes', { where: eq('notes/authors', 'name', 'x') }); out.push('ran') } catch (error) { out.push(error.code) }
        try { await view.find('notes/notes', { where: eq('notes/notes', 'title', null) }); out.push('ran') } catch (error) { out.push(error.code + ' ' + hint.test(error.message)) }
        try { await view.find('notes/notes', { where: { owner: { _eq: null } } }); out.push('ran') } catch (error) { out.push(error.code + ' ' + hint.test(error.message)) }
    }
    return out
})
",
    );
    let result = server.run("filters", &format!("{{\"user\":{}}}", user_json(&alice()))).unwrap();
    let one = ["invalid_expression", "invalid_expression true", "invalid_expression true"];
    let expected: Vec<&str> = one.iter().chain(one.iter()).copied().collect();
    assert_eq!(json(&result), serde_json::json!(expected));
}

#[test]
fn a_before_hook_that_returns_the_record_is_a_server_error() {
    let server = server("hooks.before('notes/notes', 'create', ({ record }) => ({ ...record, title: 'x' }))\n");
    let before = events::with_field("event", "hook_failed").len();
    let error = server.write(&alice(), vec![insert(note("n1", "alice", false, "y"))]).unwrap_err();
    assert_eq!(error.code(), "server_error");
    assert_eq!(error.to_string(), "the server could not do this write");
    assert!(server.get(&notes(), "n1").is_none());
    let failed: Vec<_> = events::with_field("event", "hook_failed")
        .into_iter()
        .filter(|event| event.fields.get("request_id").is_some_and(|id| id == "primitives-test"))
        .filter(|event| event.fields.values().any(|value| value.contains("change record in place")))
        .collect();
    assert!(events::with_field("event", "hook_failed").len() > before);
    assert_eq!(failed.len(), 1, "{failed:?}");
}

#[test]
fn a_value_that_cannot_be_stored_is_invalid_row_with_its_field() {
    let server = server(
        "hooks.before('notes/notes', 'create', ({ record }) => {
    if (record.title === 'u') record.title = undefined
    else if (record.title === 'n') record.title = NaN
    else if (record.title === 'd') record.title = new Date()
    else record.count = 2 ** 53 + 1
})
",
    );
    for (id, title, field) in [("u", "u", "title"), ("n", "n", "title"), ("d", "d", "title"), ("c", "c", "count")] {
        match server.write(&alice(), vec![insert(note(id, "alice", false, title))]) {
            Err(error) => {
                assert_eq!((error.code(), error.field()), ("invalid_row", Some(field)), "{title}: {error}");
            }
            Ok(written) => panic!("{title}: the write passed: {written:?}"),
        }
        assert!(server.get(&notes(), id).is_none(), "{title}: a row was stored");
    }
}

/// A row above the store limit that a hook writes, and whose refusal it does not catch, is the refusal of the write.
#[test]
fn an_uncaught_row_too_large_of_a_hook_reaches_the_client() {
    let au = test_id("au");
    let server = server(&format!(
        "hooks.before('notes/notes', 'create', async ({{ db }}) => {{
    await db.create('notes/authors', {{ id: '{au}', name: 'x'.repeat(16 * 1024 * 1024) }})
}})
"
    ));
    let error = server.write(&alice(), vec![insert(note("n1", "alice", false, "t"))]).unwrap_err();
    assert_eq!((error.code(), error.field()), ("row_too_large", Some("name")), "{error}");
    assert!(server.get(&notes(), "n1").is_none());
}

#[test]
fn a_hook_that_catches_a_database_error_goes_on() {
    let (aq, au) = (test_id("aq"), test_id("au"));
    let server = server(&format!(
        "hooks.before('notes/notes', 'create', async ({{ record, user, db }}) => {{
    try {{ await db.as(user).update('notes/notes', '{aq}', {{ title: 'x' }}) }} catch (error) {{ record.title = error.code }}
    await db.create('notes/authors', {{ id: '{au}', name: 'z' }})
}})
"
    ));
    server.seed(vec![insert(note("aq", "alice", false, "aq"))]);
    server.write(&bob(), vec![insert(note("b1", "bob", false, "x"))]).unwrap();
    assert_eq!(server.title("b1"), Some(text("rule_denied")));
    assert!(server.get(&authors(), "au").is_some());
    assert_eq!(server.title("aq"), Some(text("aq")));
}

#[test]
fn a_read_in_a_hook_sees_the_batch_so_far_and_not_its_own_record() {
    let server = server(
        "hooks.before('notes/notes', 'create', async ({ record, db }) => {
    record.count = (await db.find('notes/notes')).length
})
",
    );
    server.write(&alice(), vec![insert(note("n1", "alice", false, "x")), insert(note("n2", "alice", false, "y"))]).unwrap();
    let count = |id: &str| server.get(&notes(), id).and_then(|row| row.get("count").cloned());
    assert_eq!((count("n1"), count("n2")), (Some(Value::Int(0)), Some(Value::Int(1))));
}

#[test]
fn new_id_is_a_ulid_and_db_create_fills_the_id() {
    let server = server(
        "jobs.define('ids', async () => {
    const id = newId()
    const made = await db.create('notes/authors', { name: 'x' })
    return [id, made.id]
})
",
    );
    let result = json(&server.run("ids", "null").unwrap());
    let ids: Vec<String> = serde_json::from_value(result).unwrap();
    assert!(ids.iter().all(|id| is_ulid(id)), "{ids:?}");
    assert!(ids[0] < ids[1], "the ids do not go up: {ids:?}");
    assert!(server.db.get_record(&Authority::Full, &authors(), &RowId::from(ids[1].clone())).unwrap().is_some());
}

#[test]
fn a_wrong_argument_type_is_a_type_error_that_names_the_primitive() {
    let server = server(
        "jobs.define('types', async () => {
    const out = []
    const tries = [
        () => db.get(1, 'x'),
        () => db.find('notes/notes', { orderBy: 'title' }),
        () => db.as({ id: 1 }),
        () => can(null, 'read', 'notes/notes', {}),
        () => db.create('notes/notes', 5),
        () => db.batch('x'),
    ]
    for (let i = 0; i < tries.length; i++) {
        try { await tries[i](); out.push('ran') } catch (error) { out.push(error instanceof TypeError ? error.message.split(':')[0] : 'other ' + error.message) }
    }
    return out
})
",
    );
    let result = server.run("types", "null").unwrap();
    assert_eq!(json(&result), serde_json::json!(["db.get", "db.find", "db.as", "can", "db.create", "db.batch"]));
}

#[test]
fn a_guard_that_calls_the_db_view_of_a_hook_saved_in_a_global_cannot_write() {
    let a1 = test_id("a1");
    let server = server(&format!(
        "let saved = null
hooks.before('notes/notes', 'create', ({{ db }}) => {{ saved = db }})
hooks.guard('notes/notes', 'update', async () => {{
    let code = 'ran'
    try {{ await saved.create('notes/authors', {{ id: '{a1}', name: 'x' }}) }} catch (error) {{ code = error.code }}
    throw reject('seen', code)
}})
"
    ));
    server.write(&alice(), vec![insert(note("n1", "alice", false, "x"))]).unwrap();
    let update = Op::Update { collection: notes(), id: test_id("n1").into(), set: [("title".to_string(), text("y"))].into() };
    match server.write(&alice(), vec![update]) {
        Err(WriteError::Rejected { message, .. }) => assert_eq!(message, "unavailable_here"),
        other => panic!("expected the rejection of the guard, got {other:?}"),
    }
    assert!(server.get(&authors(), "a1").is_none());
}

/// The bound of a hold of the writer in the tests of two calls with an open transaction: the transaction limit of the
/// pool (G107). The limits of the database are one hour, so a move of the clock past this bound ends the hold and not
/// the transaction.
const HOLD_BOUND: Duration = Duration::from_secs(1);

/// The server of `body` for a test where a call starts while another call holds a transaction open: the pool's bound
/// of a hold is `HOLD_BOUND`, and the limits of the database are one hour.
fn hold_server(body: &str) -> Server {
    let guard_limits = HookLimits { db_transaction: HOLD_BOUND, db_transaction_wall: HOLD_BOUND, ..HookLimits::default() };
    let settings = PoolSettings { guard_limits, ..settings() };
    let hour = support::HOUR;
    let hook_limits = HookLimits {
        record: hour,
        commit: hour,
        transaction: hour,
        wall: hour,
        db_transaction: hour,
        db_transaction_wall: hour,
        ..HookLimits::default()
    };
    let options = Options { hook_limits, ..options() };
    server_with(body, settings, options)
}

impl Server {
    /// Moves the clock past the bound of the hold of the writer and wakes the held limits: a call that holds a
    /// transaction open no longer holds the starts of its thread back (G107), and the transaction goes on.
    fn pass_the_hold(&self) {
        self.timer.advance(HOLD_BOUND + Duration::from_millis(1));
        self.pool.wake_limits_for_tests();
    }
}

#[test]
fn two_calls_on_one_shared_thread_have_each_their_own_writer_scope() {
    let (n1, owner) = (test_id("n1"), test_id("alice"));
    let server = hold_server(&format!(
        "jobs.define('a', () => db.transaction(async (tx) => {{
    await tx.create('notes/notes', {{ id: '{n1}', owner: '{owner}', private: false, title: 'a' }})
    let code = 'ran'
    try {{ await db.get('notes/notes', '{n1}') }} catch (error) {{ code = error.code }}
    await __test.wait('a')
    return code
}}))
jobs.define('b', async () => {{
    await db.get('notes/notes', '{n1}')
    return 'read'
}})
"
    ));
    let runtime = tokio_runtime();
    let a = server.job(&runtime, "a", "null");
    seen(&server.pool, "wait:a");
    // A's open transaction holds the starts of the thread back until the bound of its hold (G107).
    server.pass_the_hold();
    let b = server.job(&runtime, "b", "null");
    assert_eq!(within_guard(&b, "the result of B"), Ok("\"read\"".to_string()));
    server.pool.open_for_tests("a");
    assert_eq!(within_guard(&a, "the result of A"), Ok("\"unavailable_here\"".to_string()));
    assert_eq!(server.title("n1"), Some(text("a")));
}

#[test]
fn a_hooked_write_of_a_job_runs_its_hooks_on_a_write_runtime() {
    let (n1, owner) = (test_id("n1"), test_id("alice"));
    let server = server(&format!(
        "let seen = 'fresh'
hooks.before('notes/notes', 'create', async ({{ record }}) => {{
    await __test.wait('g')
    record.title = seen
}})
jobs.define('j', async () => {{
    seen = 'job'
    await db.create('notes/notes', {{ id: '{n1}', owner: '{owner}', private: false, title: 'x' }})
    return 'ok'
}})
"
    ));
    server.pool.gate_hooks_for_tests("g");
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "j", "null");
    wait_for(&server.pool, |counts| counts.server_sessions == 1);
    seen(&server.pool, "wait:g");
    server.pool.open_for_tests("g");
    assert_eq!(within_guard(&job, "the result of the job"), Ok("\"ok\"".to_string()));
    assert_eq!(server.title("n1"), Some(text("fresh")));
}

#[test]
fn a_write_with_no_hooked_collection_takes_no_write_runtime() {
    let a1 = test_id("a1");
    let server = server(&format!(
        "{HOOKED}jobs.define('j', async () => {{
    await db.create('notes/authors', {{ id: '{a1}', name: 'x' }})
    return 'ok'
}})
"
    ));
    let held = [server.pool.lease().unwrap(), server.pool.lease().unwrap()];
    assert_eq!(server.run("j", "null"), Ok("\"ok\"".to_string()));
    assert_eq!(server.pool.counts().free_write, 0);
    assert!(server.get(&authors(), "a1").is_some());
    drop(held);
}

#[test]
fn a_transaction_of_a_job_takes_its_write_runtime_before_the_writer() {
    let (t1, owner) = (test_id("t1"), test_id("alice"));
    let settings = PoolSettings { server_sessions: 1, queue_wait: Duration::from_secs(3600), ..settings() };
    let server = server_with(
        &format!(
            "{HOOKED}jobs.define('t', () => db.transaction(async (tx) => {{
    await __test.wait('t')
    await tx.create('notes/notes', {{ id: '{t1}', owner: '{owner}', private: false, title: 't' }})
    return 'ok'
}}))
"
        ),
        settings,
        options(),
    );
    let runtime = tokio_runtime();
    let t = server.job(&runtime, "t", "null");
    seen(&server.pool, "wait:t");
    let c1 = server.write_on_thread(&alice(), vec![insert(note("c1", "alice", false, "c1"))]);
    wait_for(&server.pool, |counts| counts.free_write == 0);
    let c2 = server.write_on_thread(&alice(), vec![insert(note("c2", "alice", false, "c2"))]);
    wait_for(&server.pool, |counts| counts.free_write == 0 && counts.waiting_sessions == 1);
    server.pool.open_for_tests("t");
    assert_eq!(within_guard(&t, "the result of T"), Ok("\"ok\"".to_string()));
    assert!(within_guard(&c1, "the first client write").is_ok());
    assert!(within_guard(&c2, "the second client write").is_ok());
    let seq = server.seq("t1");
    assert!(seq < server.seq("c1") && seq < server.seq("c2"), "T did not commit first: {seq}, {}, {}", server.seq("c1"), server.seq("c2"));
}

#[test]
fn no_write_runtime_in_time_throws_server_busy_in_the_job() {
    let (n1, owner) = (test_id("n1"), test_id("alice"));
    let body = format!(
        "{HOOKED}jobs.define('j', async () => {{
    try {{ return (await db.create('notes/notes', {{ id: '{n1}', owner: '{owner}', private: false, title: 'x' }})).id }} catch (error) {{ return error.code }}
}})
"
    );
    // The wait of the queue is on the held timer: it ends when the test moves the timer past `queue_wait` (less than
    // the call limit), not by real time.
    let server = server_with(&body, settings(), options());
    let held = [server.pool.lease().unwrap(), server.pool.lease().unwrap()];
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "j", "null");
    wait_for(&server.pool, |counts| counts.waiting_server_sessions == 1);
    server.advance(settings().queue_wait);
    assert_eq!(within_guard(&job, "the end of the job"), Ok("\"server_busy\"".to_string()));
    assert!(server.get(&notes(), "n1").is_none());
    // A session that waits gets the next free runtime.
    let job = server.job(&runtime, "j", "null");
    wait_for(&server.pool, |counts| counts.waiting_server_sessions == 1);
    drop(held);
    assert_eq!(within_guard(&job, "the end of the job"), Ok(format!("\"{n1}\"")));
    assert!(server.get(&notes(), "n1").is_some());
}

/// The jobs of the tests of the end of a call with an open transaction.
fn ending_jobs() -> String {
    let owner = test_id("alice");
    let (n1, n3) = (test_id("n1"), test_id("n3"));
    format!(
        "jobs.define('oom', () => db.transaction(async (tx) => {{
    await tx.create('notes/notes', {{ id: '{n1}', owner: '{owner}', private: false, title: 'n1' }})
    const held = []
    for (;;) held.push({{ i: held.length }})
}}))
jobs.define('hold', () => db.transaction(async (tx) => {{
    await tx.create('notes/notes', {{ id: '{n1}', owner: '{owner}', private: false, title: 'n1' }})
    await __test.wait('hold')
}}))
jobs.define('keep', () => db.transaction(async (tx) => {{
    await tx.create('notes/notes', {{ id: '{n3}', owner: '{owner}', private: false, title: 'n3' }})
    await __test.wait('keep')
    return 'kept'
}}))
jobs.define('fill', () => {{
    const held = []
    for (;;) held.push({{ i: held.length }})
}})
jobs.define('panic', async () => {{ __test.panic() }})
"
    )
}

/// The `hook_timeout` events of the transactions of this test: there must be none.
fn transaction_timeouts() -> usize {
    events::with_field("event", "hook_timeout")
        .into_iter()
        .filter(|event| event.fields.get("limit").is_some_and(|limit| limit == "db_transaction"))
        .count()
}

#[test]
fn the_end_of_a_call_rolls_back_its_open_transaction_and_the_writer_goes_on() {
    let before = transaction_timeouts();
    // (a) The memory limit of the call.
    let memory = server(&ending_jobs());
    // The end kind is the heap at the failure (facts 13.5, "A job that runs out of memory inside `db.transaction`"):
    // the wrapper of `db.transaction` catches the `null` form and awaits its rollback, and that await can fail to
    // allocate, so the call ends `NeverEnds`; the `InternalError` form ends it `OutOfMemory`. This test proves the
    // rollback and the writer going on with either end.
    let ended = memory.run("oom", "null");
    assert!(matches!(ended, Err(CallError::OutOfMemory | CallError::NeverEnds)), "{ended:?}");
    memory.write(&alice(), vec![insert(note("n2", "alice", false, "n2"))]).unwrap();
    assert!(memory.get(&notes(), "n1").is_none());
    // (b) The end of the thread.
    // A's open transaction holds the starts of the thread back until the bound of its hold (G107).
    let ended = hold_server(&ending_jobs());
    let runtime = tokio_runtime();
    let a = ended.job(&runtime, "hold", "null");
    seen(&ended.pool, "wait:hold");
    ended.pass_the_hold();
    let b = ended.job(&runtime, "panic", "null");
    assert_eq!(within_guard(&b, "the result of B"), Err(CallError::Recreated("panic")));
    assert_eq!(within_guard(&a, "the result of A"), Err(CallError::Recreated("panic")));
    ended.write(&alice(), vec![insert(note("n2", "alice", false, "n2"))]).unwrap();
    assert!(ended.get(&notes(), "n1").is_none());
    // (c) The memory of another call ends no transaction.
    let other = hold_server(&ending_jobs());
    let a = other.job(&runtime, "keep", "null");
    seen(&other.pool, "wait:keep");
    other.pass_the_hold();
    let b = other.job(&runtime, "fill", "null");
    assert_eq!(within_guard(&b, "the result of B"), Err(CallError::OutOfMemory));
    other.pool.open_for_tests("keep");
    assert_eq!(within_guard(&a, "the result of A"), Ok("\"kept\"".to_string()));
    assert_eq!(other.title("n3"), Some(text("n3")));
    assert_eq!(transaction_timeouts(), before, "a transaction waited for its limit");
}

#[test]
fn the_guards_of_a_db_as_user_write_of_a_job_run_before_its_transaction() {
    let server = server(
        "hooks.guard('notes/notes', 'create', ({ values }) => { if (values.title === 'no') throw reject('no_title', 'no') })
hooks.guard('notes/notes', 'update', ({ old }) => { throw reject(old === null ? 'none' : 'some', 'x') })
jobs.define('j', async ({ payload }) => {
    try {
        if (payload.id === null) await db.as(payload.user).create('notes/notes', { owner: payload.user.id, private: false, title: 'no' })
        else await db.as(payload.user).update('notes/notes', payload.id, { title: 'x' })
        return 'ran'
    } catch (error) {
        return error.code + ' ' + error.reason
    }
})
",
    );
    server.seed(vec![insert(note("bq", "bob", false, "bq")), insert(note("bp", "bob", true, "bp"))]);
    let run = |id: Option<&str>| {
        let id = id.map_or("null".to_string(), |id| format!("\"{}\"", test_id(id)));
        server.run("j", &format!("{{\"user\":{},\"id\":{id}}}", user_json(&alice()))).unwrap()
    };
    assert_eq!(run(None), "\"rejected no_title\"");
    assert_eq!(server.db.find_records(&Authority::Full, &notes(), None, &[], None).unwrap().len(), 2, "a row was stored");
    assert_eq!(run(Some("bq")), "\"rejected some\"");
    assert_eq!(run(Some("bp")), "\"rejected none\"");
}

#[test]
fn a_transaction_that_waits_for_the_writer_ends_with_its_call() {
    let (server, call_limit) = held_writer_server(
        "hooks.before('notes/notes', 'create', async ({ record }) => { if (record.title === 'held') await __test.wait('w') })
jobs.define('t', () => db.transaction(async () => 1))
",
    );
    server.pool.gate_hooks_for_tests("w");
    let first = server.write_on_thread(&alice(), vec![insert(note("c1", "alice", false, "held"))]);
    seen(&server.pool, "wait:w");
    // The tokio runtime lives past the gate: its blocking task still waits for "begun" after the job ended.
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "t", "null");
    // The job holds its server session: its transaction goes to the writer, which the gate holds. Then its limit ends:
    // the wall backstop, as the job waits off the CPU (ruling 14 of g88).
    wait_for(&server.pool, |counts| counts.server_sessions == 1);
    server.advance_wall(ferrobase_js::call_backstop(call_limit));
    assert_eq!(within_guard(&job, "the end of the job"), Err(CallError::Timeout(TimeoutOf::Call)));
    server.pool.open_for_tests("w");
    let first = within_guard(&first, "the first client write").unwrap();
    let second = server.write(&alice(), vec![insert(note("c2", "alice", false, "c2"))]).unwrap();
    assert_eq!(second.seq, first.seq + 1, "the transaction that the job left made a commit");
    wait_for(&server.pool, |counts| counts.server_sessions == 0);
}

#[test]
fn a_read_that_the_writer_stopped_throws_server_busy_in_the_job() {
    let options = Options { wal_ceiling: 1024 * 1024, ..options() };
    let server = server_with(
        "jobs.define('read', async () => {
    __test.mark('reading')
    try { await db.sql`WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) AS n FROM c`; return 'ended' } catch (error) { return error.code + ': ' + error.message }
})
",
        settings(),
        options,
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "read", "null");
    seen(&server.pool, "mark:reading");
    // Each commit of 64 KiB starts a stop round once the WAL is above its ceiling; the rounds go on until the read is
    // stopped and the job answers. The count bounds the loop: a read that is never stopped fails the test. 256 commits
    // are 16 MiB: 16 of them take the WAL above the ceiling of 1 MiB, and each 4 after that (a quarter of the ceiling)
    // make one more round, so the read gets 60 rounds. One round while its statement runs stops it; the many rounds
    // are for a statement that starts after the first rounds (`mark:reading` comes before the call).
    let mut answer = None;
    for number in 0..256 {
        let body = "x".repeat(64 * 1024);
        server.seed(vec![Op::Insert {
            collection: authors(),
            row: [("id".to_string(), Value::Text(test_id(&format!("w{number}")))), ("name".to_string(), Value::Text(body))].into(),
        }]);
        if let Ok(result) = job.try_recv() {
            answer = Some(result);
            break;
        }
    }
    let answer = answer.unwrap_or_else(|| within_guard(&job, "the result of the read"));
    // The message names the cause of another code (SQLite's codes of a `storage` error).
    assert!(answer.as_ref().is_ok_and(|text| text.starts_with("\"server_busy: ")), "{answer:?}");
}

// The fixes after the review of Task 13 (F1, F2, F3), and the review's probes as tests.

/// F1: a guard reads as the user of the write, outside a transaction (a write of `db.as(user)` of a job) and inside
/// one (`tx.as(user)`): bob's private note is not in alice's read, alice's public note is.
#[test]
fn a_guard_reads_as_its_user_outside_and_inside_a_transaction() {
    let server = server(
        "hooks.guard('notes/notes', 'create', async ({ db }) => {
    let seen
    try { seen = String((await db.find('notes/notes')).length) } catch (e) { seen = e.code + ':' + e.message }
    throw reject('seen', seen)
})
jobs.define('tx', async ({ payload }) => {
    try { await db.transaction((tx) => tx.as(payload.user).create('notes/notes', { owner: payload.user.id, private: false, title: 't' })); return 'ran' } catch (e) { return e.code + ' ' + e.message }
})
jobs.define('out', async ({ payload }) => {
    try { await db.as(payload.user).create('notes/notes', { owner: payload.user.id, private: false, title: 't' }); return 'ran' } catch (e) { return e.code + ' ' + e.message }
})
",
    );
    server.seed(vec![insert(note("n1", "alice", false, "public")), insert(note("n2", "bob", true, "private"))]);
    let payload = format!("{{\"user\":{}}}", user_json(&alice()));
    assert_eq!(server.run("out", &payload), Ok("\"rejected 1\"".to_string()));
    assert_eq!(server.run("tx", &payload), Ok("\"rejected 1\"".to_string()));
}

/// The write guard of a Rust package in the tests (plan dav-4, Task 3c): it refuses a create of a note with the title
/// `rust-no`.
struct TitleGuard;

/// A test guard on `notes/notes`: it refuses a create or an update with the title `rust-no`, and a delete of a note whose
/// title is `rust-keep`.
impl ferrobase_data::WriteGuard for TitleGuard {
    fn covers(&self, collection: &CollectionName, _operation: ferrobase_data::Operation) -> bool {
        *collection == notes()
    }

    fn check(&self, op: &ferrobase_data::GuardedOp<'_>) -> Result<(), WriteError> {
        let title = |row: Option<&Row>| match row.and_then(|row| row.get("title")) {
            Some(Value::Text(title)) => title.clone(),
            _ => String::new(),
        };
        if op.operation == ferrobase_data::Operation::Delete && title(op.old) == "rust-keep" {
            return Err(WriteError::Rejected { reason: "rust_keep".into(), message: "kept".into(), field: None });
        }
        if title(op.values) == "rust-no" {
            return Err(WriteError::Rejected { reason: "rust_no".into(), message: "no".into(), field: Some("title".into()) });
        }
        Ok(())
    }
}

/// A test guard whose `covers` panics for `notes/notes` (fix round 1, item 4).
struct PanicGuard;

impl ferrobase_data::WriteGuard for PanicGuard {
    fn covers(&self, collection: &CollectionName, _operation: ferrobase_data::Operation) -> bool {
        assert!(*collection != notes(), "the test guard panics in covers");
        false
    }

    fn check(&self, _op: &ferrobase_data::GuardedOp<'_>) -> Result<(), WriteError> {
        Ok(())
    }
}

/// The jobs of the guard tests: a write of `db.as(user)` (`out`), of `tx.as(user)` (`tx`, `txupdate`, `txdelete`) and
/// with full authority (`system`). Each gives `ran`, or the code and the reason of its error.
const GUARD_JOBS: &str = "jobs.define('out', async ({ payload }) => {
    try { await db.as(payload.user).create('notes/notes', { owner: payload.user.id, private: false, title: payload.title }); return 'ran' } catch (e) { return e.code + ' ' + e.reason }
})
jobs.define('tx', async ({ payload }) => {
    try { await db.transaction((tx) => tx.as(payload.user).create('notes/notes', { owner: payload.user.id, private: false, title: payload.title })); return 'ran' } catch (e) { return e.code + ' ' + e.reason }
})
jobs.define('txupdate', async ({ payload }) => {
    try { await db.transaction((tx) => tx.as(payload.user).update('notes/notes', payload.id, { title: payload.title })); return 'ran' } catch (e) { return e.code + ' ' + e.reason }
})
jobs.define('txdelete', async ({ payload }) => {
    try { await db.transaction((tx) => tx.as(payload.user).delete('notes/notes', payload.id)); return 'ran' } catch (e) { return e.code + ' ' + e.reason }
})
jobs.define('system', async ({ payload }) => {
    try { await db.create('notes/notes', { owner: payload.user.id, private: false, title: payload.title }); return 'ran' } catch (e) { return e.code + ' ' + e.reason }
})
";

/// Plan dav-4, Task 3c: the guard of a Rust package runs for a write of `db.as(user)` (before the transaction) and of
/// `tx.as(user)` (inside it), also in a bundle with no hook (no session). Its refusal is the refusal of the write, and
/// no row is stored. The twins: another title passes, and a system write (`db` with full authority) runs no guard.
#[test]
fn a_rust_guard_runs_for_db_as_user_and_tx_as_user() {
    let server = server(GUARD_JOBS);
    server.db.write_guards().add(&PackageName::parse("guarded").unwrap(), Arc::new(TitleGuard));
    let run = |job: &str, title: &str| server.run(job, &format!("{{\"user\":{},\"title\":\"{title}\"}}", user_json(&alice())));
    let count = || server.db.find_records(&Authority::Full, &notes(), None, &[], None).unwrap().len();
    assert_eq!(run("out", "rust-no"), Ok("\"rejected rust_no\"".to_string()));
    assert_eq!(run("tx", "rust-no"), Ok("\"rejected rust_no\"".to_string()));
    assert_eq!(count(), 0, "a refused write stored a row");
    assert_eq!(run("out", "ok"), Ok("\"ran\"".to_string()), "the twin of db.as(user)");
    assert_eq!(run("tx", "ok"), Ok("\"ran\"".to_string()), "the twin of tx.as(user)");
    assert_eq!(run("system", "rust-no"), Ok("\"ran\"".to_string()), "no guard runs for a system write");
    assert_eq!(count(), 3);
}

/// A test guard that covers the updates of `notes/notes` and counts its checks.
struct CountingUpdates(Arc<std::sync::atomic::AtomicUsize>);

impl ferrobase_data::WriteGuard for CountingUpdates {
    fn covers(&self, collection: &CollectionName, operation: ferrobase_data::Operation) -> bool {
        *collection == notes() && operation == ferrobase_data::Operation::Update
    }

    fn check(&self, _op: &ferrobase_data::GuardedOp<'_>) -> Result<(), WriteError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

/// Plan dav-4, Task 3d, fix round 1 (Important 1): a `db.as(user)` write of server code carries one claim over all its
/// attempts. The guarded note changes after the guards of attempt 1 read it, so the writer refuses attempt 1 with
/// `write_conflict` and puts the claim back; attempt 2 runs the guard again and commits with the same claim.
#[test]
fn a_db_as_user_write_runs_again_after_a_conflict_with_the_same_claim() {
    let server = server(
        "jobs.define('up', async ({ payload }) => {
    try { await db.as(payload.user).update('notes/notes', payload.id, { title: 'mine' }); return 'ran' } catch (e) { return e.code }
})
",
    );
    server.seed(vec![insert(note("nu", "alice", false, "first"))]);
    let checks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    server.db.write_guards().add(&PackageName::parse("counting").unwrap(), Arc::new(CountingUpdates(checks.clone())));
    let hold = server.db.hold_after_guards_for_tests(1);
    let payload = format!("{{\"user\":{},\"id\":\"{}\"}}", user_json(&alice()), test_id("nu"));
    let ran = std::thread::scope(|scope| {
        let job = ferrobase_log::spawn_scoped(scope, || server.run("up", &payload));
        hold.reached.recv_timeout(support::HANG_GUARD).expect("the write reaches the hold after its guards");
        let set: Row = [("title".to_string(), text("between"))].into_iter().collect();
        server.db.write_as(&Authority::Full, vec![Op::Update { collection: notes(), id: RowId::from(test_id("nu")), set }]).unwrap();
        hold.release.send(()).unwrap();
        job.join().unwrap()
    });
    assert_eq!(ran, Ok("\"ran\"".to_string()), "attempt 2 commits with the same claim");
    assert_eq!(checks.load(std::sync::atomic::Ordering::SeqCst), 2, "the guard ran again on the new note");
    assert_eq!(server.title("nu"), Some(text("mine")));
}

/// Plan dav-4, Task 3d, fix round 3 (Minor A): the call of a `db.as(user)` write ends while the writer holds its begun
/// attempt 1 (the end gives the claim up and waits). Attempt 1 gets `write_conflict`, the writer gives it back, and the
/// claim is gone: the retry stops before its guards. So the guard runs one time, after the end it runs no more (a
/// keyed refusal cannot be stored after the end), and the row keeps the value of the other write.
#[test]
fn the_retry_of_a_db_as_user_write_after_the_end_of_its_call_runs_no_guard() {
    let server = server(
        "jobs.define('up', async ({ payload }) => {
    await db.as(payload.user).update('notes/notes', payload.id, { title: 'mine' }); return 'ran'
})
",
    );
    server.seed(vec![insert(note("nu", "alice", false, "first"))]);
    let checks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    server.db.write_guards().add(&PackageName::parse("counting").unwrap(), Arc::new(CountingUpdates(checks.clone())));
    let hold = server.db.hold_after_guards_for_tests(1);
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "up", &format!("{{\"user\":{},\"id\":\"{}\"}}", user_json(&alice()), test_id("nu")));
    hold.reached.recv_timeout(support::HANG_GUARD).expect("the write reaches the hold after its guards");
    let set: Row = [("title".to_string(), text("between"))].into_iter().collect();
    server.db.write_as(&Authority::Full, vec![Op::Update { collection: notes(), id: RowId::from(test_id("nu")), set }]).unwrap();
    let (begun, go_on) = server.db.hold_next_write_for_tests("write_begun");
    hold.release.send(()).unwrap();
    let begun = runtime.block_on(async { tokio::time::timeout(support::HANG_GUARD, begun).await });
    begun.expect("the writer holds the begun write").expect("the hold");
    server.pool.end_limits_for_tests();
    seen(&server.pool, "call_end:waits_for_write");
    go_on.send(()).unwrap();
    assert_eq!(within_guard(&job, "the end of the job"), Err(CallError::Timeout(TimeoutOf::Call)));
    assert_eq!(checks.load(std::sync::atomic::Ordering::SeqCst), 1, "a guard ran after the end of the call");
    assert_eq!(server.title("nu"), Some(text("between")));
}

/// Fix round 1, item 7: the guard of a Rust package runs for an update and a delete of `tx.as(user)` (the update and
/// delete branches of the write inside the transaction). The update with the title `rust-no` and the delete of the note
/// `rust-keep` are refused and change nothing; the twins (another title, the delete of another note) pass.
#[test]
fn a_rust_guard_runs_for_an_update_and_a_delete_of_tx_as_user() {
    let server = server(GUARD_JOBS);
    server.seed(vec![insert(note("rk", "alice", false, "rust-keep")), insert(note("ru", "alice", false, "u"))]);
    server.db.write_guards().add(&PackageName::parse("guarded").unwrap(), Arc::new(TitleGuard));
    let run = |job: &str, id: &str, title: &str| {
        let payload = format!("{{\"user\":{},\"id\":\"{}\",\"title\":\"{title}\"}}", user_json(&alice()), test_id(id));
        server.run(job, &payload)
    };
    assert_eq!(run("txupdate", "ru", "rust-no"), Ok("\"rejected rust_no\"".to_string()));
    assert_eq!(server.title("ru"), Some(text("u")), "the refused update changed nothing");
    assert_eq!(run("txdelete", "rk", ""), Ok("\"rejected rust_keep\"".to_string()));
    assert_eq!(server.title("rk"), Some(text("rust-keep")), "the refused delete changed nothing");
    assert_eq!(run("txupdate", "ru", "fine"), Ok("\"ran\"".to_string()), "the twin of the update");
    assert_eq!(run("txdelete", "ru", ""), Ok("\"ran\"".to_string()), "the twin of the delete");
    assert_eq!(server.title("ru"), None, "the twin deleted the note");
}

/// Fix round 1, item 4: a guard whose `covers` panics fails the write closed (`server_error`), on the path before the
/// transaction (`db.as(user)`) and on the writer thread (`tx.as(user)`), and stores no row. The writer is not stopped:
/// it takes the next write (a system write, which runs no guard), and a user's write after the guard is gone.
#[test]
fn a_guard_whose_covers_panics_fails_the_write_and_the_writer_runs_on() {
    let server = server(GUARD_JOBS);
    let name = PackageName::parse("panics").unwrap();
    server.db.write_guards().add(&name, Arc::new(PanicGuard));
    let run = |job: &str, title: &str| server.run(job, &format!("{{\"user\":{},\"title\":\"{title}\"}}", user_json(&alice())));
    let count = || server.db.find_records(&Authority::Full, &notes(), None, &[], None).unwrap().len();
    assert_eq!(run("out", "a"), Ok("\"server_error undefined\"".to_string()));
    assert_eq!(run("tx", "b"), Ok("\"server_error undefined\"".to_string()));
    assert_eq!(count(), 0, "a failed write stored a row");
    assert_eq!(run("system", "c"), Ok("\"ran\"".to_string()), "the writer takes the next write");
    server.db.write_guards().remove(&name);
    assert_eq!(run("tx", "d"), Ok("\"ran\"".to_string()), "a user's write runs when the guard is gone");
    assert_eq!(count(), 2);
}

/// F2: a record write of a job whose call ended (its limit) while the write waited for the writer is not stored, and
/// its server session is given back. Spec 8.9: the job runs again, so a late commit would store the write twice.
#[test]
fn the_write_of_a_call_that_ended_while_it_waited_is_not_stored() {
    let (n9, owner) = (test_id("n9"), test_id("alice"));
    let (server, call_limit) = held_writer_server(&format!(
        "hooks.before('notes/notes', 'create', async ({{ record }}) => {{ if (record.title === 'held') await __test.wait('w') }})
jobs.define('j', async () => {{ await db.create('notes/notes', {{ id: '{n9}', owner: '{owner}', private: false, title: 'late' }}); return 'ok' }})
"
    ));
    server.pool.gate_hooks_for_tests("w");
    let first = server.write_on_thread(&alice(), vec![insert(note("c1", "alice", false, "held"))]);
    seen(&server.pool, "wait:w");
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "j", "null");
    // The job holds its server session: its write goes to the writer, which the gate holds. Then its limit ends: the
    // wall backstop, as the job waits off the CPU (ruling 14 of g88).
    wait_for(&server.pool, |counts| counts.server_sessions == 1);
    server.advance_wall(ferrobase_js::call_backstop(call_limit));
    assert_eq!(within_guard(&job, "the end of the job"), Err(CallError::Timeout(TimeoutOf::Call)));
    server.pool.open_for_tests("w");
    let first = within_guard(&first, "the first client write").unwrap();
    wait_for(&server.pool, |counts| counts.server_sessions == 0);
    let second = server.write(&alice(), vec![insert(note("c2", "alice", false, "c2"))]).unwrap();
    assert_eq!(second.seq, first.seq + 1, "the write of the job that ended made no commit");
    assert_eq!(server.title("n9"), None);
}

/// Task 14 fixes, item 1 (the review's probe 2): no write commits after the end of its call. The writer has begun the
/// job's `create` (its `before` hook waits at a gate) when the limit of the call ends: the end of the call waits for the
/// writer's answer (the hook limits bound that wait), and `Timeout(Call)` comes after it. So when the job's result
/// arrives, the row is already stored. Mutation: the end of the call does not wait for a begun write → the request
/// `call_end:waits_for_write` never comes (hang guard), and the job ends while the gate is closed.
#[test]
fn the_end_of_a_call_waits_for_a_write_that_the_writer_has_begun() {
    let (n9, owner) = (test_id("n9"), test_id("alice"));
    let server = server(&format!(
        "hooks.before('notes/notes', 'create', async ({{ record }}) => {{ if (record.title === 'late') await __test.wait('w') }})
jobs.define('j', async () => {{ await db.create('notes/notes', {{ id: '{n9}', owner: '{owner}', private: false, title: 'late' }}); return 'ok' }})
"
    ));
    server.pool.gate_hooks_for_tests("w");
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "j", "null");
    seen(&server.pool, "wait:w");
    server.pool.end_limits_for_tests();
    seen(&server.pool, "call_end:waits_for_write");
    assert!(job.try_recv().is_err(), "the call ended while the writer ran its write");
    assert_eq!(server.title("n9"), None);
    server.pool.open_for_tests("w");
    assert_eq!(within_guard(&job, "the end of the job"), Err(CallError::Timeout(TimeoutOf::Call)));
    assert_eq!(server.title("n9"), Some(text("late")), "the write that the writer began is stored before the call's end");
    wait_for(&server.pool, |counts| counts.server_sessions == 0);
}

// ---- Write claim: the ruling "no write commits after its call's end" on each write path of a call ----

/// A job whose `db.transaction` creates n7; the `beforeCommit` hook waits at the gate `w` while the writer commits.
fn commit_server() -> Server {
    let (n7, owner) = (test_id("n7"), test_id("alice"));
    server_with(
        &format!(
            "hooks.beforeCommit('notes/notes', async () => {{ await __test.wait('w') }})
jobs.define('j', async () => {{
    await db.transaction((tx) => tx.create('notes/notes', {{ id: '{n7}', owner: '{owner}', private: false, title: 'tx' }}))
    return 'ok'
}})
"
        ),
        settings(),
        options(),
    )
}

/// The commit of `db.transaction` that the writer has begun (its `beforeCommit` hook waits): the end of the call at its
/// limit waits for the commit, and the row is stored before the call's end.
#[test]
fn the_end_of_a_call_waits_for_the_commit_of_its_transaction() {
    let server = commit_server();
    server.pool.gate_hooks_for_tests("w");
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "j", "null");
    seen(&server.pool, "wait:w");
    server.pool.end_limits_for_tests();
    seen(&server.pool, "call_end:waits_for_write");
    assert!(job.try_recv().is_err(), "the call ended while the writer ran its commit");
    server.pool.open_for_tests("w");
    assert_eq!(within_guard(&job, "the end of the job"), Err(CallError::Timeout(TimeoutOf::Call)));
    assert_eq!(server.title("n7"), Some(text("tx")), "the commit that the writer began is stored before the call's end");
}

/// A raw write of `db.sql` outside a transaction that waits behind a held writer when its call ends: it does not run.
/// The twin: with no end of the call, the same raw write runs.
#[test]
fn a_raw_write_that_the_writer_did_not_begin_does_not_run_after_its_call_ended() {
    let n1 = test_id("n1");
    let body = format!(
        "hooks.before('notes/notes', 'create', async ({{ record }}) => {{ if (record.title === 'held') await __test.wait('w') }})
jobs.define('raw', async () => {{
    await db.sql`UPDATE notes_notes SET title = 'raw' WHERE id = ${{'{n1}'}}`
    return 'ok'
}})
"
    );
    let server = server(&body);
    server.seed(vec![insert(note("n1", "alice", false, "before"))]);
    // The twin: the raw write runs.
    assert_eq!(server.run("raw", "null"), Ok("\"ok\"".to_string()));
    assert_eq!(server.title("n1"), Some(text("raw")));
    server.seed(vec![Op::Update { collection: notes(), id: RowId::from(n1.clone()), set: [("title".to_string(), text("before"))].into() }]);
    server.pool.gate_hooks_for_tests("w");
    let held = server.write_on_thread(&alice(), vec![insert(note("c1", "alice", false, "held"))]);
    seen(&server.pool, "wait:w");
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "raw", "null");
    // The blocking task of the raw write runs (the twin made the first one): from here, only the claim stops it.
    server.pool.wait_for_requests_for_tests("outside:sql", 2);
    server.pool.end_limits_for_tests();
    assert_eq!(within_guard(&job, "the end of the job"), Err(CallError::Timeout(TimeoutOf::Call)));
    server.pool.open_for_tests("w");
    within_guard(&held, "the held client write").unwrap();
    // A write after the raw command in the writer's queue: when it is done, the raw command was reached.
    server.seed(vec![insert(note("c2", "alice", false, "after"))]);
    assert_eq!(server.title("n1"), Some(text("before")), "a raw write ran after the end of its call");
}

/// Runs the job `name` as a task that the test aborts: the drop of `Place::run` by its caller.
fn abortable(server: &Server, runtime: &tokio::runtime::Runtime, name: &str) -> tokio::task::JoinHandle<Result<String, CallError>> {
    let (pool, name) = (server.pool.clone(), name.to_string());
    ferrobase_log::spawn_on(runtime.handle(), async move { pool.run_for_tests(&name, "null").await })
}

/// The caller drops the call while the writer runs its record write (the `before` hook waits): the end cannot wait,
/// so the writer does not commit the write. The row is not stored and the sequence number does not move.
#[test]
fn a_record_write_of_a_dropped_call_does_not_commit() {
    let (n9, owner) = (test_id("n9"), test_id("alice"));
    let server = server(&format!(
        "hooks.before('notes/notes', 'create', async ({{ record }}) => {{ if (record.title === 'late') await __test.wait('w') }})
jobs.define('j', async () => {{ await db.create('notes/notes', {{ id: '{n9}', owner: '{owner}', private: false, title: 'late' }}); return 'ok' }})
"
    ));
    server.pool.gate_hooks_for_tests("w");
    let runtime = tokio_runtime();
    let job = abortable(&server, &runtime, "j");
    seen(&server.pool, "wait:w");
    job.abort();
    assert!(runtime.block_on(job).is_err_and(|error| error.is_cancelled()));
    server.pool.open_for_tests("w");
    wait_for(&server.pool, |counts| counts.server_sessions == 0);
    let before = server.write(&alice(), vec![insert(note("c1", "alice", false, "c1"))]).unwrap();
    assert_eq!(server.title("n9"), None, "the write of a dropped call committed");
    assert_eq!(before.seq, 1, "the write of the dropped call took a sequence number");
}

/// The caller drops the call while the writer runs the commit of its transaction: the commit does not happen.
#[test]
fn the_commit_of_a_dropped_call_does_not_happen() {
    let server = commit_server();
    server.pool.gate_hooks_for_tests("w");
    let runtime = tokio_runtime();
    let job = abortable(&server, &runtime, "j");
    seen(&server.pool, "wait:w");
    job.abort();
    assert!(runtime.block_on(job).is_err_and(|error| error.is_cancelled()));
    server.pool.open_for_tests("w");
    wait_for(&server.pool, |counts| counts.server_sessions == 0);
    let next = server.write(&alice(), vec![insert(note("c1", "alice", false, "c1"))]).unwrap();
    assert_eq!(server.title("n7"), None, "the commit of a dropped call happened");
    assert_eq!(next.seq, 1, "the commit of the dropped call took a sequence number");
}

/// F3: the check of the template of `db.sql` is not the guarantee: a forged array passes it, and the authorizer still
/// refuses a statement that server code may not run.
#[test]
fn a_forged_template_of_db_sql_still_meets_the_authorizer() {
    let server = server(
        "jobs.define('forged', async () => {
    const run = (text) => db.sql(Object.freeze(Object.assign([text], { raw: [text] }))).then((rows) => rows.length, (e) => e.code)
    return [await run(\"SELECT 'forged' AS v\"), await run('DELETE FROM _writes'), await run('CREATE TABLE t (x)')]
})
",
    );
    assert_eq!(server.run("forged", "null"), Ok("[1,\"forbidden_sql\",\"forbidden_sql\"]".to_string()));
}

/// Probe of the review: an endless promise chain of a job ends at the turn limit, or at the memory limit of its call,
/// and with a turn limit longer than the call limit, at the limit of the call. The chain blocks at a gate in its first
/// turn; the test moves the held timer past one limit and opens the gate.
#[test]
fn an_endless_promise_chain_of_a_job_ends_at_a_limit() {
    const CHAIN: &str =
        "jobs.define('chain', () => { __test.block('g'); const again = () => Promise.resolve().then(again); again(); return 1 })\n";
    let chain = |settings: PoolSettings, by: Duration| {
        let server = server_with(CHAIN, settings, options());
        let gate = server.pool.shared_gate_for_tests(0, "g");
        let runtime = tokio_runtime();
        let job = server.job(&runtime, "chain", "null");
        seen(&server.pool, "block:g");
        server.advance(by);
        gate.send(()).unwrap();
        within_guard(&job, "the end of the chain")
    };
    // The turn limit (1 s) is shorter than the call limit (10 s): the test moves the timer past the first only.
    let ended = chain(settings(), settings().turn_limit);
    assert!(matches!(ended, Err(CallError::OutOfMemory | CallError::Timeout(TimeoutOf::Turn))), "{ended:?}");
    let big = PoolSettings { shared_call_memory_bytes: 256 * 1024 * 1024, shared_thread_memory_bytes: 1024 * 1024 * 1024, ..settings() };
    assert_eq!(chain(big.clone(), big.turn_limit), Err(CallError::Timeout(TimeoutOf::Turn)));
    // The third case is about the call limit: the turn limit is longer than the call limit. The chain runs on the CPU,
    // so it ends at the CPU limit of the call (ruling 14 of g88).
    let long_turn = PoolSettings { turn_limit: Duration::from_secs(3600), ..big };
    assert_eq!(chain(long_turn.clone(), long_turn.call_limit), Err(CallError::Timeout(TimeoutOf::Cpu)));
}

/// Probe of the review: an endless promise chain in a `before` hook ends at the record limit. The hook marks its start
/// through a gate; the test moves the held timer past the record limit (100 ms), which is shorter than the other hook
/// limits, and opens the gate.
#[test]
fn an_endless_promise_chain_in_a_hook_ends_at_the_record_limit() {
    let server = server(
        "hooks.before('notes/notes', 'create', async () => { await __test.wait('w'); const again = () => Promise.resolve().then(again); again() })\n",
    );
    server.pool.gate_hooks_for_tests("w");
    let write = server.write_on_thread(&alice(), vec![insert(note("n1", "alice", false, "x"))]);
    seen(&server.pool, "wait:w");
    server.advance(HookLimits::default().record);
    server.pool.open_for_tests("w");
    assert_eq!(
        within_guard(&write, "the end of the write").map(|written| written.seq),
        Err(WriteError::HookTimeout { limit: ferrobase_data::Limit::Record, op: ferrobase_data::OpKind::Write })
    );
}

/// Held limits: with a held timer that the test does not move, no limit comes by real time, also a limit of 1 ns: the
/// hook limits of the writer, the limits of the guards, the call limit and the turn limit of a shared call. The job
/// runs a guard and a `before` hook outside a transaction, then a `before` hook and a `beforeCommit` hook in a
/// transaction. Mutation: `TestTimer::held` gives false → the first limit on the real clock ends the job.
#[test]
fn a_held_timer_holds_each_limit_of_a_call_and_its_hooks() {
    let tiny = Duration::from_nanos(1);
    let limits = HookLimits { record: tiny, commit: tiny, transaction: tiny, db_transaction: tiny, guard: tiny, ..HookLimits::default() };
    let settings = PoolSettings { call_limit: tiny, turn_limit: tiny, guard_limits: limits, ..settings() };
    let options = Options { hook_limits: limits, ..options() };
    let server = server_with(
        "hooks.guard('notes/notes', 'create', () => {})
hooks.before('notes/notes', 'create', () => {})
hooks.beforeCommit('notes/notes', () => {})
jobs.define('j', async ({ payload }) => {
    try {
        await db.as(payload.user).create('notes/notes', { owner: payload.user.id, private: false, title: 'out' })
        await db.transaction((tx) => tx.create('notes/notes', { owner: payload.user.id, private: false, title: 'in' }))
        return 'ran'
    } catch (error) {
        return error.code + ': ' + error.message
    }
})
",
        settings,
        options,
    );
    let payload = format!("{{\"user\":{}}}", user_json(&alice()));
    assert_eq!(server.run("j", &payload), Ok("\"ran\"".to_string()));
    assert_eq!(server.db.find_records(&Authority::Full, &notes(), None, &[], None).unwrap().len(), 2);
}

/// Probe of the review: the codes and the messages of database calls that fail.
#[test]
fn the_codes_and_messages_of_failed_database_calls() {
    let server = server(
        "jobs.define('m', async () => {
    const out = []
    const t = (f) => f().then(() => 'ran', (e) => e.code + ' | ' + e.message)
    out.push(await t(() => db.sql`SELEC nonsense ${1}`))
    out.push(await t(() => db.sql`SELECT * FROM no_table`))
    out.push(await t(() => db.sql`DELETE FROM _writes`))
    out.push(await t(() => db.find('notes/notes', { where: { nofield: { _eq: 1 } } })))
    out.push(await t(() => db.create('notes/notes', { title: 'x' })))
    out.push(await t(() => db.create('notes/notes', { owner: 'o', private: false, count: 2 ** 53 + 1 })))
    const fake = {}; fake[Symbol.for('ferrobase.filter')] = () => ({ json: { owner: { _eq: { _user: 'id' } } } })
    out.push(await t(() => db.find('notes/notes', { where: fake })))
    return out
})
",
    );
    let out = json(&server.run("m", "null").unwrap());
    let codes: Vec<&str> = out.as_array().unwrap().iter().map(|line| line.as_str().unwrap().split(" | ").next().unwrap()).collect();
    assert_eq!(
        codes,
        ["storage", "storage", "forbidden_sql", "invalid_expression", "invalid_row", "invalid_row", "invalid_expression"],
        "{out}"
    );
    assert!(out[2].as_str().unwrap().contains("_writes"), "{out}");
    assert!(out[4].as_str().unwrap().contains("\"owner\""), "{out}");
    assert!(out[5].as_str().unwrap().contains("\"count\""), "{out}");
}

// ---- Plan 2, Task 2: jobs.enqueue (spec 6.8, 10.4, 11.2) ----

/// E1: an enqueue in a `before` hook is part of the write: a write that the hook then rejects leaves no job; the twin
/// without the rejection leaves one.
#[test]
fn enqueue_in_a_before_hook_is_part_of_the_write() {
    let server = server(
        "jobs.define('j', () => {})
hooks.before('notes/notes', 'create', async ({ record }) => {
    await jobs.enqueue('j', { title: record.title })
    if (record.title === 'no') throw reject('refused', 'no')
})
",
    );
    let refused = server.write(&alice(), vec![insert(note("n1", "alice", false, "no"))]);
    assert!(matches!(refused, Err(WriteError::Rejected { .. })), "{refused:?}");
    assert!(server.job_rows().is_empty());
    server.write(&alice(), vec![insert(note("n2", "alice", false, "yes"))]).unwrap();
    let rows = server.job_rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!((rows[0].1.as_str(), json(&rows[0].2)), ("j", serde_json::json!({ "title": "yes" })));
}

/// E2: an enqueue of a job outside a transaction returns the id of the row.
#[test]
fn enqueue_outside_a_transaction_returns_the_id() {
    let server = server("jobs.define('j', () => {})\njobs.define('add', () => jobs.enqueue('j', { n: 1 }, { key: 'k1', delay: 1000 }))\n");
    let id = server.run("add", "null").map(|text| json(&text));
    let rows = server.job_rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(id, Ok(serde_json::json!(rows[0].0)));
    assert!(is_ulid(&rows[0].0));
    assert_eq!(rows[0].3.as_deref(), Some("k1"));
}

/// E8: a job step whose `db.transaction` callback only enqueues keeps its job (E10: an enqueue is a change).
#[test]
fn a_job_step_that_only_enqueues_in_db_transaction_keeps_its_job() {
    let server = server("jobs.define('j', () => {})\njobs.define('add', () => db.transaction(() => jobs.enqueue('j', {})))\n");
    let id = server.run("add", "null").map(|text| json(&text));
    let rows = server.job_rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(id, Ok(serde_json::json!(rows[0].0)));
}

/// E3: a name that no job has throws `unknown_job`, and adds no row; the twin with a defined name adds one.
#[test]
fn an_unknown_job_name_throws_unknown_job() {
    let server = server(
        "jobs.define('j', () => {})
jobs.define('add', async ({ payload }) => { try { await jobs.enqueue(payload.name, {}); return 'added' } catch (error) { return error.code } })
",
    );
    assert_eq!(server.run("add", "{\"name\":\"nope\"}"), Ok("\"unknown_job\"".to_string()));
    assert!(server.job_rows().is_empty());
    assert_eq!(server.run("add", "{\"name\":\"j\"}"), Ok("\"added\"".to_string()));
    assert_eq!(server.job_rows().len(), 1);
}

/// E4: `jobs.enqueue` at the load and in a guard throws `unavailable_here`; no row is added.
#[test]
fn enqueue_at_load_and_in_a_guard_throws_unavailable_here() {
    let server = server(
        "jobs.define('j', () => {})
let atLoad = 'none'
try { jobs.enqueue('j', {}) } catch (error) { atLoad = error.code }
jobs.define('load', () => atLoad)
hooks.guard('notes/notes', 'create', async () => {
    let code = 'none'
    try { await jobs.enqueue('j', {}) } catch (error) { code = error.code }
    throw reject('seen', code)
})
",
    );
    assert_eq!(server.run("load", "null"), Ok("\"unavailable_here\"".to_string()));
    match server.write(&alice(), vec![insert(note("n1", "alice", false, "x"))]) {
        Err(WriteError::Rejected { message, .. }) => assert_eq!(message, "unavailable_here"),
        other => panic!("expected the rejection of the guard, got {other:?}"),
    }
    assert!(server.job_rows().is_empty());
}

/// E5: `jobs.enqueue` works in the writer scope of a call: inside `db.transaction`, where the global `db` is refused, it
/// goes to the transaction, which commits the note and the job together.
#[test]
fn enqueue_works_in_the_writer_scope() {
    let (n1, owner) = (test_id("n1"), test_id("alice"));
    let server = server(&format!(
        "jobs.define('j', () => {{}})
jobs.define('add', () => db.transaction(async (tx) => {{
    await tx.create('notes/notes', {{ id: '{n1}', owner: '{owner}', private: false, title: 'n1' }})
    let global = 'none'
    try {{ await db.get('notes/notes', '{n1}') }} catch (error) {{ global = error.code }}
    await jobs.enqueue('j', {{}})
    return global
}}))
"
    ));
    assert_eq!(server.run("add", "null"), Ok("\"unavailable_here\"".to_string()));
    assert_eq!(server.title("n1"), Some(text("n1")));
    assert_eq!(server.job_rows().len(), 1);
}

/// E6 (Review Focus 2): a payload that is not JSON (a function, a `bigint`, a cycle, 300 KiB of text, a `Date`) throws
/// `invalid_row` before a row is written; the hook catches it, and the write goes on.
#[test]
fn a_payload_that_is_not_json_throws_before_a_row_is_written() {
    let server = server(
        "jobs.define('j', () => {})
const cyclic = {}; cyclic.self = cyclic
const bad = [() => {}, 10n, cyclic, 'x'.repeat(300 * 1024), new Date(0)]
hooks.before('notes/notes', 'create', async ({ record }) => {
    const codes = []
    for (const payload of bad) {
        try { await jobs.enqueue('j', payload); codes.push('ok') } catch (error) { codes.push(error.code ?? error.name) }
    }
    record.title = codes.join(',')
})
",
    );
    let written = server.write(&alice(), vec![insert(note("n1", "alice", false, "x"))]).unwrap();
    assert_eq!(written.records[0]["title"], text("invalid_row,invalid_row,invalid_row,invalid_row,invalid_row"));
    assert!(server.job_rows().is_empty());
}

/// G115: `jobs.enqueue` reads its payload in one pass, so a getter runs once. A cycle with two paths back to itself is
/// refused at once, with the code and the message of a payload that is not JSON.
#[test]
fn enqueue_reads_the_payload_once() {
    let server = server(
        "jobs.define('j', () => {})
jobs.define('add', async () => { let reads = 0; const payload = { get a() { reads += 1; return 1 } }; await jobs.enqueue('j', payload); return reads })
jobs.define('cycle', async () => {
    const wide = {}; wide.x = wide; wide.y = wide
    try { await jobs.enqueue('j', wide); return 'ok' } catch (error) { return `${error.code} ${error.message}` }
})
",
    );
    assert_eq!(server.run("add", "null"), Ok("1".to_string()));
    let rows = server.job_rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].2, r#"{"a":1}"#);
    assert_eq!(server.run("cycle", "null"), Ok(r#""invalid_row the payload of a job must be JSON""#.to_string()));
    assert_eq!(server.job_rows().len(), 1, "the cycle wrote no row");
}

/// G115: the cycle check of the one pass looks only at the ancestors: an object that two keys share, with no cycle,
/// still passes.
#[test]
fn enqueue_keeps_a_shared_object_with_no_cycle() {
    let server = server(
        "jobs.define('j', () => {})
jobs.define('add', async () => { const s = { n: 1 }; await jobs.enqueue('j', { a: s, b: [s, s] }); return 'ok' })
",
    );
    assert_eq!(server.run("add", "null"), Ok(r#""ok""#.to_string()));
    let rows = server.job_rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].2, r#"{"a":{"n":1},"b":[{"n":1},{"n":1}]}"#);
}

/// E7 (Review Focus 5): a `delay` that is negative, `NaN`, not finite, above 30 days or not a number is a `TypeError` that
/// names `delay`; 0 and 30 days pass. A `key` of 0 or 256 bytes is a `TypeError` that names `key`.
#[test]
fn a_delay_that_is_negative_nan_or_too_large_is_a_type_error() {
    let server = server(
        "jobs.define('j', () => {})
jobs.define('add', async () => {
    const out = []
    const day = 86_400_000
    for (const delay of [-1, NaN, Infinity, 31 * day, '5', 0, 30 * day]) {
        try { await jobs.enqueue('j', {}, { delay }); out.push('ok') } catch (error) {
            out.push(error instanceof TypeError && error.message.includes('delay') ? 'delay' : String(error))
        }
    }
    for (const key of ['', 'k'.repeat(256)]) {
        try { await jobs.enqueue('j', {}, { key }); out.push('ok') } catch (error) {
            out.push(error instanceof TypeError && error.message.includes('key') ? 'key' : String(error))
        }
    }
    return out
})
",
    );
    let out = server.run("add", "null").map(|text| json(&text));
    assert_eq!(out, Ok(serde_json::json!(["delay", "delay", "delay", "delay", "delay", "ok", "ok", "key", "key"])));
    assert_eq!(server.job_rows().len(), 2);
}

/// The bundle of E9 and E10: a client write of the title `held` holds the writer in its `before` hook (gate `w`); the
/// job `add` enqueues one job outside a transaction.
const HELD_ENQUEUE: &str =
    "hooks.before('notes/notes', 'create', async ({ record }) => { if (record.title === 'held') await __test.wait('w') })
jobs.define('j', () => {})
jobs.define('add', async () => { await jobs.enqueue('j', {}); return 'ok' })
";

/// E9: an enqueue outside a transaction has the claim of its request (spec 8.9): when its call ends before the writer
/// reaches it, it adds no row. The twin: with no end of the call, the same enqueue adds the row. Mutation: the enqueue
/// takes no claim → the row is added after the end of the call.
#[test]
fn an_enqueue_of_a_call_that_ended_before_the_writer_reached_it_adds_no_row() {
    let server = server(HELD_ENQUEUE);
    // The twin: the enqueue adds its row.
    assert_eq!(server.run("add", "null"), Ok("\"ok\"".to_string()));
    assert_eq!(server.job_rows().len(), 1);
    server.pool.gate_hooks_for_tests("w");
    let held = server.write_on_thread(&alice(), vec![insert(note("c1", "alice", false, "held"))]);
    seen(&server.pool, "wait:w");
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "add", "null");
    // The blocking task of the enqueue runs (the twin made the first one): from here, only the claim stops it.
    server.pool.wait_for_requests_for_tests("outside:enqueue", 2);
    server.pool.end_limits_for_tests();
    assert_eq!(within_guard(&job, "the end of the job"), Err(CallError::Timeout(TimeoutOf::Call)));
    server.pool.open_for_tests("w");
    within_guard(&held, "the held client write").unwrap();
    // A write after the enqueue in the writer's queue: when it is done, the enqueue was reached.
    server.seed(vec![insert(note("c2", "alice", false, "after"))]);
    assert_eq!(server.job_rows().len(), 1, "an enqueue ran after the end of its call");
}

/// E10: an enqueue outside a transaction of a call that its caller drops (the drop of `Place::run`) adds no row.
#[test]
fn an_enqueue_of_a_dropped_call_adds_no_row() {
    let server = server(HELD_ENQUEUE);
    server.pool.gate_hooks_for_tests("w");
    let held = server.write_on_thread(&alice(), vec![insert(note("c1", "alice", false, "held"))]);
    seen(&server.pool, "wait:w");
    let runtime = tokio_runtime();
    let job = abortable(&server, &runtime, "add");
    server.pool.wait_for_requests_for_tests("outside:enqueue", 1);
    job.abort();
    assert!(runtime.block_on(job).is_err_and(|error| error.is_cancelled()));
    server.pool.open_for_tests("w");
    within_guard(&held, "the held client write").unwrap();
    server.seed(vec![insert(note("c2", "alice", false, "after"))]);
    assert!(server.job_rows().is_empty(), "an enqueue of a dropped call added its row");
}

/// Final review of 3a, item 5 (spec 7.5): a write of a call that waits for a server session holds no thread of the
/// blocking pool. The runtime of the calls has one blocking thread. The test holds the one server session; three jobs
/// each wait for one to create a note (a `before` hook runs on it), and a fourth job reads, which runs on the blocking
/// pool. The read ends while the writes wait; then the session is free and the writes end. Mutation: the wait on the
/// blocking pool (the old `blocking(server_session)`) → the first write holds the one blocking thread, the other writes
/// never reach the line, and the test fails at the hang guard of `wait_for`.
#[test]
fn a_write_that_waits_for_a_server_session_holds_no_blocking_thread() {
    let owner = test_id("alice");
    let server = server(&format!(
        "hooks.before('notes/notes', 'create', () => {{}})
jobs.define('write', async () => {{ await db.create('notes/notes', {{ owner: '{owner}', private: false, title: 'w' }}) }})
jobs.define('read', async () => (await db.get('notes/notes', '{}')) === null ? 'none' : 'some')
",
        test_id("nothing")
    ));
    let held = server.pool.server_session_blocking(ferrobase_js::SessionFor::Transaction, support::far()).unwrap().expect("a session");
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).max_blocking_threads(1).enable_all().build().unwrap();
    let writes: Vec<_> = (0..3).map(|_| server.job(&runtime, "write", "null")).collect();
    wait_for(&server.pool, |counts| counts.waiting_server_sessions == 3);
    assert_eq!(within_guard(&server.job(&runtime, "read", "null"), "the read"), Ok("\"none\"".to_string()));
    drop(held);
    for write in &writes {
        assert_eq!(within_guard(write, "a write"), Ok("null".to_string()));
    }
    assert_eq!(server.pool.counts().waiting_server_sessions, 0);
}

/// Fix L, Task 1: the `beforeCommit` example of the README ("The exports of `ferrobase:server`"), with the `eq` of the
/// PRELUDE in place of `@ferrobase/client/filter`. Its `db` comes from the context: it reads with full authority, so it
/// counts the private notes of alice when bob writes. The twin: a note of bob passes.
#[test]
fn db_table_readme_before_commit_example_counts_with_full_authority() {
    let server = server(
        "hooks.beforeCommit('notes/notes', async ({ changes, db }) => {
    for (const change of changes) {
        const owner = (change.record ?? change.old)?.owner
        if (owner === undefined) continue
        const mine = await db.find('notes/notes', { where: eq('notes/notes', 'owner', owner), limit: 101 })
        if (mine.length > 100) throw reject('too_many_notes', 'A user can keep 100 notes', { field: 'owner' })
    }
})
",
    );
    server.seed((0..100).map(|n| insert(note(&format!("p{n}"), "alice", true, "private"))).collect());
    match server.write(&bob(), vec![insert(note("b1", "alice", false, "x"))]) {
        Err(WriteError::Rejected { reason, field, .. }) => {
            assert_eq!((reason.as_str(), field.as_deref()), ("too_many_notes", Some("owner")));
        }
        other => panic!("expected too_many_notes, got {other:?}"),
    }
    assert!(server.get(&notes(), "b1").is_none());
    server.write(&bob(), vec![insert(note("b2", "bob", false, "x"))]).unwrap();
    assert_eq!(server.title("b2"), Some(text("x")));
}

/// Fix L, the table of the two `db`s of the README: the imported `db` throws `unavailable_here` in a guard. The twin: a
/// job runs the same `find` with full authority (the private note of bob too).
#[test]
fn db_table_imported_db_throws_in_a_guard() {
    let server = server(
        "const count = async () => String((await db.find('notes/notes')).length)
hooks.guard('notes/notes', 'create', async () => {
    let seen
    try { seen = 'ran ' + (await count()) } catch (error) { seen = error.code }
    throw reject('seen', seen)
})
jobs.define('count', count)
",
    );
    server.seed(vec![insert(note("n1", "alice", false, "public")), insert(note("n2", "bob", true, "private"))]);
    match server.write(&alice(), vec![insert(note("a1", "alice", false, "x"))]) {
        Err(WriteError::Rejected { reason, message, .. }) => assert_eq!((reason.as_str(), message.as_str()), ("seen", "unavailable_here")),
        other => panic!("expected the rejection of the guard, got {other:?}"),
    }
    assert_eq!(server.run("count", "null"), Ok("\"2\"".to_string()));
}

/// Fix L, the table: `ctx.db` of a `before` hook has full authority. Alice writes; her rules see no note, and the hook
/// counts the private note of bob. The view has no `transaction`.
#[test]
fn db_table_ctx_db_of_a_before_hook_has_full_authority() {
    let server = server(
        "hooks.before('notes/notes', 'create', async ({ record, db }) => {
    record.title = `${(await db.find('notes/notes')).length}:${typeof db.transaction}`
})
",
    );
    server.seed(vec![insert(note("n2", "bob", true, "private"))]);
    server.write(&alice(), vec![insert(note("a1", "alice", false, "x"))]).unwrap();
    assert_eq!(server.title("a1"), Some(text("1:undefined")), "full authority, and no transaction");
}

/// Fix L, the table: `ctx.db` of a job and of an `after` hook is the imported `db`, with full authority (the after hook
/// of the write of alice counts her note and the private note of bob).
#[test]
fn db_table_ctx_db_of_a_job_and_an_after_hook_is_the_imported_db() {
    let au = test_id("au");
    let server = server(&format!(
        "hooks.after('notes/notes', 'create', async (ctx) => {{
    if (ctx.record.title !== 'x') return
    await db.create('notes/authors', {{ id: '{au}', name: `${{ctx.db === db}}:${{(await db.find('notes/notes')).length}}` }})
}})
jobs.define('same', (ctx) => ctx.db === db)
"
    ));
    assert_eq!(server.run("same", "null"), Ok("true".to_string()));
    server.seed(vec![insert(note("n2", "bob", true, "private"))]);
    server.write(&alice(), vec![insert(note("a1", "alice", false, "x"))]).unwrap();
    settle(&server);
    assert_eq!(server.get(&authors(), "au").and_then(|row| row.get("name").cloned()), Some(text("true:2")));
}

/// g123: `fields` works on each surface: db, tx, db.as(user), ctx.db of a before hook, ctx.db of a guard (on the
/// guard's reader and on the lease of a transaction), ctx.admin.db of a route. Each answer has only id, _version and
/// title (the hook's list is empty: id and _version).
#[test]
fn fields_works_on_every_surface_of_db() {
    let n1 = test_id("n1");
    let server = server(&format!(
        "import {{ routes }} from 'ferrobase:server'
const keys = (row) => Object.keys(row).sort().join(',')
jobs.define('global', async () => keys(await db.get('notes/notes', '{n1}', {{ fields: ['title'] }})))
jobs.define('tx', async () => keys((await db.transaction((tx) => tx.find('notes/notes', {{ fields: ['title'] }})))[0]))
jobs.define('as', async ({{ payload }}) => keys((await db.as(payload.user).find('notes/notes', {{ fields: ['title'] }}))[0]))
hooks.before('notes/notes', 'create', async ({{ record, db }}) => {{
    record.title = keys((await db.find('notes/authors', {{ fields: [] }}))[0])
}})
hooks.guard('notes/notes', 'update', async ({{ db }}) => {{
    throw reject('seen', keys(await db.get('notes/notes', '{n1}', {{ fields: ['title'] }})))
}})
jobs.define('guard', async ({{ payload }}) => {{
    try {{
        await db.transaction((tx) => tx.as(payload.user).update('notes/notes', '{n1}', {{ title: 'y' }}))
        return 'ran'
    }} catch (e) {{
        return e.reason + ' ' + e.message
    }}
}})
routes.get('/admin-fields', async (request, ctx) => new Response(keys((await ctx.admin.db.find('notes/notes', {{ fields: ['title'] }}))[0])), {{ public: true }})
"
    ));
    server.seed(vec![author("a1", "ann"), insert(note("n1", "alice", false, "n1"))]);
    let payload = format!("{{\"user\":{}}}", user_json(&alice()));
    let fields = "_version,id,title";
    assert_eq!(server.run("global", "null").map(|text| json(&text)), Ok(serde_json::json!(fields)), "db.get");
    assert_eq!(server.run("tx", "null").map(|text| json(&text)), Ok(serde_json::json!(fields)), "tx.find");
    assert_eq!(server.run("as", &payload).map(|text| json(&text)), Ok(serde_json::json!(fields)), "db.as(user).find");
    assert_eq!(route_body(&server, "/admin-fields"), fields, "ctx.admin.db.find");
    server.write(&alice(), vec![insert(note("n2", "alice", false, "x"))]).unwrap();
    assert_eq!(server.title("n2"), Some(text("_version,id")), "ctx.db.find of a before hook");
    let update = Op::Update { collection: notes(), id: n1.clone().into(), set: [("title".to_string(), text("y"))].into() };
    match server.write(&alice(), vec![update]) {
        Err(WriteError::Rejected { message, .. }) => assert_eq!(message, fields, "ctx.db.get of a guard of a client write"),
        other => panic!("expected the rejection of the guard, got {other:?}"),
    }
    assert_eq!(
        server.run("guard", &payload).map(|text| json(&text)),
        Ok(serde_json::json!(format!("seen {fields}"))),
        "ctx.db.get of a guard in a transaction"
    );
}

/// g123: a bad `fields`, `expand` item or `maxBytes` throws: a wrong type is a `TypeError` of the JS half; a name that
/// the schema does not have, a name given twice and a `maxBytes` that is not an integer from 1 to 2^53 - 1 are
/// `invalid_request` of the data core.
#[test]
fn bad_fields_options_throw() {
    let n1 = test_id("n1");
    let server = server(&format!(
        "jobs.define('bad', async () => {{
    const tries = [
        () => db.find('notes/notes', {{ fields: 'title' }}),
        () => db.find('notes/notes', {{ fields: [1] }}),
        () => db.find('notes/notes', {{ fields: ['nope'] }}),
        () => db.find('notes/notes', {{ fields: ['title', 'title'] }}),
        () => db.find('notes/notes', {{ expand: [{{ path: 'x', fields: ['a'], extra: 1 }}] }}),
        () => db.find('notes/notes', {{ expand: [{{ path: 'x' }}] }}),
        () => db.find('notes/notes', {{ expand: [{{ path: 1, fields: [] }}] }}),
        () => db.find('notes/notes', {{ expand: [{{ path: 'x', fields: [1] }}] }}),
        () => db.find('notes/notes', {{ expand: [3] }}),
        () => db.find('notes/notes', {{ maxBytes: '1' }}),
        () => db.find('notes/notes', {{ maxBytes: Infinity }}),
        () => db.find('notes/notes', {{ maxBytes: 10, expand: ['x'] }}),
        () => db.find('notes/notes', {{ maxBytes: 1.5 }}),
        () => db.find('notes/notes', {{ maxBytes: -1 }}),
        () => db.find('notes/notes', {{ maxBytes: 0 }}),
        () => db.find('notes/notes', {{ maxBytes: 2 ** 53 }}),
        () => db.get('notes/notes', '{n1}', {{ fields: 'title' }}),
        () => db.get('notes/notes', '{n1}', {{ fields: [1] }}),
        () => db.get('notes/notes', '{n1}', {{ fields: ['nope'] }}),
        () => db.get('notes/notes', '{n1}', 'title'),
        // An absent maxBytes (undefined, null) with expand is no TypeError: the request reaches Rust, which refuses the
        // unknown path `x`.
        () => db.find('notes/notes', {{ maxBytes: undefined, expand: ['x'] }}),
        () => db.find('notes/notes', {{ maxBytes: null, expand: ['x'] }}),
    ]
    const out = []
    for (const run of tries) {{
        try {{ await run(); out.push('ran') }} catch (e) {{ out.push(e instanceof TypeError ? 'TypeError' : e.code) }}
    }}
    return out
}})
"
    ));
    server.seed(vec![insert(note("n1", "alice", false, "n1"))]);
    let got = server.run("bad", "null").map(|text| json(&text));
    let (t, i, x) = ("TypeError", "invalid_request", "invalid_expand");
    assert_eq!(got, Ok(serde_json::json!([t, t, i, i, t, t, t, t, t, t, t, t, i, i, i, i, t, t, i, t, x, x])));
}

/// g123 guard: a `fields` property that app code put on `Object.prototype` is not an option of `db.find` or `db.get`:
/// the rows still hold every field.
#[test]
fn an_inherited_fields_option_is_not_an_option() {
    let n1 = test_id("n1");
    let server = server(&format!(
        "jobs.define('inherited', async () => {{
    Object.prototype.fields = ['title']
    Object.prototype.maxBytes = 'not a number'
    try {{
        const found = await db.find('notes/notes', {{}})
        const got = await db.get('notes/notes', '{n1}', {{}})
        return ['owner' in found[0], 'owner' in got]
    }} finally {{
        delete Object.prototype.fields
        delete Object.prototype.maxBytes
    }}
}})
jobs.define('accessor', async () => {{
    const getter = (key, value) => Object.defineProperty({{}}, key, {{ get() {{ return value }}, enumerable: true }})
    const tries = [
        () => db.find('notes/notes', getter('fields', ['title'])),
        () => db.get('notes/notes', '{n1}', getter('fields', ['title'])),
        () => db.find('notes/notes', getter('maxBytes', 10)),
    ]
    const out = []
    for (const run of tries) {{
        try {{ await run(); out.push('ran') }} catch (e) {{ out.push(e instanceof TypeError ? e.message : 'other ' + e.code) }}
    }}
    return out
}})
"
    ));
    server.seed(vec![insert(note("n1", "alice", false, "n1"))]);
    assert_eq!(server.run("inherited", "null").map(|text| json(&text)), Ok(serde_json::json!([true, true])));
    assert_eq!(
        server.run("accessor", "null").map(|text| json(&text)),
        Ok(serde_json::json!([
            "db.find: fields must be a data property",
            "db.get: fields must be a data property",
            "db.find: maxBytes must be a data property",
        ]))
    );
}

/// g123 fix round 2: the JS half reads each entry of `fields` once, and the request holds the value that it checked: a
/// Proxy whose `get` gives another value than its descriptor cannot slip a number past the check.
#[test]
fn a_proxy_cannot_give_the_request_other_fields_than_the_check_saw() {
    let n1 = test_id("n1");
    let server = server(&format!(
        "const keys = (row) => Object.keys(row).sort().join(',')
jobs.define('proxy', async () => {{
    const names = new Proxy(['title'], {{ get(target, key, receiver) {{ return key === '0' ? 1 : Reflect.get(target, key, receiver) }} }})
    const found = await db.find('notes/notes', {{ fields: names }})
    const got = await db.get('notes/notes', '{n1}', {{ fields: names }})
    return [keys(found[0]), keys(got)]
}})
"
    ));
    server.seed(vec![insert(note("n1", "alice", false, "n1"))]);
    assert_eq!(server.run("proxy", "null").map(|text| json(&text)), Ok(serde_json::json!(["_version,id,title", "_version,id,title"])));
}

/// g123 fix round 2, the second layer: a request that skips the JS checks (`__test.request`) with a bad entry of
/// `fields` or a bad expand item is `invalid_request` of Rust, never `server_error` and never ignored.
#[test]
fn rust_refuses_a_bad_field_list_that_skips_the_js_checks() {
    let n1 = test_id("n1");
    let server = server(&format!(
        "jobs.define('raw', async () => {{
    const ask = async (request) => JSON.parse(await __test.request(JSON.stringify({{ name: 'db.x', view: 'global', as: null, collection: 'notes/notes', ...request }})))
    const requests = [
        {{ op: 'find', fields: ['title', 1] }},
        {{ op: 'find', fields: 'title' }},
        {{ op: 'get', id: '{n1}', fields: [null] }},
        {{ op: 'find', expand: [{{ path: 'x', fields: ['a'], extra: 1 }}] }},
        {{ op: 'find', expand: [{{ path: 1, fields: [] }}] }},
        {{ op: 'find', expand: [{{ path: 'x' }}] }},
        {{ op: 'find', expand: [{{ path: 'x', fields: [2] }}] }},
        {{ op: 'find', expand: [3] }},
    ]
    const out = []
    for (const request of requests) {{
        const answer = await ask(request)
        out.push(answer.error === undefined ? 'ran' : answer.error.code)
    }}
    return out
}})
"
    ));
    server.seed(vec![insert(note("n1", "alice", false, "n1"))]);
    let i = "invalid_request";
    assert_eq!(server.run("raw", "null").map(|text| json(&text)), Ok(serde_json::json!([i, i, i, i, i, i, i, i])));
}

/// g123 fix round 1: an entry of `fields` (also of the `fields` of an expand item) that is not a string is a `TypeError`
/// that names the entry by its index and its kind; an expand item with a symbol key or an accessor is a `TypeError`.
#[test]
fn a_bad_entry_of_fields_is_a_type_error_that_names_it() {
    let n1 = test_id("n1");
    let server = server(&format!(
        "jobs.define('entries', async () => {{
    const tries = [
        () => db.find('notes/notes', {{ fields: [undefined] }}),
        () => db.find('notes/notes', {{ fields: [null] }}),
        () => db.find('notes/notes', {{ fields: ['title', 1] }}),
        () => db.find('notes/notes', {{ fields: [() => 1] }}),
        () => db.find('notes/notes', {{ fields: [Symbol('s')] }}),
        () => db.find('notes/notes', {{ fields: [1n] }}),
        () => db.get('notes/notes', '{n1}', {{ fields: [undefined] }}),
        () => db.get('notes/notes', '{n1}', {{ fields: ['title', null] }}),
        () => db.find('notes/notes', {{ expand: [{{ path: 'x', fields: ['a', undefined] }}] }}),
        () => db.find('notes/notes', {{ expand: ['y', {{ path: 'x', fields: [null] }}] }}),
        () => db.find('notes/notes', {{ expand: [{{ path: 'x', fields: [], [Symbol('s')]: 1 }}] }}),
        () => db.find('notes/notes', {{ expand: [{{ get path() {{ return 'x' }}, fields: [] }}] }}),
        () => db.find('notes/notes', {{ expand: [{{ path: 'x', get fields() {{ return [] }} }}] }}),
    ]
    const out = []
    for (const run of tries) {{
        try {{ await run(); out.push('ran') }} catch (e) {{ out.push(e instanceof TypeError ? e.message : 'other ' + e.code) }}
    }}
    return out
}})
"
    ));
    server.seed(vec![insert(note("n1", "alice", false, "n1"))]);
    assert_eq!(
        server.run("entries", "null").map(|text| json(&text)),
        Ok(serde_json::json!([
            "db.find: fields[0] is undefined, not a field name",
            "db.find: fields[0] is null, not a field name",
            "db.find: fields[1] is a number, not a field name",
            "db.find: fields[0] is a function, not a field name",
            "db.find: fields[0] is a symbol, not a field name",
            "db.find: fields[0] is a bigint, not a field name",
            "db.get: fields[0] is undefined, not a field name",
            "db.get: fields[1] is null, not a field name",
            "db.find: expand[0].fields[1] is undefined, not a field name",
            "db.find: expand[1].fields[0] is null, not a field name",
            "db.find: expand[0] has a symbol key: an expand item is a path or an object { path, fields }",
            "db.find: expand[0].path must be a data property",
            "db.find: expand[0].fields must be a data property",
        ]))
    );
}
