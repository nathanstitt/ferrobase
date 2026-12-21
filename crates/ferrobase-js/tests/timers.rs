//! The timers and the cancel of a side request in flight (plan 3b, Task 3; rulings 11, 17 and 34).
//!
//! Test rules: no sleep, no assertion on elapsed time. A timer runs on the clock of the database, which the test moves
//! (`TestClock`) only after it has seen the request of the timer. The waits are on a result, on a request that the
//! pool's test server recorded, or on `Pool::wait_for_counts`; `HANG_GUARD` is a failure path only.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

#[path = "../../ferrobase-data/tests/support/mod.rs"]
#[allow(dead_code, reason = "this binary uses the DDL of the support module of the data core")]
mod data_support;

#[path = "../../ferrobase-data/tests/support/events.rs"]
#[allow(dead_code, reason = "this binary uses a part of the log capture of the data core")]
mod events;

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use ferrobase_data::{Authority, Database, Durability, Op, Options, Origin, PackageName, Schema, ServerCode, TestClock, Value, test_id};
use ferrobase_js::{CallError, Pool, PoolSettings};
use support::{
    CALL_MEMORY, TestTimer, bundle, collect_events, pool_with, shared_settings, spawn_job, tokio_runtime, tokio_runtime_with, wait_for,
    within_guard,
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

const HOUR: Duration = Duration::from_secs(3600);

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

/// The server of a test: a database on a `TestClock` at 0, and a pool of its bundle attached to it, on a held timer.
struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    clock: TestClock,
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
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at(0);
    let options = Options {
        durability: Durability::Off,
        on_commit: Box::new(pool.after_listener()),
        hook_timer: timer.clone(),
        clock: Arc::new(clock.clone()),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    Server { _dir: dir, db, pool, clock }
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

    /// Moves the clock of the database by `ms` milliseconds.
    fn advance(&self, ms: u64) {
        self.clock.advance(Duration::from_millis(ms));
    }

    /// Waits until the call has made `count` timer requests in all.
    fn timers_seen(&self, count: usize) {
        self.pool.wait_for_requests_containing_for_tests("\"op\":\"timer\"", count);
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
        if let Some(session) = session.as_mut() {
            let old = vec![None];
            self.pool.guard(session.as_mut(), &user, "timers-test", &ops, &old)?;
        }
        let origin = Origin { request_id: "timers-test".to_string(), caller: Some(user.clone()), depth: 0, chain: Vec::new(), mark: None };
        self.db.write_keyed_with(&Authority::User(user), origin, None, ops, session)
    }
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|error| panic!("the result {text} is not JSON: {error}"))
}

fn result(job: &Receiver<Result<String, CallError>>, what: &str) -> serde_json::Value {
    match within_guard(job, what) {
        Ok(text) => json(&text),
        Err(error) => panic!("{what} failed: {error:?}"),
    }
}

/// M1: a timeout fires when the clock reaches it, and not before.
#[test]
fn a_timeout_fires_when_the_clock_reaches_it() {
    let server = server(
        "jobs.define('m1', async () => {
    await new Promise((resolve) => setTimeout(resolve, 1000))
    return 'done'
})
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "m1");
    server.pool.wait_for_request_for_tests(r#"{"op":"timer","h":1,"at":1000}"#);
    server.advance(999);
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    assert!(job.try_recv().is_err(), "the call ended before the clock reached the timer");
    server.advance(1);
    assert_eq!(result(&job, "m1"), serde_json::json!("done"));
}

/// M2: `clearTimeout` stops a timer: the first timer clears the second, which was due at the same time.
#[test]
fn clear_timeout_stops_a_timer() {
    let server = server(
        "jobs.define('m2', async () => {
    const fired = []
    const first = setTimeout(() => { fired.push('first'); clearTimeout(second) }, 10)
    const second = setTimeout(() => { fired.push('second') }, 10)
    await new Promise((resolve) => setTimeout(resolve, 20))
    return fired
})
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "m2");
    server.timers_seen(3);
    server.advance(20);
    assert_eq!(result(&job, "m2"), serde_json::json!(["first"]));
}

