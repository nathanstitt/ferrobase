//! More than one request in flight on a call, and the bytes of a request (plan 3b, Task 2; rulings 11, 17, 34 and 38).
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. A test waits on a
//! result, on a gate, on a request that the pool's test server recorded, or on `Pool::wait_for_counts`. The pools run on
//! a held timer. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::events;
use crate::support;

use std::sync::Arc;
use std::sync::mpsc::Receiver;

use ferrobase_data::{Authority, Database, Durability, Op, Options, Origin, PackageName, Schema, ServerCode, Value, test_id};
use ferrobase_js::{CallEnd, CallError, Pool, PoolSettings, RuntimeKind};
use support::{
    CALL_MEMORY, Driver, TestTimer, bundle, collect_events, done, job, pool_with, seen, shared, shared_settings, spawn_job, start,
    tokio_runtime, tokio_runtime_with, within_guard,
};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "authors": {
            "fields": { "name": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const PRELUDE: &str = "import { hooks, jobs, db } from 'ferrobase:server'\n";

const HOUR: std::time::Duration = std::time::Duration::from_secs(3600);

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

/// The server of a test: a database in a temporary directory, and a pool of its bundle attached to it, on a held timer.
struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
}

fn server(body: &str) -> Server {
    events::start();
    let timer = TestTimer::held();
    let settings = PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: CALL_MEMORY,
        shared_thread_memory_bytes: 4 * CALL_MEMORY,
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
    /// Runs the job `name` on `runtime`; the receiver gets its result.
    fn job(&self, runtime: &tokio::runtime::Runtime, name: &str) -> Receiver<Result<String, CallError>> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let (pool, name) = (self.pool.clone(), name.to_string());
        ferrobase_log::spawn_on(runtime.handle(), async move {
            let _ = sender.send(pool.run_for_tests(&name, "null").await);
        });
        receiver
    }

    /// Runs the job `name` and gives its result.
    fn run(&self, name: &str) -> Result<String, CallError> {
        let runtime = tokio_runtime();
        within_guard(&self.job(&runtime, name), &format!("the end of the job {name}"))
    }

    /// A write of one note by `owner`, as a client makes it, through the guards and the hooks.
    fn write_note(&self, id: &str) -> Result<ferrobase_data::Written, ferrobase_data::WriteError> {
        let user = ferrobase_data::test_user(test_id("alice"), "member");
        let row = [
            ("id".to_string(), Value::Text(test_id(id))),
            ("owner".to_string(), Value::Text(test_id("alice"))),
            ("private".to_string(), Value::Bool(false)),
        ]
        .into();
        let ops = vec![Op::Insert { collection: ferrobase_data::CollectionName::parse("notes/notes").unwrap(), row }];
        let mut session = self.pool.session(&ops).map_err(|_| ferrobase_data::WriteError::Busy)?;
        let origin = Origin::client("side-test".to_string(), user.clone());
        if let Some(session) = session.as_mut() {
            let old = vec![None];
            self.pool.guard(session.as_mut(), &user, &origin, &ops, &old)?;
        }
        self.db.write_keyed_with(&Authority::User(user), origin, None, ops, session)
    }
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|error| panic!("the result {text} is not JSON: {error}"))
}

/// S1: a side request is answered while a request of the database primitive of the same call waits. The first write
/// waits in its `before` hook at a gate; the side `cancel` of the same call is answered, and its mark is seen, before
/// the gate opens.
#[test]
fn a_side_request_is_answered_while_a_database_request_waits() {
    let a1 = test_id("a1");
    let server = server(&format!(
        "hooks.before('notes/authors', 'create', async () => {{ await __test.wait('hold') }})
jobs.define('s1', async () => {{
    const write = db.create('notes/authors', {{ id: '{a1}', name: 'x' }})
    let cancel
    try {{ cancel = JSON.parse(await __test.side('cancel')) }} catch (error) {{ cancel = {{ error: error.code }} }}
    __test.mark('cancel-answered')
    await write
    __test.mark('write-answered')
    return cancel
}})
"
    ));
    server.pool.gate_hooks_for_tests("hold");
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "s1");
    server.pool.wait_for_request_for_tests("mark:cancel-answered");
    // The gate is still closed: the write has not been answered.
    assert!(!server.pool.requests_for_tests().contains(&"mark:write-answered".to_string()));
    server.pool.open_for_tests("hold");
    assert_eq!(json(&within_guard(&job, "the result of s1").unwrap()), serde_json::json!({ "done": true }));
    let requests = server.pool.requests_for_tests();
    let place = |mark: &str| requests.iter().position(|text| text == mark).unwrap_or_else(|| panic!("no {mark} in {requests:?}"));
    assert!(place("mark:cancel-answered") < place("mark:write-answered"), "{requests:?}");
}

