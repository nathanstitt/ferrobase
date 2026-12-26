//! The shared threads of the pool (docs/specs/2026-12-06-js-runtime-3-design.md, sections 7.1, 7.4 and 7.5; Task 12C):
//! places from the two memory settings, the route of a call, the end of a thread, and a call whose caller is gone.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. A test waits on
//! `Pool::wait_for_counts`, on a request that the pool's test server recorded, on a gate, or on the result of a call.
//! The pools run on a held timer: a test about a limit sees the call at its point and moves the timer past the limit.
//! `HANG_GUARD` is a failure path only.
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{HookReply, HookTimer};
use ferrobase_js::{CallError, Class, LIMIT_HELD_AFTER_WAKE, Pool, PoolError, PoolSettings, RuntimeSettings, TimeoutOf};
use support::{
    CALL_MEMORY, CallUntil, HANG_GUARD, MemoryTx, POOL_PRELUDE, TestTimer, collect_events, far, guard_at, job_call, job_result, note,
    pool_schema, pool_with, seen, shared_settings, spawn_call, spawn_job, tokio_runtime, wait_for, wait_for_shared, within_guard,
};

/// One hour: the limit of a call that must not end by time.
const HOUR: Duration = Duration::from_secs(3600);

/// The limit of a call that a test moves the clock past; `BACKSTOP` is its wall backstop.
const LIMIT: Duration = Duration::from_secs(10);
const BACKSTOP: Duration = ferrobase_js::call_backstop(LIMIT);

/// The turn limit of the tests that end a turn while the backstop of its call has not passed.
const SHORT_TURN: Duration = Duration::from_secs(5);

/// How far before or past an end the clock stops.
const MARGIN: Duration = Duration::from_secs(1);

/// Jobs of the tests: `wait-a`, `wait-b`, `wait-c`, `wait-d`, `wait-e` await the gate of their letter and return it; `ok`
/// returns `'ok'`.
const WAITERS: &str =
    "for (const name of ['a', 'b', 'c', 'd', 'e']) jobs.define('wait-' + name, async () => { await __test.wait(name); return name })
jobs.define('ok', () => 'ok')
hooks.guard('notes/notes', 'create', () => {})
";

/// A pool of `WAITERS` and `body` on a held timer: no limit comes by real time.
fn pool(body: &str, settings: PoolSettings) -> Arc<Pool> {
    pool_with(&format!("{WAITERS}{body}"), settings)
}

/// `pool`, and its held timer: a test about a limit moves it past the limit.
fn timed_pool(body: &str, settings: PoolSettings) -> (Arc<Pool>, Arc<TestTimer>) {
    support::pool_timed(&format!("{WAITERS}{body}"), settings)
}

/// The index of the first hook of `kind` for a create of `notes/notes`.
fn hook_index(pool: &Pool, kind: ferrobase_data::HookKind) -> usize {
    let registrations = pool.registrations();
    let table = match kind {
        ferrobase_data::HookKind::Guard => &registrations.hooks.guard,
        _ => &registrations.hooks.before,
    };
    table
        .get(&(support::notes(), ferrobase_data::Operation::Create))
        .and_then(|indexes| indexes.first().copied())
        .unwrap_or_else(|| panic!("no {kind:?} hook"))
}

/// A call of the guard of the bundle, which ends at once.
fn guard_call(pool: &Pool) -> ferrobase_data::HookCall {
    guard_at(hook_index(pool, ferrobase_data::HookKind::Guard), note("n", "x"))
}

#[test]
fn a_call_takes_the_shared_thread_with_the_fewest_calls() {
    let runtime = tokio_runtime();
    let pool = pool("", shared_settings(2, 4));
    let a = spawn_job(&runtime, &pool, "wait-a", HOUR);
    let b = spawn_job(&runtime, &pool, "wait-b", HOUR);
    wait_for(&pool, |counts| counts.shared_calls == 2);
    assert_eq!(pool.calls_of_shared_for_tests(), vec![1, 1]);
    pool.open_for_tests("a");
    pool.open_for_tests("b");
    assert_eq!(job_result(&a, "A"), Ok("\"a\"".to_string()));
    assert_eq!(job_result(&b, "B"), Ok("\"b\"".to_string()));
}

#[test]
fn a_write_session_gets_its_runtime_while_each_place_is_taken() {
    let runtime = tokio_runtime();
    let pool = pool("", shared_settings(1, 2));
    let a = spawn_job(&runtime, &pool, "wait-a", HOUR);
    let b = spawn_job(&runtime, &pool, "wait-b", HOUR);
    wait_for(&pool, |counts| counts.shared_calls == 2);
    let c = spawn_job(&runtime, &pool, "ok", HOUR);
    wait_for(&pool, |counts| counts.waiting_calls == 1);
    let mut lease = pool.lease().unwrap_or_else(|_| panic!("no write runtime while the places were taken"));
    assert_eq!(lease.call_until(guard_call(&pool), &mut MemoryTx::default(), far()), Ok(HookReply::Done));
    drop(lease);
    pool.open_for_tests("a");
    assert_eq!(job_result(&a, "A"), Ok("\"a\"".to_string()));
    assert_eq!(job_result(&c, "C"), Ok("\"ok\"".to_string()));
    pool.open_for_tests("b");
    assert_eq!(job_result(&b, "B"), Ok("\"b\"".to_string()));
}

#[test]
fn the_places_of_a_thread_come_from_the_two_memory_settings() {
    let four =
        PoolSettings { shared_call_memory_bytes: CALL_MEMORY, shared_thread_memory_bytes: 5 * CALL_MEMORY, ..PoolSettings::default() };
    // A place holds the call memory and the growth cap (G125).
    assert_eq!(four.places_of_a_thread(), 4);
    assert_eq!(PoolSettings::default().places_of_a_thread(), 102);
    // A thread of the memory of one call has one place.
    let one = PoolSettings { shared_thread_memory_bytes: CALL_MEMORY, ..four };
    assert_eq!(one.places_of_a_thread(), 1);
    let none = PoolSettings { shared_thread_memory_bytes: CALL_MEMORY - 1, ..shared_settings(1, 1) };
    match Pool::start(support::bundle(""), Arc::new(pool_schema()), none) {
        Err(PoolError::Settings(text)) => {
            assert!(text.contains("shared_thread_memory_bytes") && text.contains("shared_call_memory_bytes"), "{text}");
        }
        Err(other) => panic!("expected a settings error, got {other}"),
        Ok(_) => panic!("the pool started with no place"),
    }
    let runtime = tokio_runtime();
    let pool = pool("", shared_settings(1, 4));
    let waiting: Vec<_> = ["wait-a", "wait-b", "wait-c", "wait-d"].iter().map(|name| spawn_job(&runtime, &pool, name, HOUR)).collect();
    wait_for(&pool, |counts| counts.shared_calls == 4);
    let fifth = spawn_job(&runtime, &pool, "wait-e", HOUR);
    wait_for(&pool, |counts| counts.waiting_calls == 1);
    assert_eq!(pool.counts().shared_calls, 4, "a fifth call started on a thread of four places");
    for name in ["a", "b", "c", "d", "e"] {
        pool.open_for_tests(name);
    }
    for receiver in &waiting {
        assert!(job_result(receiver, "a waiting call").is_ok());
    }
    assert_eq!(job_result(&fifth, "the fifth call"), Ok("\"e\"".to_string()));
}