/// M3: an interval makes one timer request for each period, and `clearInterval` in its own callback ends it.
#[test]
fn an_interval_fires_each_period_until_it_is_cleared() {
    let server = server(
        "jobs.define('m3', async () => {
    let runs = 0
    await new Promise((resolve) => {
        const id = setInterval(() => {
            runs += 1
            if (runs === 3) { clearInterval(id); resolve() }
        }, 100)
    })
    return runs
})
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "m3");
    for (period, at) in [(1, 100), (2, 200), (3, 300)] {
        server.pool.wait_for_request_for_tests(&format!("{{\"op\":\"timer\",\"h\":{period},\"at\":{at}}}"));
        server.advance(100);
    }
    assert_eq!(result(&job, "m3"), serde_json::json!(3));
}

/// M3, the end: a cleared interval makes no timer request after the clear.
#[test]
fn a_cleared_interval_makes_no_more_requests() {
    let server = server(
        "jobs.define('m3b', async () => {
    let runs = 0
    const id = setInterval(() => { runs += 1 }, 100)
    await new Promise((resolve) => setTimeout(resolve, 150))
    clearInterval(id)
    await new Promise((resolve) => setTimeout(resolve, 1000))
    return runs
})
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "m3b");
    // The interval (h 1) and the wait (h 2) are in flight.
    server.timers_seen(2);
    server.advance(150);
    // The interval fired at 100 and made its second request (h 3, at 250, made when the clock was at 150); the wait fired
    // at 150, and the job cleared the interval and made the third wait (h 4, at 1150).
    server.pool.wait_for_request_for_tests(r#"{"op":"timer","h":4,"at":1150}"#);
    server.advance(1000);
    assert_eq!(result(&job, "m3b"), serde_json::json!(1));
}

/// M4: timers of one end fire in the order of their creation; a timer of an earlier time fires first.
#[test]
fn the_order_of_timers_with_one_end_is_the_order_of_their_creation() {
    let server = server(
        "jobs.define('m4', async () => {
    const order = []
    setTimeout(() => order.push('a'), 50)
    setTimeout(() => order.push('b'), 50)
    setTimeout(() => order.push('c'), 10)
    setTimeout(() => order.push('d'), 50)
    await new Promise((resolve) => setTimeout(resolve, 60))
    return order
})
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "m4");
    server.timers_seen(5);
    server.advance(60);
    assert_eq!(result(&job, "m4"), serde_json::json!(["c", "a", "b", "d"]));
}

/// M5: a timer that is pending at the end of its call is dropped: no floating event, no JS later. Its twin, with the
/// call awaiting the timer, runs its JS.
#[test]
fn a_pending_timer_at_the_end_of_a_call_is_dropped_with_no_event() {
    let events = collect_events();
    let server = server(
        "jobs.define('m5', async () => {
    setTimeout(() => __test.mark('dropped-ran'), 1000)
    await __test.wait('go')
    return 'x'
})
jobs.define('twin', async () => {
    setTimeout(() => __test.mark('twin-ran'), 1000)
    await new Promise((resolve) => setTimeout(resolve, 2000))
    return 'y'
})
jobs.define('barrier', () => 'barrier')
",
    );
    let runtime = tokio_runtime_with(&events);
    let job = server.job(&runtime, "m5");
    // The request of the timer is served (and in flight) before the call ends.
    server.timers_seen(1);
    server.pool.open_for_tests("go");
    assert_eq!(result(&job, "m5"), serde_json::json!("x"));
    assert_eq!(events.named("floating_promise").len(), 0, "{:?}", events.all());
    server.advance(5000);
    // The thread serves the barrier after any message of the dropped timer: no JS of the timer ran before it.
    assert_eq!(result(&server.job(&runtime, "barrier"), "barrier"), serde_json::json!("barrier"));
    assert!(!server.pool.requests_for_tests().contains(&"mark:dropped-ran".to_string()), "{:?}", server.pool.requests_for_tests());
    // The twin: the same callback, with the call awaiting its timers, runs.
    let twin = server.job(&runtime, "twin");
    server.timers_seen(3);
    server.advance(2000);
    assert_eq!(result(&twin, "twin"), serde_json::json!("y"));
    assert!(server.pool.requests_for_tests().contains(&"mark:twin-ran".to_string()));
}