/// S2: bytes go out with a request and come back with an answer, as an `ArrayBuffer`.
#[test]
fn bytes_go_out_with_a_request_and_come_back_with_an_answer() {
    let pool = pool_with(
        "jobs.define('echo', async () => {
    const out = new Uint8Array(100000)
    for (let i = 0; i < out.length; i++) out[i] = (i * 7) % 251
    const [text, buffer] = await __test.echoBytes(out)
    const back = new Uint8Array(buffer)
    let same = back.length === out.length
    for (let i = 0; same && i < out.length; i++) if (back[i] !== out[i]) same = false
    return { same, isBuffer: buffer instanceof ArrayBuffer, text }
})
jobs.define('window', async () => {
    const whole = new Uint8Array([0, 1, 2, 3, 4, 5, 6, 7])
    const [, a] = await __test.echoBytes(new Uint8Array(whole.buffer, 2, 3))
    const [, b] = await __test.echoBytes(new DataView(whole.buffer, 5, 2))
    const [, c] = await __test.echoBytes(whole.buffer)
    const [, d] = await __test.echoBytes(undefined)
    return [Array.from(new Uint8Array(a)), Array.from(new Uint8Array(b)), Array.from(new Uint8Array(c)), d === null]
})
jobs.define('replaced', async () => {
    const whole = new Uint8Array([0, 1, 2, 3, 4, 5, 6, 7])
    const view = new DataView(whole.buffer, 5, 2)
    Object.defineProperty(DataView.prototype, 'byteOffset', { get() { return 0 } })
    Reflect.get = () => whole.buffer
    const [, a] = await __test.echoBytes(view)
    let plain
    try { await __test.echoBytes({}); plain = 'sent' } catch (error) { plain = 'refused' }
    return [Array.from(new Uint8Array(a)), plain]
})
",
        shared_settings(1, 4),
    );
    let runtime = tokio_runtime();
    let echoed = spawn_job_result(&runtime, &pool, "echo");
    assert_eq!(json(&echoed.unwrap()), serde_json::json!({ "same": true, "isBuffer": true, "text": "{\"echo\":true}" }));
    let window = spawn_job_result(&runtime, &pool, "window");
    assert_eq!(json(&window.unwrap()), serde_json::json!([[2, 3, 4], [5, 6], [0, 1, 2, 3, 4, 5, 6, 7], true]));
    // A script that replaces the getters or `Reflect.get` changes no window, and a plain object is no body.
    let replaced = spawn_job_result(&runtime, &pool, "replaced");
    assert_eq!(json(&replaced.unwrap()), serde_json::json!([[5, 6], "refused"]));
}