#[test]
fn a_loop_on_a_shared_thread_holds_only_the_calls_of_that_thread_until_the_turn_limit() {
    let runtime = tokio_runtime();
    let turn_limit = Duration::from_millis(30);
    let settings = PoolSettings { write_runtimes: 2, turn_limit, ..shared_settings(1, 4) };
    let (pool, timer) = timed_pool("jobs.define('loop', () => { __test.mark('loop'); for (;;) {} })\n", settings);
    let a = spawn_job(&runtime, &pool, "wait-a", HOUR);
    seen(&pool, "wait:a");
    let b = spawn_job(&runtime, &pool, "loop", HOUR);
    seen(&pool, "mark:loop");
    let mut lease = pool.lease().unwrap_or_else(|_| panic!("no write runtime"));
    assert_eq!(lease.call_until(guard_call(&pool), &mut MemoryTx::default(), far()), Ok(HookReply::Done));
    timer.advance(turn_limit);
    assert_eq!(job_result(&b, "the loop"), Err(CallError::Timeout(TimeoutOf::Turn)));
    pool.open_for_tests("a");
    assert_eq!(job_result(&a, "A"), Ok("\"a\"".to_string()));
    assert_eq!(pool.counts().shared_recreations, 0);
}

#[test]
fn a_job_that_a_stopped_call_left_does_not_run_in_the_next_call() {
    let runtime = tokio_runtime();
    let turn_limit = Duration::from_millis(30);
    let settings = PoolSettings { turn_limit, ..shared_settings(1, 4) };
    let (pool, timer) = timed_pool(
        "jobs.define('left', () => { Promise.resolve().then(() => __test.mark('late')); (async () => { for (;;) await null })(); __test.mark('loop'); for (;;) {} })
jobs.define('next', async () => { await null; return 'b' })
",
        settings,
    );
    let a = spawn_job(&runtime, &pool, "left", HOUR);
    seen(&pool, "mark:loop");
    timer.advance(turn_limit);
    assert_eq!(job_result(&a, "A"), Err(CallError::Timeout(TimeoutOf::Turn)));
    let b = spawn_job(&runtime, &pool, "next", HOUR);
    assert_eq!(job_result(&b, "B"), Ok("\"b\"".to_string()));
    assert!(!pool.requests_for_tests().iter().any(|text| text == "mark:late"), "{:?}", pool.requests_for_tests());
}

#[test]
fn the_memory_limit_of_a_call_ends_only_that_call() {
    let events = collect_events();
    let runtime = tokio_runtime();
    let pool = pool(
        "jobs.define('hold', async () => { globalThis.held = 'a'.repeat(8 << 20); await __test.wait('a'); return held.length })
jobs.define('fill', () => { const a = []; for (;;) a.push({ i: a.length }) })
hooks.before('notes/notes', 'create', async () => { await __test.wait('hook') })
",
        shared_settings(1, 4),
    );
    let (mut tx, hook_gate) = MemoryTx::with_gate("hook");
    let mut lease = pool.lease().unwrap_or_else(|_| panic!("no write runtime"));
    let before = support::before_at(hook_index(&pool, ferrobase_data::HookKind::Before), note("n", "x"));
    let hook = support::on_thread(move || lease.call_until(before, &mut tx, far()));
    let a = spawn_job(&runtime, &pool, "hold", HOUR);
    seen(&pool, "wait:a");
    let b = spawn_job(&runtime, &pool, "fill", HOUR);
    assert_eq!(job_result(&b, "B"), Err(CallError::OutOfMemory));
    pool.open_for_tests("a");
    assert_eq!(job_result(&a, "A"), Ok("8388608".to_string()));
    hook_gate.send(()).unwrap();
    assert!(matches!(within_guard(&hook, "the hook"), Ok(HookReply::Record(_))));
    assert_eq!(pool.counts().shared_recreations, 0);
    assert_eq!(pool.counts().write_recreations, 0);
    assert!(events.named("runtime_recreated").is_empty(), "{:?}", events.named("runtime_recreated"));
}

#[test]
fn a_job_that_never_ends_times_out_and_frees_its_place() {
    let runtime = tokio_runtime();
    let short = Duration::from_millis(30);
    let settings = PoolSettings { turn_limit: short, ..shared_settings(1, 1) };
    let (pool, timer) = timed_pool(
        "jobs.define('loop', () => { __test.mark('loop'); for (;;) {} })\njobs.define('never', async () => { await new Promise(() => {}) })\n",
        settings,
    );
    // The loop and the wait: the test sees the call at its point, then moves the timer past its limit (for the wait,
    // which is off the CPU, the wall backstop of the call limit; ruling 14 of g88).
    let cases = [
        ("loop", HOUR, Some("mark:loop"), CallError::Timeout(TimeoutOf::Turn)),
        ("wait-a", short, Some("wait:a"), CallError::Timeout(TimeoutOf::Call)),
        ("never", HOUR, None, CallError::NeverEnds),
    ];
    for (name, limit, point, expected) in cases {
        let call = spawn_job(&runtime, &pool, name, limit);
        if let Some(point) = point {
            seen(&pool, point);
            timer.advance(ferrobase_js::call_backstop(short));
            pool.wake_limits_for_tests();
        }
        assert_eq!(job_result(&call, name), Err(expected), "{name}");
        wait_for(&pool, |counts| counts.shared_calls == 0);
        assert_eq!(pool.counts().shared_recreations, 0, "{name}");
    }
    let ok = spawn_job(&runtime, &pool, "ok", HOUR);
    assert_eq!(job_result(&ok, "ok"), Ok("\"ok\"".to_string()));
}

#[test]
fn a_call_that_did_not_start_is_not_failed_when_its_thread_ends() {
    let runtime = tokio_runtime();
    let pool = pool("jobs.define('panic', () => { __test.block('g'); __test.panic() })\n", shared_settings(1, 2));
    let gate = pool.shared_gate_for_tests(0, "g");
    let a = spawn_job(&runtime, &pool, "panic", HOUR);
    seen(&pool, "block:g");
    let b = spawn_job(&runtime, &pool, "ok", HOUR);
    wait_for(&pool, |counts| counts.shared_calls == 2);
    gate.send(()).unwrap();
    assert_eq!(job_result(&a, "A"), Err(CallError::Recreated("panic")));
    assert_eq!(job_result(&b, "B"), Ok("\"ok\"".to_string()));
    assert_eq!(pool.counts().shared_recreations, 1);
}