/// M6: each timer function throws `unavailable_here` at the load, in a hook and in a transaction.
#[test]
fn timers_throw_at_load_in_a_hook_and_in_a_transaction() {
    let server = server(
        "const NAMES = ['setTimeout', 'setInterval', 'clearTimeout', 'clearInterval']
const codes = () => {
    const out = []
    for (const name of NAMES) {
        try { globalThis[name](() => {}, 1); out.push('allowed') } catch (error) { out.push(error.code) }
    }
    return out
}
const atLoad = codes()
hooks.before('notes/notes', 'create', async () => { throw new Error(codes().join(',')) })
jobs.define('load', () => atLoad)
jobs.define('inside', () => db.transaction(async () => codes()))
jobs.define('outside', () => codes())
",
    );
    let unavailable = serde_json::json!(["unavailable_here", "unavailable_here", "unavailable_here", "unavailable_here"]);
    assert_eq!(result(&server.job(&tokio_runtime(), "load"), "load"), unavailable);
    assert_eq!(result(&server.job(&tokio_runtime(), "inside"), "inside"), unavailable);
    // The twin: in a job outside a transaction the set functions work, and the clear functions throw nothing.
    let outside = result(&server.job(&tokio_runtime(), "outside"), "outside");
    assert_eq!(outside, serde_json::json!(["allowed", "allowed", "allowed", "allowed"]));
    let error = server.write_note("n1").unwrap_err();
    assert_eq!(error.code(), "server_error");
    let message = "unavailable_here,unavailable_here,unavailable_here,unavailable_here";
    let failed: Vec<_> = events::with_field("event", "hook_failed")
        .into_iter()
        .filter(|event| event.fields.get("request_id").is_some_and(|id| id == "timers-test"))
        .filter(|event| event.fields.values().any(|value| value.contains(message)))
        .collect();
    assert_eq!(failed.len(), 1, "{:?}", events::with_field("event", "hook_failed"));
}

/// M7: `NaN` and a negative delay count as 0; a delay above 2^31 - 1 counts as 1.
#[test]
fn ms_that_is_nan_negative_or_too_large_counts_as_the_rule_says() {
    let server = server(
        "jobs.define('m7', async () => {
    const fired = []
    setTimeout(() => fired.push('nan'), NaN)
    setTimeout(() => fired.push('negative'), -5)
    setTimeout(() => fired.push('large'), 2 ** 31)
    await new Promise((resolve) => setTimeout(resolve, 0))
    const atZero = fired.slice()
    await new Promise((resolve) => setTimeout(resolve, 1))
    return { atZero, all: fired }
})
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "m7");
    // The fifth timer is made after the clock stood at 0 for the first four: its time is 1.
    server.pool.wait_for_request_for_tests(r#"{"op":"timer","h":5,"at":1}"#);
    server.advance(1);
    assert_eq!(result(&job, "m7"), serde_json::json!({ "atZero": ["nan", "negative"], "all": ["nan", "negative", "large"] }));
}

/// A callback that throws ends the call with that throw.
#[test]
fn a_timer_callback_that_throws_ends_the_call_with_that_throw() {
    let server = server(
        "jobs.define('boom', async () => {
    setTimeout(() => { throw new Error('boom') }, 5)
    await new Promise((resolve) => setTimeout(resolve, 1000))
    return 'unreachable'
})
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "boom");
    server.timers_seen(2);
    server.advance(5);
    match within_guard(&job, "boom") {
        Err(CallError::Thrown { message, .. }) => assert!(message.contains("boom"), "{message}"),
        other => panic!("the call did not end with the throw: {other:?}"),
    }
}

/// With no database on the pool there is no clock: a timer is `unavailable_here`.
#[test]
fn a_timer_with_no_database_is_unavailable_here() {
    let pool = pool_with(
        "jobs.define('lonely', async () => {
    await new Promise((resolve) => setTimeout(resolve, 10))
    return 'unreachable'
})
",
        shared_settings(1, 4),
    );
    let runtime = tokio_runtime();
    let job = spawn_job(&runtime, &pool, "lonely", HOUR);
    match support::job_result(&job, "lonely") {
        Err(CallError::Thrown { code, .. }) => assert_eq!(code.as_deref(), Some("unavailable_here")),
        other => panic!("the call did not end with unavailable_here: {other:?}"),
    }
}