/// G14 (ruling C9): `requestBytes` with an array of views copies them, in order, into one buffer. A part that is not a
/// view, a hole, a getter, a `Proxy` and more than 64 parts are refused with no code of the app run; parts that do not
/// fit the free bytes of the call (views of one buffer can add up far past the JS heap) are refused before the copy, and
/// the call goes on.
#[test]
fn a_request_carries_the_parts_of_an_array_as_one_buffer() {
    let pool = pool_with(
        "jobs.define('parts', async () => {
    const [, joined] = await __test.echoBytes([new Uint8Array([1, 2]), new DataView(new Uint8Array([0, 3, 4]).buffer, 1, 2), new ArrayBuffer(1)])
    const [, empty] = await __test.echoBytes([])
    return [Array.from(new Uint8Array(joined)), empty instanceof ArrayBuffer ? empty.byteLength : String(empty)]
})
jobs.define('refused', async () => {
    let ran = false
    const attempt = async (parts) => { try { await __test.echoBytes(parts, { answerBytes: 0 }); return 'sent' } catch (error) { return error.message } }
    const hole = [new Uint8Array(1), , new Uint8Array(1)]
    const getter = [new Uint8Array(1)]
    Object.defineProperty(getter, 1, { get() { ran = true; return new Uint8Array(1) }, enumerable: true })
    const traps = {}
    for (const trap of ['get', 'getOwnPropertyDescriptor', 'has', 'ownKeys', 'getPrototypeOf']) {
        traps[trap] = (...args) => { ran = true; return Reflect[trap](...args) }
    }
    const proxy = new Proxy([new Uint8Array(1)], traps)
    const shared = new Uint8Array(1024 * 1024)
    return [
        await attempt([{}]),
        await attempt(hole),
        await attempt(getter),
        await attempt(proxy),
        await attempt(Array.from({ length: 65 }, () => new Uint8Array(1))),
        await attempt(Array.from({ length: 17 }, () => shared)),
        ran,
    ]
})
jobs.define('twin', async () => {
    const shared = new Uint8Array(1024 * 1024)
    const attempt = async (parts) => { try { await __test.echoBytes(parts, { answerBytes: 0 }); return 'sent' } catch (error) { return error.message } }
    return [await attempt(Array.from({ length: 64 }, () => new Uint8Array(1))), await attempt(Array.from({ length: 15 }, () => shared))]
})
",
        shared_settings(1, 4),
    );
    let runtime = tokio_runtime();
    assert_eq!(json(&spawn_job_result(&runtime, &pool, "parts").unwrap()), serde_json::json!([[1, 2, 3, 4, 0], 0]));
    let refused = json(&spawn_job_result(&runtime, &pool, "refused").unwrap());
    let messages = refused.as_array().unwrap();
    assert_eq!(messages.len(), 7, "{refused}");
    for message in &messages[..6] {
        assert!(message.as_str().is_some_and(|text| text.contains("requestBytes")), "each part list is refused: {refused}");
    }
    assert!(messages[0].as_str().unwrap().contains("is not an ArrayBuffer, a typed array or a DataView"), "{refused}");
    assert_eq!(messages[6], false, "no getter or trap ran: {refused}");
    assert_eq!(json(&spawn_job_result(&runtime, &pool, "twin").unwrap()), serde_json::json!(["sent", "sent"]));
}

fn spawn_job_result(runtime: &tokio::runtime::Runtime, pool: &Arc<Pool>, name: &str) -> Result<String, CallError> {
    support::job_result(&spawn_job(runtime, pool, name, HOUR), name)
}

/// S3: an answer whose bytes pass the memory limit of the call ends it `OutOfMemory`; the next call on the thread works.
#[test]
fn answer_bytes_over_the_memory_limit_end_the_call_out_of_memory() {
    let pool = pool_with(
        "jobs.define('big', async () => { await __test.echoBytes(new Uint8Array(1), { answerBytes: 17 * 1024 * 1024 }); return 'alive' })
jobs.define('ok', () => 'ok')
",
        shared_settings(1, 4),
    );
    let runtime = tokio_runtime();
    assert_eq!(spawn_job_result(&runtime, &pool, "big"), Err(CallError::OutOfMemory));
    assert_eq!(spawn_job_result(&runtime, &pool, "ok"), Ok("\"ok\"".to_string()));
}

/// The bytes of a request count against the memory of the call where the engine copies them out of JS: two requests of
/// 3 MiB that nobody answers pass a limit of 4 MiB.
#[test]
fn request_bytes_count_against_the_memory_limit_of_the_call() {
    let settings =
        PoolSettings { shared_call_memory_bytes: 4 * 1024 * 1024, shared_thread_memory_bytes: 16 * 1024 * 1024, ..shared_settings(1, 4) };
    let pool = pool_with(
        "jobs.define('held', async () => {
    const view = new Uint8Array(3 * 1024 * 1024)
    __test.echoBytes(view, { hold: 'h' })
    __test.echoBytes(view, { hold: 'h' })
    await __test.wait('never')
})
jobs.define('ok', () => 'ok')
",
        settings,
    );
    let runtime = tokio_runtime();
    assert_eq!(spawn_job_result(&runtime, &pool, "held"), Err(CallError::OutOfMemory));
    assert_eq!(spawn_job_result(&runtime, &pool, "ok"), Ok("\"ok\"".to_string()));
}