/// Takes a place of `class` on `runtime` and keeps it until the test sends on the second result; the first result says
/// that the place came.
fn hold_place(
    runtime: &tokio::runtime::Runtime,
    pool: &Arc<Pool>,
    class: Class,
) -> (std::sync::mpsc::Receiver<bool>, tokio::sync::oneshot::Sender<()>) {
    let (got, granted) = std::sync::mpsc::channel();
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let pool = pool.clone();
    ferrobase_log::spawn_on(runtime.handle(), async move {
        let place = pool.place(class).await;
        let _ = got.send(place.is_some());
        let _ = released.await;
        drop(place);
    });
    (granted, release)
}

#[test]
fn after_runs_take_at_most_their_share_of_the_places() {
    let runtime = tokio_runtime();
    let settings = PoolSettings { after_calls: 2, ..shared_settings(1, 4) };
    let pool = pool("", settings);
    let first = hold_place(&runtime, &pool, Class::After);
    let second = hold_place(&runtime, &pool, Class::After);
    assert!(within_guard(&first.0, "the first after place"));
    assert!(within_guard(&second.0, "the second after place"));
    let third = hold_place(&runtime, &pool, Class::After);
    wait_for(&pool, |counts| counts.shared_calls == 2 && counts.waiting_calls == 1);
    let job = hold_place(&runtime, &pool, Class::Job);
    assert!(within_guard(&job.0, "the job place"));
    wait_for(&pool, |counts| counts.shared_calls == 3);
    first.1.send(()).unwrap();
    assert!(within_guard(&third.0, "the third after place"));
    wait_for(&pool, |counts| counts.shared_calls == 3 && counts.waiting_calls == 0);
}

/// The bundle of a pool whose load fails while the flag `flag` is set, with the job `panic`: it blocks the thread at the
/// gate `g` and then panics.
fn failing_load(flag: &str) -> String {
    format!(
        "if (__test.flag('{flag}')) throw new Error('the load fails while the flag is set')
jobs.define('panic', () => {{ __test.block('g'); __test.panic() }})
"
    )
}

/// Ends the one shared thread of `pool` by a panic while the flag `flag` is set, so that the restart of its slot fails;
/// waits until that restart ended with no caller that waits (the slot is empty and no helper runs).
fn empty_the_slot(runtime: &tokio::runtime::Runtime, pool: &Arc<Pool>, flag: &str) {
    let gate = pool.shared_gate_for_tests(0, "g");
    let a = spawn_job(runtime, pool, "panic", HOUR);
    seen(pool, "block:g");
    pool.set_flag_for_tests(flag, true);
    gate.send(()).unwrap();
    assert_eq!(job_result(&a, "A"), Err(CallError::Recreated("panic")));
    wait_for_shared(pool, |counts| counts.restart_attempts == 1 && counts.restart_helpers == 0);
}

#[test]
fn a_slot_whose_restart_fails_is_empty_and_the_next_call_tries_again() {
    let runtime = tokio_runtime();
    let pool = pool(&failing_load("h8-fail-load"), shared_settings(1, 2));
    pool.pace_restarts_for_tests();
    empty_the_slot(&runtime, &pool, "h8-fail-load");
    // B finds the slot empty and tries again; the load fails, and the helper waits one load limit while B waits.
    let b = spawn_job(&runtime, &pool, "ok", HOUR);
    wait_for(&pool, |counts| counts.waiting_calls == 1);
    wait_for_shared(&pool, |counts| counts.restart_attempts == 2 && counts.paced_restarts == 1);
    pool.set_flag_for_tests("h8-fail-load", false);
    // No other call comes: the helper itself tries again after the load limit.
    pool.step_restarts_for_tests();
    assert_eq!(job_result(&b, "B"), Ok("\"ok\"".to_string()));
    assert_eq!(pool.counts().shared_recreations, 1);
    assert_eq!(pool.shared_counts_for_tests().restart_attempts, 3);
}

#[test]
fn a_load_that_always_fails_is_tried_once_for_each_load_limit_while_calls_wait() {
    let events = collect_events();
    let runtime = tokio_runtime();
    let pool = pool(&failing_load("h8b-fail-load"), shared_settings(1, 2));
    pool.pace_restarts_for_tests();
    empty_the_slot(&runtime, &pool, "h8b-fail-load");
    let waiting: Vec<_> = (0..3).map(|_| spawn_job(&runtime, &pool, "ok", HOUR)).collect();
    wait_for(&pool, |counts| counts.waiting_calls == 3);
    // The three callers start one load, not three.
    wait_for_shared(&pool, |counts| counts.restart_attempts == 2 && counts.paced_restarts == 1);
    for attempts in 3..=6 {
        pool.step_restarts_for_tests();
        wait_for_shared(&pool, move |counts| counts.restart_attempts == attempts && counts.paced_restarts == 1);
    }
    assert_eq!(pool.shared_counts_for_tests().restart_attempts, 6);
    assert_eq!(events.named("runtime_start_failed").len(), 6, "one log event for each load, not for each call");
    pool.set_flag_for_tests("h8b-fail-load", false);
    pool.step_restarts_for_tests();
    for (index, call) in waiting.iter().enumerate() {
        assert_eq!(job_result(call, &format!("call {index}")), Ok("\"ok\"".to_string()));
    }
    assert_eq!(pool.counts().shared_recreations, 1);
    assert_eq!(pool.shared_counts_for_tests().restart_attempts, 7);
}

#[test]
fn two_calls_at_one_time_do_not_see_the_globals_of_the_other() {
    let runtime = tokio_runtime();
    let pool = pool(
        "jobs.define('set', async () => { globalThis.x = 'a'; Array.prototype.leak = 1; await __test.wait('a'); return 'set' })
jobs.define('read', () => typeof globalThis.x + ' ' + typeof [].leak)
",
        shared_settings(1, 4),
    );
    let a = spawn_job(&runtime, &pool, "set", HOUR);
    seen(&pool, "wait:a");
    let b = spawn_job(&runtime, &pool, "read", HOUR);
    assert_eq!(job_result(&b, "B"), Ok("\"undefined undefined\"".to_string()));
    pool.open_for_tests("a");
    assert_eq!(job_result(&a, "A"), Ok("\"set\"".to_string()));
}

/// A source map larger than `MAX_MAP_BYTES` does not stop the start of the pool (the ruling after review 5 of 3a):
/// the stacks stay unmapped, and one `warn` event names the size. Mutation: the size refuses the bundle again →
/// `Pool::start` fails with `source_map`.
///
/// The case runs in the process of the other tests: the memory limit of a call counts the bytes that QuickJS asked for,
/// so the large block that the map frees changes no limit of a later runtime (the ruling after review 6 of 3a).
#[test]
fn a_source_map_over_the_limit_leaves_the_stacks_unmapped_with_one_warn_event() {
    let events = collect_events();
    let (bundle, bytes) = large_map_bundle();
    let pool = match Pool::start_with_timer(bundle, Arc::new(pool_schema()), shared_settings(1, 2), TestTimer::held()) {
        Ok(pool) => pool,
        Err(error) => panic!("a large source map stopped the start: {error}"),
    };
    let warned = events.named("source_map_too_large");
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert_eq!(warned[0].level, tracing::Level::WARN);
    assert_eq!(warned[0].field("bytes"), Some(bytes.to_string().as_str()));
    let runtime = tokio_runtime();
    match runtime.block_on(pool.run_for_tests("throws", "null")) {
        Err(CallError::Thrown { stack, .. }) => assert!(stack.contains("server/notes.js"), "the stack is not the bundle's: {stack}"),
        other => panic!("the job gave {other:?}"),
    }
}