/// M6 (review 1-2): `cancel` ends a request in flight; its promise gets `{ "cancelled": true }`, and the other timers go
/// on. A `cancel` of a handle that is not in flight is answered `{ "done": true }`.
#[test]
fn cancel_ends_a_request_in_flight_and_its_promise_gets_cancelled() {
    let server = server(
        "jobs.define('cancel', async () => {
    const first = __test.side('timer', { h: 100, at: 1000 })
    const second = __test.side('timer', { h: 101, at: 2000 })
    const done = JSON.parse(await __test.side('cancel', { h: 100 }))
    const none = JSON.parse(await __test.side('cancel', { h: 999 }))
    return [done, none, JSON.parse(await first), JSON.parse(await second)]
})
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "cancel");
    server.pool.wait_for_request_for_tests(r#"{"op":"cancel","h":999}"#);
    server.advance(2000);
    assert_eq!(result(&job, "cancel"), serde_json::json!([{ "done": true }, { "done": true }, { "cancelled": true }, { "fired": true }]));
}

/// M10: a side request that comes while a database request waits inside `db.transaction` is refused (ruling 34); it is
/// answered before the database request.
#[test]
fn a_side_request_during_a_database_wait_in_a_transaction_is_refused() {
    let a1 = test_id("a1");
    let server = server(&format!(
        "hooks.before('notes/authors', 'create', async () => {{ await __test.wait('hold') }})
jobs.define('m10', () => db.transaction(async (tx) => {{
    const write = tx.create('notes/authors', {{ id: '{a1}', name: 'x' }})
    let refused
    try {{ await __test.side('timer', {{ at: 0 }}); refused = 'answered' }} catch (error) {{ refused = [error.code, error.message] }}
    __test.mark('refused')
    await write
    __test.mark('write-answered')
    return refused
}}))
"
    ));
    server.pool.gate_hooks_for_tests("hold");
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "m10");
    server.pool.wait_for_request_for_tests("mark:refused");
    // The gate is still closed: the write has not been answered.
    assert!(!server.pool.requests_for_tests().contains(&"mark:write-answered".to_string()));
    server.pool.open_for_tests("hold");
    let refused = result(&job, "m10");
    assert_eq!(refused[0], "unavailable_here", "{refused}");
    let message = refused[1].as_str().unwrap();
    assert!(message.contains("the single writer") && message.contains("timer"), "{message}");
}