/// S4: a side request in a hook is refused: the hook holds a write runtime.
#[test]
fn a_side_request_in_a_hook_is_unavailable_here() {
    // The log event holds the message of an uncaught error, not its code: the hook puts the code in the message.
    let server = server(
        "hooks.before('notes/notes', 'create', async () => {
    try { await __test.side('cancel') } catch (error) { throw new Error(error.code + ': ' + error.message) }
})
",
    );
    let error = server.write_note("n1").unwrap_err();
    assert_eq!(error.code(), "server_error");
    let failed: Vec<_> = events::with_field("event", "hook_failed")
        .into_iter()
        .filter(|event| event.fields.get("request_id").is_some_and(|id| id == "side-test"))
        .filter(|event| event.fields.values().any(|value| value.contains("unavailable_here") && value.contains("a guard or a hook")))
        .collect();
    assert_eq!(failed.len(), 1, "{:?}", events::with_field("event", "hook_failed"));
}

/// S5: in `db.transaction`, each side request that waits on a peer is refused with the message of spec 8.6; `cancel` is
/// answered. Outside the transaction the same `timer` request is not refused with that message.
#[test]
fn each_side_request_but_cancel_in_db_transaction_is_unavailable_here() {
    let server = server(
        "hooks.before('notes/notes', 'create', async () => {})
const refusals = async () => {
    const seen = []
    for (const op of ['timer', 'fetch', 'body.read', 'body.write', 'respond']) {
        try { await __test.side(op, { at: 0 }); seen.push([op, 'answered']) } catch (error) { seen.push([op, error.code, error.message]) }
    }
    return seen
}
jobs.define('inside', () => db.transaction(async () => {
    const refused = await refusals()
    return { refused, cancel: JSON.parse(await __test.side('cancel')) }
}))
jobs.define('outside', async () => (await refusals())[0])
",
    );
    let inside = json(&server.run("inside").unwrap());
    let refused = inside["refused"].as_array().unwrap();
    assert_eq!(refused.len(), 5);
    for (entry, op) in refused.iter().zip(["timer", "fetch", "body.read", "body.write", "respond"]) {
        assert_eq!(entry[0], op);
        assert_eq!(entry[1], "unavailable_here", "{entry}");
        let message = entry[2].as_str().unwrap();
        assert!(message.contains("the single writer") && message.contains(op), "{message}");
    }
    assert_eq!(inside["cancel"], serde_json::json!({ "done": true }));
    // The twin: outside the transaction the timer works (the clock of the database is at the real time, so `at: 0` is due).
    let outside = json(&server.run("outside").unwrap());
    assert_eq!(outside, serde_json::json!(["timer", "answered"]));
}