/// The memory limit of a call is the same on every OS (the ruling after review 6 of 3a): it counts the bytes that
/// QuickJS asked for, not the usable size that the allocator gives. Before, on macOS a pool with a source map of more
/// than 16 MiB freed the map, the allocator gave that block again for a smaller request of a later call runtime, and
/// `malloc_size` of the block counted against the 16 MiB limit: a call that holds a text of 8 MiB ended out of memory.
/// Mutation: the runtimes use the allocator functions of QuickJS (no `rust-alloc` feature of `rquickjs`) → the job
/// ends `OutOfMemory` on macOS.
#[test]
fn the_memory_limit_of_a_call_counts_the_bytes_that_quickjs_asked_for() {
    let runtime = tokio_runtime();
    let (bundle, _) = large_map_bundle();
    match Pool::start_with_timer(bundle, Arc::new(pool_schema()), shared_settings(1, 2), TestTimer::held()) {
        Ok(large) => drop(large),
        Err(error) => panic!("a large source map stopped the start: {error}"),
    }
    let pool = pool(
        "jobs.define('eight', async () => { const held = 'a'.repeat(8 << 20); await __test.wait('a'); return held.length })\n",
        shared_settings(1, 4),
    );
    pool.open_for_tests("a");
    assert_eq!(runtime.block_on(pool.run_for_tests("eight", "null")), Ok("8388608".to_string()));
}