/// M11: `op` is the first key of each side request, whatever the order of the fields that the caller gives.
#[test]
fn op_is_the_first_key_of_each_side_request() {
    let server = server(
        "jobs.define('m11', async () => {
    const id = setTimeout(() => {}, 5000)
    clearTimeout(id)
    // `op` and `h` of the fields do not move or replace the first two keys.
    await __test.side('cancel', { z: 1, op: 'timer', h: 7, a: 2 })
    await __test.side('cancel', { z: 1 })
    return 'ok'
})
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "m11");
    assert_eq!(result(&job, "m11"), serde_json::json!("ok"));
    let requests = server.pool.requests_for_tests();
    let sides: Vec<&String> = requests.iter().filter(|text| text.contains("\"op\":")).collect();
    // The timer, its cancel, and the two cancels of the test.
    assert_eq!(sides.len(), 4, "{requests:?}");
    assert!(sides.iter().all(|text| text.starts_with("{\"op\":\"")), "{requests:?}");
    assert!(requests.contains(&r#"{"op":"cancel","h":7,"z":1,"a":2}"#.to_string()), "{requests:?}");
    // The timer took the handle 1: the next new handle is 2.
    assert!(requests.contains(&r#"{"op":"cancel","h":2,"z":1}"#.to_string()), "{requests:?}");
    assert!(requests.contains(&r#"{"op":"timer","h":1,"at":5000}"#.to_string()), "{requests:?}");
    assert!(requests.contains(&r#"{"op":"cancel","h":1}"#.to_string()), "{requests:?}");
}

/// The cap: a call keeps 1024 timers in flight; the next `setTimeout` or `setInterval` throws `limit_exceeded`, and a
/// clear makes room again.
#[test]
fn the_1025th_timer_in_flight_throws_limit_exceeded() {
    let server = server(
        "jobs.define('cap', () => {
    const ids = []
    for (let i = 0; i < 1024; i++) ids.push(setTimeout(() => {}, 100000))
    const code = (make) => { try { make(); return 'allowed' } catch (error) { return error.code } }
    const timeout = code(() => setTimeout(() => {}, 1))
    const interval = code(() => setInterval(() => {}, 1))
    clearTimeout(ids[0])
    const afterClear = code(() => setTimeout(() => {}, 1))
    return { timeout, interval, afterClear }
})
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "cap");
    assert_eq!(
        result(&job, "cap"),
        serde_json::json!({ "timeout": "limit_exceeded", "interval": "limit_exceeded", "afterClear": "allowed" })
    );
}

/// A timer that fires frees its slot: 1100 timeouts one after another stay under the cap of 1024.
#[test]
fn a_timer_that_fires_frees_its_slot() {
    let server = server(
        "jobs.define('slots', async () => {
    for (let i = 0; i < 1100; i++) await new Promise((resolve) => setTimeout(resolve, 0))
    return 'done'
})
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "slots");
    assert_eq!(result(&job, "slots"), serde_json::json!("done"));
}

/// An interval of 0 ms has a period of 1 ms: its request is for the time now + 1.
#[test]
fn an_interval_of_zero_has_a_period_of_one_millisecond() {
    let server = server(
        "jobs.define('zero', async () => {
    const id = setInterval(() => {}, 0)
    await new Promise((resolve) => setTimeout(resolve, 5))
    clearInterval(id)
    return 'done'
})
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "zero");
    server.timers_seen(2);
    let requests = server.pool.requests_for_tests();
    assert!(requests.contains(&r#"{"op":"timer","h":1,"at":1}"#.to_string()), "{requests:?}");
    server.advance(5);
    assert_eq!(result(&job, "zero"), serde_json::json!("done"));
}

/// A fraction of a millisecond is cut, and `2^31 - 1` is kept (only a larger delay counts as 1).
#[test]
fn a_fractional_delay_is_cut_and_the_largest_delay_is_kept() {
    let server = server(
        "jobs.define('edges', async () => {
    setTimeout(() => {}, 1.9)
    setTimeout(() => {}, 2147483647)
    await new Promise((resolve) => setTimeout(resolve, 5))
    return 'done'
})
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "edges");
    server.timers_seen(3);
    let requests = server.pool.requests_for_tests();
    assert!(requests.contains(&r#"{"op":"timer","h":1,"at":1}"#.to_string()), "{requests:?}");
    assert!(requests.contains(&r#"{"op":"timer","h":2,"at":2147483647}"#.to_string()), "{requests:?}");
    server.advance(5);
    assert_eq!(result(&job, "edges"), serde_json::json!("done"));
}

/// A call that clears a timer and returns while the answer of the cancel is open ends clean (the cancel is quiet).
#[test]
fn a_call_that_clears_a_timer_and_returns_ends_clean() {
    let events = collect_events();
    let server = server(
        "jobs.define('clear', () => {
    clearTimeout(setTimeout(() => {}, 1000))
    return 'done'
})
",
    );
    let runtime = tokio_runtime_with(&events);
    let job = server.job(&runtime, "clear");
    assert_eq!(result(&job, "clear"), serde_json::json!("done"));
    assert_eq!(events.named("floating_promise").len(), 0, "{:?}", events.all());
}

/// A rejected promise that an async timer callback returns ends the call with that rejection, as a throw does.
#[test]
fn an_async_timer_callback_that_rejects_ends_the_call_with_that_error() {
    let server = server(
        "jobs.define('async-boom', async () => {
    setTimeout(async () => { await null; throw new Error('async-boom') }, 5)
    await new Promise((resolve) => setTimeout(resolve, 1000))
    return 'unreachable'
})
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "async-boom");
    server.timers_seen(2);
    server.advance(5);
    // The wait of the job ends too, so that a call that kept going would return and the test would see it.
    server.advance(1000);
    match within_guard(&job, "async-boom") {
        Err(CallError::Thrown { message, .. }) => assert!(message.contains("async-boom"), "{message}"),
        other => panic!("the call did not end with the rejection: {other:?}"),
    }
}