/// S6: no side answer reaches a call after its end. A request that the test server holds is answered after its call
/// ended `Floating`: the thread takes the answer and no JS runs. Its twin, with the call still waiting, sees the mark.
#[test]
fn no_side_answer_reaches_a_call_after_its_end() {
    let events = collect_events();
    let pool = pool_with(
        "jobs.define('floater', async () => {
    __test.echoBytes(new Uint8Array(4), { hold: 'e' }).then(() => __test.mark('echo-answered'))
    await __test.wait('go')
    return 'left'
})
jobs.define('waiter', async () => {
    await __test.echoBytes(new Uint8Array(4), { hold: 'w' })
    __test.mark('waiter-answered')
    return 'ok'
})
jobs.define('barrier', () => 'barrier')
",
        shared_settings(1, 4),
    );
    let runtime = tokio_runtime_with(&events);
    let floater = spawn_job(&runtime, &pool, "floater", HOUR);
    seen(&pool, "{\"op\":\"test.echo\",\"h\":1,\"hold\":\"e\"}");
    pool.open_for_tests("go");
    assert_eq!(support::job_result(&floater, "the floater"), Ok("\"left\"".to_string()));
    assert_eq!(events.named("floating_promise").len(), 1, "{:?}", events.all());
    pool.open_for_tests("e");
    // The answer went to the thread before this call began: the thread served it first, and it had no call to run in.
    assert_eq!(spawn_job_result(&runtime, &pool, "barrier"), Ok("\"barrier\"".to_string()));
    assert!(!pool.requests_for_tests().contains(&"mark:echo-answered".to_string()), "{:?}", pool.requests_for_tests());
    // The twin: the same answer, with the call still waiting, runs its JS.
    let waiter = spawn_job(&runtime, &pool, "waiter", HOUR);
    seen(&pool, "{\"op\":\"test.echo\",\"h\":1,\"hold\":\"w\"}");
    pool.open_for_tests("w");
    assert_eq!(support::job_result(&waiter, "the waiter"), Ok("\"ok\"".to_string()));
    assert!(pool.requests_for_tests().contains(&"mark:waiter-answered".to_string()));
}

/// S6, at the thread: an answer with bytes to a call that ended gives no error, and the thread serves the next call.
#[test]
fn an_answer_with_bytes_after_the_end_of_its_call_gives_no_error() {
    let timer = TestTimer::new();
    let thread = start(
        "import { jobs } from 'ferrobase:server'
jobs.define('left', async () => {
    __test.echoBytes(new Uint8Array(4)).then(() => __test.mark('late'))
    await __test.wait('go')
    return 'left'
})
jobs.define('after', () => 'after')
",
        shared(),
        timer.clone(),
    );
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(0));
    driver.started(1);
    let (echo, text) = driver.request(1);
    assert!(text.starts_with("{\"op\":\"test.echo\""), "{text}");
    let (wait, _) = driver.request(1);
    assert_eq!(thread.answer(1, wait, "null".to_string()), Ok(()));
    assert_eq!(driver.ended(1), CallEnd::Floating(Box::new(done("\"left\""))));
    assert_eq!(thread.answer_bytes(1, echo, "{}".to_string(), Some(bytes::Bytes::from_static(b"late"))), Ok(()));
    driver.begin(&thread, 2, job(1));
    assert_eq!(driver.run(2), done("\"after\""));
    driver.gone(1);
}

/// Ruling 17: a timer in flight is no work in flight at the end of its call; a `fetch` is.
#[test]
fn a_timer_in_flight_is_no_floating_work_but_a_fetch_is() {
    let events = collect_events();
    let timer = TestTimer::new();
    let thread = start(
        "import { jobs } from 'ferrobase:server'
jobs.define('timer', () => { __test.side('timer'); return 'x' })
jobs.define('fetch', () => { __test.side('fetch'); return 'x' })
",
        RuntimeKind::Shared { calls: 8, call_memory_bytes: 16 * 1024 * 1024, turn_limit: HOUR, idle_runtimes: 0 },
        timer.clone(),
    );
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(0));
    assert_eq!(driver.run(1), done("\"x\""));
    assert_eq!(events.named("floating_promise").len(), 0, "{:?}", events.all());
    driver.begin(&thread, 2, job(1));
    assert_eq!(driver.run(2), CallEnd::Floating(Box::new(done("\"x\""))));
    assert_eq!(events.named("floating_promise").len(), 1, "{:?}", events.all());
}

/// A call that awaits only a side request is not `NeverEnds`: it waits for the answer.
#[test]
fn a_call_that_awaits_only_a_side_request_is_not_never_ends() {
    let timer = TestTimer::new();
    let thread = start(
        "import { jobs } from 'ferrobase:server'
jobs.define('timer', async () => { await __test.side('timer'); return 'x' })
",
        shared(),
        timer.clone(),
    );
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(0));
    driver.started(1);
    let (request, text) = driver.request(1);
    assert!(text.starts_with("{\"op\":\"timer\""), "{text}");
    assert_eq!(thread.answer(1, request, "{}".to_string()), Ok(()));
    assert_eq!(driver.ended(1), done("\"x\""));
}