/// A bundle whose source map is larger than `MAX_MAP_BYTES`, and the size of the map.
fn large_map_bundle() -> (ferrobase_js::Bundle, usize) {
    let code = format!("{POOL_PRELUDE}jobs.define('throws', () => {{ throw new Error('boom') }})\n");
    let map = format!(r#"{{"version":3,"sources":["a.ts"],"names":[],"mappings":"{}AAAA"}}"#, ";".repeat(ferrobase_js::MAX_MAP_BYTES));
    let bytes = map.len();
    (ferrobase_js::Bundle::single(ferrobase_data::PackageName::parse("notes").unwrap(), code, Some(map), "large-map"), bytes)
}

/// Review 6 of 3a, item 6: a thrown message with a lone surrogate keeps its text, with U+FFFD in the place of each
/// lone surrogate; a `FerrobaseError`'s fields too. Before the fix the message read failed and the call gave the name
/// of the error (`Error`). Mutation: the message is read as a strict UTF-8 text → `Error`.
#[test]
fn a_thrown_message_with_a_lone_surrogate_keeps_its_text() {
    let runtime = tokio_runtime();
    let pool = pool(
        "jobs.define('surrogate', () => { throw new Error('t\\uD800x\\uDFFF end') })
jobs.define('ferrobase', () => { const error = new Error('m\\uD800'); error.name = 'FerrobaseError'; error.code = 'rejected'; error.reason = 'r\\uDC00'; throw error })
jobs.define('value', () => { throw 'v\\uD800' })
",
        shared_settings(1, 2),
    );
    match runtime.block_on(pool.run_for_tests("surrogate", "null")) {
        Err(CallError::Thrown { message, .. }) => assert_eq!(message, "t\u{FFFD}x\u{FFFD} end"),
        other => panic!("the job gave {other:?}"),
    }
    match runtime.block_on(pool.run_for_tests("ferrobase", "null")) {
        Err(CallError::Thrown { message, code, .. }) => {
            assert_eq!((message.as_str(), code.as_deref()), ("m\u{FFFD}", Some("rejected")));
        }
        other => panic!("the job gave {other:?}"),
    }
    match runtime.block_on(pool.run_for_tests("value", "null")) {
        Err(CallError::Thrown { message, .. }) => assert_eq!(message, "v\u{FFFD}"),
        other => panic!("the job gave {other:?}"),
    }
}

#[test]
fn run_for_tests_of_an_unknown_job_is_an_error() {
    let runtime = tokio_runtime();
    let pool = pool("jobs.define('echo', ({ payload, job }) => [payload, job.name, job.attempt])\n", shared_settings(1, 2));
    let unknown = runtime.block_on(pool.run_for_tests("nothing", "1"));
    assert_eq!(unknown, Err(CallError::UnknownJob("nothing".to_string())));
    let echoed = runtime.block_on(pool.run_for_tests("echo", "{\"n\":1}"));
    assert_eq!(echoed, Ok("[{\"n\":1},\"echo\",1]".to_string()));
}

#[test]
fn a_call_that_waits_is_cut_at_its_limit_and_frees_its_place() {
    let runtime = tokio_runtime();
    // The limits of the calls end when the test says so; the deadline of the engine (one hour) never comes. So only
    // the cut of the pool at the limit can end A, and A waits at its request when the limit ends.
    let pool = pool("", shared_settings(1, 1));
    pool.hold_limits_for_tests();
    let a = spawn_job(&runtime, &pool, "wait-a", HOUR);
    seen(&pool, "wait:a");
    pool.end_limits_for_tests();
    assert_eq!(job_result(&a, "A"), Err(CallError::Timeout(TimeoutOf::Call)));
    let b = spawn_job(&runtime, &pool, "ok", HOUR);
    assert_eq!(job_result(&b, "B"), Ok("\"ok\"".to_string()));
}

#[test]
fn a_dropped_place_run_cuts_its_call() {
    let runtime = tokio_runtime();
    let pool = pool("", shared_settings(1, 1));
    let call = job_call(&pool, "wait-a", HOUR);
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let waiter = pool.clone();
    let task = ferrobase_log::spawn_on(runtime.handle(), async move {
        let place = waiter.place(Class::Job).await;
        if let Some(place) = place {
            tokio::select! {
                _ = place.run(call) => {}
                _ = stopped => {}
            }
        }
    });
    seen(&pool, "wait:a");
    stop.send(()).unwrap();
    let joined = std::sync::mpsc::channel();
    let sender = joined.0;
    ferrobase_log::spawn_on(runtime.handle(), async move {
        let _ = sender.send(task.await.is_ok());
    });
    assert!(within_guard(&joined.1, "the end of the task that dropped its call"));
    wait_for(&pool, |counts| counts.shared_calls == 0);
    let b = spawn_job(&runtime, &pool, "ok", HOUR);
    assert_eq!(job_result(&b, "B"), Ok("\"ok\"".to_string()));
}

/// The job `panic` of the tests of a call put back at the head: it blocks the thread at the gate `g` and then panics.
const PANIC_JOB: &str = "jobs.define('panic', () => { __test.block('g'); __test.panic() })\n";

/// The receiver of the result of a call of `spawn_job` or `spawn_call`.
type CallResult = std::sync::mpsc::Receiver<Option<Result<String, CallError>>>;

/// Makes call A (`wait-a`, of `class`) a call that its thread ends before it starts: X blocks the one shared thread and
/// then panics while A holds another place of the thread, and the caller of `waiting` waits for a place. The test holds
/// A after the drop of its place (`hold_requeue_for_tests`). Returns the results of A and of the waiting call, after
/// the new thread of the slot is in place and A is held.
fn put_back_at_the_head(
    runtime: &tokio::runtime::Runtime,
    pool: &Arc<Pool>,
    class: Class,
    waiting: impl Fn() -> CallResult,
) -> (CallResult, CallResult) {
    pool.hold_requeue_for_tests(true);
    let gate = pool.shared_gate_for_tests(0, "g");
    let x = spawn_job(runtime, pool, "panic", HOUR);
    seen(pool, "block:g");
    let a = spawn_call(runtime, pool, "wait-a", HOUR, class);
    wait_for(pool, |counts| counts.shared_calls == 2);
    let w = waiting();
    wait_for(pool, |counts| counts.waiting_calls == 1);
    gate.send(()).unwrap();
    assert_eq!(job_result(&x, "X"), Err(CallError::Recreated("panic")));
    wait_for_shared(pool, |counts| counts.held_requeues == 1);
    wait_for(pool, |counts| counts.shared_recreations == 1);
    (a, w)
}

/// Races, item 2 (spec 7.5): a call whose thread ended before it started its JS is at the head of its class from the
/// end of its thread on, before the new thread of the slot can start and before its place is freed, also while its own
/// attempt has not yet seen the end. The test holds A's attempt before it handles the end of its events, while X's end
/// restarts the slot. Mutation (the old order: A is counted only when its own attempt returns `NotStarted`) → after
/// the restart A is not counted, W takes the new thread's place, and the counts are not (1, 2).
///
/// A's begin must be in the mailbox of the old thread before X ends it: the place of A comes before its begin, which
/// A's task sends later. A begin after the end finds no thread, and the attempt returns `NotStarted` at once, with no
/// hold of its end (CI on ubuntu-24.04-arm: `held_ends` stayed 0).
#[test]
fn a_call_that_did_not_start_is_at_the_head_when_its_thread_ends() {
    let runtime = tokio_runtime();
    let pool = pool(PANIC_JOB, shared_settings(1, 2));
    pool.hold_ends_for_tests(true);
    let gate = pool.shared_gate_for_tests(0, "g");
    let x = spawn_job(&runtime, &pool, "panic", HOUR);
    seen(&pool, "block:g");
    let a = spawn_job(&runtime, &pool, "wait-a", HOUR);
    wait_for(&pool, |counts| counts.shared_calls == 2);
    wait_for_shared(&pool, |counts| counts.begun_calls == 2);
    let w = spawn_job(&runtime, &pool, "wait-b", HOUR);
    wait_for(&pool, |counts| counts.waiting_calls == 1);
    gate.send(()).unwrap();
    assert_eq!(job_result(&x, "X"), Err(CallError::Recreated("panic")));
    wait_for_shared(&pool, |counts| counts.held_ends == 1);
    wait_for(&pool, |counts| counts.shared_recreations == 1);
    // The new thread is in the slot; A's attempt has not seen its end. A holds its old place and is at the head; W waits.
    let counts = pool.counts();
    assert_eq!((counts.shared_calls, counts.waiting_calls), (1, 2), "{counts:?}");
    pool.hold_ends_for_tests(false);
    seen(&pool, "wait:a");
    pool.open_for_tests("a");
    pool.open_for_tests("b");
    assert_eq!(job_result(&a, "A"), Ok("\"a\"".to_string()));
    assert_eq!(job_result(&w, "W"), Ok("\"b\"".to_string()));
    // Spec 7.5 orders the places: A takes its new place (at the head) before W takes one. It does not order the JS of
    // two calls that both hold places: each caller sends its begin to the thread from its own task, so W's JS can start
    // first (final review of 3a, item 4: the old check read the order of `wait:a` and `wait:b`, and failed 1 in 40).
    let seen = pool.requests_for_tests();
    let grants: Vec<&str> = seen.iter().filter(|text| text.starts_with("place:")).map(String::as_str).collect();
    assert_eq!(grants, ["place:Job", "place:Job", "place:Job:head", "place:Job"], "the grants of X, A, A again and W: {seen:?}");
    let at = |text: &str| seen.iter().position(|request| request == text);
    println!("the JS of A started first: {}", at("wait:a") < at("wait:b"));
}

#[test]
fn a_call_put_back_at_the_head_is_counted_before_its_place_is_freed() {
    let runtime = tokio_runtime();
    let pool = pool(PANIC_JOB, shared_settings(1, 2));
    let (a, w) = put_back_at_the_head(&runtime, &pool, Class::Job, || spawn_job(&runtime, &pool, "wait-b", HOUR));
    // The new thread has two free places, A is held after the drop of its place: W must not take a place before A.
    wait_for(&pool, |counts| counts.shared_calls == 0 && counts.waiting_calls == 2);
    assert_eq!(pool.calls_of_shared_for_tests(), vec![0]);
    pool.hold_requeue_for_tests(false);
    seen(&pool, "wait:a");
    seen(&pool, "wait:b");
    pool.open_for_tests("a");
    pool.open_for_tests("b");
    assert_eq!(job_result(&a, "A"), Ok("\"a\"".to_string()));
    assert_eq!(job_result(&w, "W"), Ok("\"b\"".to_string()));
}

#[test]
fn a_call_at_the_head_goes_first_only_in_its_class() {
    let runtime = tokio_runtime();
    let settings = PoolSettings { after_calls: 1, ..shared_settings(1, 3) };
    let pool = pool(PANIC_JOB, settings);
    // A is an `after` run at the head; W, an `after` run, waits for the one `after` place of the pool.
    let (a, w) = put_back_at_the_head(&runtime, &pool, Class::After, || spawn_call(&runtime, &pool, "wait-b", HOUR, Class::After));
    wait_for(&pool, |counts| counts.shared_calls == 0 && counts.waiting_calls == 2);
    // A job is of another class: the `after` run at the head does not hold it back while places are free.
    let job = spawn_job(&runtime, &pool, "wait-c", HOUR);
    seen(&pool, "wait:c");
    wait_for(&pool, |counts| counts.shared_calls == 1 && counts.waiting_calls == 2);
    pool.hold_requeue_for_tests(false);
    seen(&pool, "wait:a");
    // A took the `after` place; W waits for it.
    wait_for(&pool, |counts| counts.shared_calls == 2 && counts.waiting_calls == 1);
    pool.open_for_tests("a");
    pool.open_for_tests("c");
    assert_eq!(job_result(&a, "A"), Ok("\"a\"".to_string()));
    assert_eq!(job_result(&job, "the job"), Ok("\"c\"".to_string()));
    pool.open_for_tests("b");
    assert_eq!(job_result(&w, "W"), Ok("\"b\"".to_string()));
}

#[test]
fn a_call_put_back_at_the_head_ends_at_its_limit_while_it_waits_for_a_place() {
    let runtime = tokio_runtime();
    let pool = pool(PANIC_JOB, shared_settings(1, 2));
    // The limits end only when the test says so: A is held after the drop of its place when its limit ends.
    pool.hold_limits_for_tests();
    let (a, w) = put_back_at_the_head(&runtime, &pool, Class::Job, || spawn_job(&runtime, &pool, "wait-b", HOUR));
    wait_for(&pool, |counts| counts.waiting_calls == 2);
    pool.end_limits_for_tests();
    assert_eq!(job_result(&a, "A"), Err(CallError::Timeout(TimeoutOf::Call)));
    // A left the head of its class: W takes a place.
    seen(&pool, "wait:b");
    wait_for(&pool, |counts| counts.shared_calls == 1 && counts.waiting_calls == 0);
    assert!(!pool.requests_for_tests().iter().any(|request| request == "wait:a"), "A ran after its limit");
    pool.open_for_tests("b");
    assert_eq!(job_result(&w, "W"), Ok("\"b\"".to_string()));
}

/// G105 (b). The load of job X holds the one shared thread at the gate `load` (a load, not a turn: the watchdog ends no
/// load of a load limit of one hour, but it would end a turn of `SHORT_TURN` that the clock moved past). Job B (limit
/// `LIMIT`, so a wall backstop of `BACKSTOP`) has its place at 0 s and waits in the mailbox of the thread; it starts
/// `MARGIN` before `BACKSTOP`. Its backstop runs from its start: `MARGIN` past its turn limit, which is past `BACKSTOP`
/// from its place, it ends by its turn, not by its limit.
#[test]
fn the_limit_of_a_job_runs_from_its_start_on_its_thread() {
    let runtime = tokio_runtime();
    let timer = TestTimer::new();
    let body = format!(
        "{POOL_PRELUDE}try {{ __test.block('load') }} catch {{}}\n{WAITERS}jobs.define('mark-loop', () => {{ __test.mark('looping'); for (;;) {{}} }})\n"
    );
    let clock: Arc<dyn HookTimer> = timer.clone();
    let settings = PoolSettings {
        turn_limit: SHORT_TURN,
        runtime: RuntimeSettings { load_limit: HOUR, ..RuntimeSettings::default() },
        ..shared_settings(1, 2)
    };
    let pool = Pool::start_with_timer(support::bundle(&body), Arc::new(pool_schema()), settings, clock)
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    // The limits of the pool side end only when the test says so, and it never does: only the engine ends B.
    pool.hold_limits_for_tests();
    let gate = pool.shared_gate_for_tests(0, "load");
    let x = spawn_job(&runtime, &pool, "ok", HOUR);
    seen(&pool, "block:load");
    let b = spawn_job(&runtime, &pool, "mark-loop", LIMIT);
    // The timer moves only after the limits of X and B started, else B's backstop would run from a later time.
    wait_for_shared(&pool, |counts| counts.started_limits == 2);
    // All of B's backstop but `MARGIN` passes while it waits in the mailbox; then B starts.
    timer.advance(BACKSTOP - MARGIN);
    gate.send(()).unwrap();
    assert_eq!(job_result(&x, "X"), Ok("\"ok\"".to_string()));
    seen(&pool, "mark:looping");
    // B's turn has ended, its backstop from its start has not; its backstop from its place has.
    timer.advance(SHORT_TURN + MARGIN);
    assert_eq!(job_result(&b, "B"), Err(CallError::Timeout(TimeoutOf::Turn)));
}

/// G105 (b), the pool side. Job X blocks the one shared thread in a turn (turn limit one hour). Jobs A and B (limit
/// `LIMIT` each, so a wall backstop of `BACKSTOP`) have their places at 0 s and wait in the mailbox; they start `MARGIN`
/// before `BACKSTOP`, so the limit of the pool side of each runs `BACKSTOP` from there. `MARGIN` past the first bound
/// (`BACKSTOP`) the test wakes the held limits and waits until both were checked: neither ends. Then A gets its answer
/// and ends `Ok`. At the start plus `BACKSTOP` a wake ends B by its limit.
#[test]
fn the_limit_of_the_pool_side_of_a_started_job_runs_from_its_start() {
    let runtime = tokio_runtime();
    let timer = TestTimer::new();
    let body = format!("{POOL_PRELUDE}{WAITERS}jobs.define('block', () => {{ __test.block('g'); return 'x' }})\n");
    let clock: Arc<dyn HookTimer> = timer.clone();
    let pool = Pool::start_with_timer(support::bundle(&body), Arc::new(pool_schema()), shared_settings(1, 3), clock)
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    // The limits of the pool side end only at a wake of the test when the clock is past their end.
    pool.hold_limits_for_tests();
    let gate = pool.shared_gate_for_tests(0, "g");
    let x = spawn_job(&runtime, &pool, "block", HOUR);
    seen(&pool, "block:g");
    let a = spawn_job(&runtime, &pool, "wait-a", LIMIT);
    let b = spawn_job(&runtime, &pool, "wait-b", LIMIT);
    // The timer moves only after the limits of X, A and B started.
    wait_for_shared(&pool, |counts| counts.started_limits == 3);
    timer.advance(BACKSTOP - MARGIN);
    gate.send(()).unwrap();
    assert_eq!(job_result(&x, "X"), Ok("\"x\"".to_string()));
    // A and B started before their first bound: each request comes after the start of its call, so after the rearm of its limit.
    seen(&pool, "wait:a");
    seen(&pool, "wait:b");
    timer.advance(MARGIN + MARGIN);
    let woken = pool.shared_counts_for_tests().woken_limits;
    pool.wake_limits_for_tests();
    // The limits of A and B (the only ones held now) read the clock past their first bound; a limit that ends ends its call in that
    // same poll, so A's answer below cannot come before such an end.
    wait_for_shared(&pool, move |counts| counts.woken_limits >= woken + 2);
    pool.open_for_tests("a");
    let a = job_result(&a, "A");
    // The rest of the backstop from the start, which was `MARGIN + MARGIN` ago.
    timer.advance(BACKSTOP - (MARGIN + MARGIN));
    pool.wake_limits_for_tests();
    let b = job_result(&b, "B");
    assert_eq!(
        (a, b),
        (Ok("\"a\"".to_string()), Err(CallError::Timeout(TimeoutOf::Call))),
        "a started job is alive past its first bound and ends at its start plus its backstop"
    );
}

#[test]
fn a_call_put_back_late_gets_its_limit_from_its_start_on_the_new_thread() {
    let runtime = tokio_runtime();
    let timer = TestTimer::new();
    let body = format!("{POOL_PRELUDE}{WAITERS}{PANIC_JOB}");
    let clock: Arc<dyn HookTimer> = timer.clone();
    let pool = Pool::start_with_timer(support::bundle(&body), Arc::new(pool_schema()), shared_settings(1, 2), clock)
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    // The limits end only by the test clock, when the test wakes them: no wall time and no JS turn takes part.
    pool.hold_limits_for_tests();
    let gate = pool.shared_gate_for_tests(0, "g");
    let x = spawn_job(&runtime, &pool, "panic", HOUR);
    seen(&pool, "block:g");
    let a = spawn_job(&runtime, &pool, "wait-a", LIMIT);
    wait_for(&pool, |counts| counts.shared_calls == 2);
    // A's place is counted before A reads the start of its limit: the timer moves only after the limits of X and A
    // started, else A's limit would run from a later time. A waits off the CPU, so its limit is the wall backstop
    // `BACKSTOP` (ruling 14 of g88).
    wait_for_shared(&pool, |counts| counts.started_limits == 2);
    // All of A's backstop but `MARGIN` passes before its thread ends; A is put back and waits at its request on the new
    // thread.
    timer.advance(BACKSTOP - MARGIN);
    gate.send(()).unwrap();
    assert_eq!(job_result(&x, "X"), Err(CallError::Recreated("panic")));
    seen(&pool, "wait:a");
    // A job's backstop runs from its start (G105): `MARGIN` past its end from the first attempt, a wake does not end
    // it. The wait takes both outcomes of the wake, so the assertion says which one came.
    timer.advance(MARGIN + MARGIN);
    pool.wake_limits_for_tests();
    let held = |pool: &Pool| pool.requests_for_tests().iter().any(|request| request == LIMIT_HELD_AFTER_WAKE);
    let waiter = pool.clone();
    wait_for(&pool, move |counts| held(&waiter) || counts.shared_calls == 0);
    assert!(held(&pool), "A ended at its end from the first attempt, not from its start on the new thread");
    // The end is `BACKSTOP` after the start on the new thread, which was `MARGIN + MARGIN` ago.
    timer.advance(BACKSTOP - (MARGIN + MARGIN));
    pool.wake_limits_for_tests();
    assert_eq!(job_result(&a, "A"), Err(CallError::Timeout(TimeoutOf::Call)));
}

#[test]
fn a_call_that_waits_long_for_its_first_place_gets_its_full_limit() {
    let runtime = tokio_runtime();
    let timer = TestTimer::new();
    let body = format!("{POOL_PRELUDE}{WAITERS}jobs.define('mark-loop', () => {{ __test.mark('looping'); for (;;) {{}} }})\n");
    let clock: Arc<dyn HookTimer> = timer.clone();
    // A short turn limit on the test clock: B's turn ends by it only while B's own backstop has not passed.
    let settings = PoolSettings { turn_limit: SHORT_TURN, ..shared_settings(1, 1) };
    let pool = Pool::start_with_timer(support::bundle(&body), Arc::new(pool_schema()), settings, clock)
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    pool.hold_limits_for_tests();
    let a = spawn_job(&runtime, &pool, "wait-a", HOUR);
    // The event "A's first turn ended": a request reaches the pool only after the turn that made it ended
    // (`engine.rs::a_request_reaches_its_caller_after_its_turn_ended`), so the clock below never moves inside a turn of
    // A, and the watchdog cannot find a turn of A past its end (races, item 1).
    seen(&pool, "wait:a");
    let b = spawn_job(&runtime, &pool, "mark-loop", LIMIT);
    wait_for(&pool, |counts| counts.waiting_calls == 1);
    // B waits for its first place longer than its backstop: that wait is not in it.
    timer.advance(BACKSTOP + MARGIN);
    pool.open_for_tests("a");
    assert_eq!(job_result(&a, "A"), Ok("\"a\"".to_string()));
    // B runs its JS, or it ends with none: the wait takes both, so the assertion says which.
    let looping = |pool: &Pool| pool.requests_for_tests().iter().any(|request| request == "mark:looping");
    let waiter = pool.clone();
    wait_for(&pool, move |counts| looping(&waiter) || (counts.shared_calls == 0 && counts.waiting_calls == 0));
    assert!(looping(&pool), "B started: its wait for the first place is not in its limit");
    // B's turn has ended, its backstop from its first attempt has not.
    timer.advance(SHORT_TURN + MARGIN);
    assert_eq!(job_result(&b, "B"), Err(CallError::Timeout(TimeoutOf::Turn)));
}

#[test]
fn the_limit_of_a_call_runs_from_its_first_attempt_across_two_thread_ends() {
    let runtime = tokio_runtime();
    let timer = TestTimer::new();
    let body = format!("{POOL_PRELUDE}{WAITERS}{PANIC_JOB}jobs.define('loop', () => {{ for (;;) {{}} }})\n");
    let clock: Arc<dyn HookTimer> = timer.clone();
    let pool = Pool::start_with_timer(support::bundle(&body), Arc::new(pool_schema()), shared_settings(1, 2), clock)
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    // The limit of the pool (wall time) ends only when the test says so, and it never does: only the deadline of the
    // engine, on the test clock, can end A.
    pool.hold_limits_for_tests();
    pool.hold_requeue_for_tests(true);
    let gate = pool.shared_gate_for_tests(0, "g");
    let x = spawn_job(&runtime, &pool, "panic", HOUR);
    seen(&pool, "block:g");
    let a = spawn_job(&runtime, &pool, "loop", LIMIT);
    wait_for(&pool, |counts| counts.shared_calls == 2);
    gate.send(()).unwrap();
    assert_eq!(job_result(&x, "X"), Err(CallError::Recreated("panic")));
    wait_for_shared(&pool, |counts| counts.held_requeues == 1);
    wait_for(&pool, |counts| counts.shared_recreations == 1);
    // The second thread: an `after` run blocks it (a job at the head holds the other jobs back), then A gets a place
    // behind it, and the thread ends again before it starts A.
    let gate = pool.shared_gate_for_tests(0, "g");
    let y = spawn_call(&runtime, &pool, "panic", HOUR, Class::After);
    pool.wait_for_requests_for_tests("block:g", 2);
    pool.hold_requeue_for_tests(false);
    wait_for(&pool, |counts| counts.shared_calls == 2 && counts.waiting_calls == 0);
    timer.advance(BACKSTOP + MARGIN);
    gate.send(()).unwrap();
    assert_eq!(job_result(&y, "Y"), Err(CallError::Recreated("panic")));
    // On the third thread A comes `MARGIN` after its start bound `BACKSTOP` (the wall backstop of its limit, ruling 14
    // of g88): it never started.
    assert_eq!(job_result(&a, "A"), Err(CallError::Timeout(TimeoutOf::Call)));
    wait_for(&pool, |counts| counts.shared_recreations == 2 && counts.shared_calls == 0);
}

/// Jobs of the test of the ends of a call: `never-wait` awaits a gate that the test never opens; `throw` throws;
/// `never` awaits a promise that nothing resolves.
const ENDS: &str = "jobs.define('never-wait', async () => { await __test.wait('never'); return 1 })
jobs.define('limit-wait', async () => { await __test.wait('limit'); return 1 })
jobs.define('throw', () => { throw new Error('x') })
jobs.define('never', () => new Promise(() => {}))
";

/// The limit of a `limit-wait` call of the stress test: the test moves the held timer past it.
const CHURN_LIMIT: Duration = Duration::from_millis(5);

/// The drops of callers of the churn test: in `place` (no place yet) and in `run`.
#[derive(Default)]
struct DropsSeen {
    in_place: std::sync::atomic::AtomicUsize,
    in_run: std::sync::atomic::AtomicUsize,
}

/// Runs the call `name` of `class` on `runtime`; `outer`, when given, drops the future of the caller when the test
/// sends on it (in `place` or in `run`, as the order of the tasks makes it), and counts where the drop came.
fn churn(
    runtime: &tokio::runtime::Runtime,
    pool: &Arc<Pool>,
    name: &str,
    limit: Duration,
    class: Class,
    outer: Option<(tokio::sync::oneshot::Receiver<()>, Arc<DropsSeen>)>,
) -> tokio::task::JoinHandle<()> {
    let (pool, call) = (pool.clone(), job_call(pool, name, limit));
    let placed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let has_place = placed.clone();
    ferrobase_log::spawn_on(runtime.handle(), async move {
        let work = async move {
            if let Some(place) = pool.place(class).await {
                has_place.store(true, std::sync::atomic::Ordering::SeqCst);
                let _ = place.run(call).await;
            }
        };
        match outer {
            Some((outer, seen)) => {
                tokio::select! {
                    () = work => {}
                    _ = outer => {
                        let at = if placed.load(std::sync::atomic::Ordering::SeqCst) { &seen.in_run } else { &seen.in_place };
                        at.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                }
            }
            None => work.await,
        }
    })
}

/// A stress test of the ends of a call: each end races the others on purpose (a call ended by its own limit, callers
/// dropped in `place` or in `run`, a caller that panics, an aborted task, calls that end by themselves), and the test
/// asserts only what holds for each order: each place and each runtime is free at the end. The pool runs on a held
/// timer: the test fires the drops (a send) and the limits (it moves the timer when each `limit-wait` call waits).
#[test]
fn each_end_of_a_call_frees_its_place_and_its_runtime() {
    let runtime = tokio_runtime();
    let settings = PoolSettings { after_calls: 2, ..shared_settings(1, 4) };
    let (pool, timer) = support::pool_timed(&format!("{WAITERS}{ENDS}"), settings);
    let rounds = 150;
    let drops_seen = Arc::new(DropsSeen::default());
    let mut handles = Vec::new();
    for round in 0..rounds {
        let class = if round % 2 == 0 { Class::After } else { Class::Job };
        let mut drops = Vec::new();
        // Ended by its own limit; dropped by the caller (in `place` or in `run`).
        handles.push(churn(&runtime, &pool, "limit-wait", CHURN_LIMIT, class, None));
        let (drop_caller, dropped) = tokio::sync::oneshot::channel();
        drops.push(drop_caller);
        handles.push(churn(&runtime, &pool, "never-wait", HOUR, class, Some((dropped, drops_seen.clone()))));
        // A caller that panics while its call waits.
        let (panicking, call) = (pool.clone(), job_call(&pool, "never-wait", HOUR));
        let (panic_now, panics) = tokio::sync::oneshot::channel();
        drops.push(panic_now);
        handles.push(ferrobase_log::spawn_on(runtime.handle(), async move {
            if let Some(place) = panicking.place(class).await {
                let run = place.run(call);
                tokio::select! {
                    _ = run => {}
                    _ = panics => {}
                }
                panic!("the caller panics while its call waits");
            }
        }));
        // A task that is aborted.
        let aborted = churn(&runtime, &pool, "never-wait", HOUR, class, None);
        for name in ["ok", "throw", "never"] {
            handles.push(churn(&runtime, &pool, name, HOUR, class, None));
        }
        aborted.abort();
        for drop_caller in drops {
            let _ = drop_caller.send(());
        }
        // The `limit-wait` call of this round ends by its limit, in the race with the other ends of the round: when it
        // waits at its gate its limit started, so the timer moves past it (the wall backstop of the limit, ruling 14 of
        // g88: the call waits off the CPU) and the wake ends it. (The timer moves only here, so no `limit-wait` call ends
        // before its gate.)
        pool.wait_for_requests_for_tests("wait:limit", round + 1);
        timer.advance(ferrobase_js::call_backstop(CHURN_LIMIT));
        pool.wake_limits_for_tests();
    }
    for (index, handle) in handles.into_iter().enumerate() {
        let ended = runtime.block_on(async { tokio::time::timeout(HANG_GUARD, handle).await });
        assert!(ended.is_ok(), "the churn task {index} did not end in {HANG_GUARD:?}: {:?}", pool.counts());
    }
    wait_for(&pool, |counts| counts.shared_calls == 0 && counts.waiting_calls == 0);
    // Each runtime of the engine is free: four calls wait at their gate, and a fifth waits in the pool. The caller of
    // one holder and the caller of the fifth are dropped: each end path of the test (a drop in `run`, a drop in
    // `place`) then happened at least one time, whatever the order of the rounds made.
    let made = pool.requests_for_tests().iter().filter(|text| *text == "wait:never").count();
    let (drop_holder, holder_dropped) = tokio::sync::oneshot::channel();
    let holders: Vec<_> = (0..3).map(|_| churn(&runtime, &pool, "never-wait", HOUR, Class::Job, None)).collect();
    let dropped_holder = churn(&runtime, &pool, "never-wait", HOUR, Class::Job, Some((holder_dropped, drops_seen.clone())));
    pool.wait_for_requests_for_tests("wait:never", made + 4);
    let (drop_fifth, fifth_dropped) = tokio::sync::oneshot::channel();
    let fifth = churn(&runtime, &pool, "never-wait", HOUR, Class::Job, Some((fifth_dropped, drops_seen.clone())));
    wait_for(&pool, |counts| counts.shared_calls == 4 && counts.waiting_calls == 1);
    let _ = drop_fifth.send(());
    let _ = runtime.block_on(fifth);
    let _ = drop_holder.send(());
    let _ = runtime.block_on(dropped_holder);
    for holder in holders {
        holder.abort();
    }
    wait_for(&pool, |counts| counts.shared_calls == 0 && counts.waiting_calls == 0);
    let (in_place, in_run) =
        (drops_seen.in_place.load(std::sync::atomic::Ordering::SeqCst), drops_seen.in_run.load(std::sync::atomic::Ordering::SeqCst));
    assert!(in_place >= 1 && in_run >= 1, "each end path happened: {in_place} drops in place, {in_run} in run");
}
