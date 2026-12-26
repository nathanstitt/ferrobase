//! The call engine of a runtime thread (docs/specs/2026-12-06-js-runtime-3-design.md, sections 7.1 to 7.4; Task 12B):
//! one thread runs many calls, one at a time; on a shared thread each call has its own runtime.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. A test waits on the
//! events of a call, on a gate, or on the lines of a child process; time is a `TestTimer` that only the test moves, or
//! code that never ends. `HANG_GUARD` is a failure path only.
use crate::native_rows;
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::HookKind;
use ferrobase_js::{CallEnd, CallEvent, CallTarget, EngineCounts, EventSink, RuntimeKind, ThreadGone, TimeoutOf};
use support::{
    Driver, Gate, HANG_GUARD, NO_INPUT, Seen, TestFlags, TestTimer, collect_events, done, in_child, job, run_child, shared, start,
    start_counted,
};

/// The import of the bundles of these tests.
const IMPORT: &str = "import { jobs, hooks, log } from 'ferrobase:server'\n";

fn code(body: &str) -> String {
    format!("{IMPORT}{body}")
}

/// The shared kind with the turn limit `turn_limit`.
fn shared_with_turn(turn_limit: Duration) -> RuntimeKind {
    let RuntimeKind::Shared { calls, call_memory_bytes, idle_runtimes, .. } = shared() else { unreachable!() };
    RuntimeKind::Shared { calls, call_memory_bytes, turn_limit, idle_runtimes }
}

fn timeout(of: TimeoutOf) -> CallEnd {
    CallEnd::Timeout(of)
}

#[test]
fn a_write_runtime_keeps_module_state_and_a_shared_thread_gives_each_call_a_new_runtime() {
    let body = code("let count = 0\njobs.define('count', () => ++count)\njobs.define('loads', () => __test.loads())\n");
    let timer = TestTimer::new();
    let write = start(&body, RuntimeKind::Write, timer.clone());
    let mut driver = Driver::new(timer.clone());
    driver.begin(&write, 1, job(0));
    assert_eq!(driver.run(1), done("1"));
    driver.begin(&write, 2, job(0));
    assert_eq!(driver.run(2), done("2"));
    let shared_thread = start(&body, shared(), timer.clone());
    driver.begin(&shared_thread, 3, job(0));
    assert_eq!(driver.run(3), done("1"));
    driver.begin(&shared_thread, 4, job(0));
    assert_eq!(driver.run(4), done("1"));
    // The start, and the loads of the three calls.
    driver.begin(&shared_thread, 5, job(1));
    assert_eq!(driver.run(5), done("4"));
}

/// The bundle of a call `a` that waits at `__test.wait('a')`, and a call `b` that returns at once.
const WAIT_AND_RETURN: &str = "jobs.define('a', async () => { await __test.wait('a'); return 'a' })\njobs.define('b', () => 'b')\n";

#[test]
fn two_calls_on_a_shared_thread_take_turns_at_a_wait() {
    let timer = TestTimer::new();
    let thread = start(&code(WAIT_AND_RETURN), shared(), timer.clone());
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(0));
    driver.started(1);
    let (request, text) = driver.request(1);
    assert_eq!(text, "wait:a");
    driver.begin(&thread, 2, job(1));
    assert_eq!(driver.run(2), done("\"b\""));
    thread.answer(1, request, "null".to_string()).unwrap();
    assert_eq!(driver.ended(1), done("\"a\""));
}

#[test]
fn a_cut_call_runs_no_js_and_makes_no_request_after_the_cut() {
    let body = code("jobs.define('a', async () => { await __test.wait('a'); __test.mark('late') })\njobs.define('b', () => 'b')\n");
    let timer = TestTimer::new();
    let thread = start(&body, shared(), timer.clone());
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(0));
    driver.started(1);
    let (request, _) = driver.request(1);
    thread.cut(1).unwrap();
    assert_eq!(driver.ended(1), timeout(TimeoutOf::Call));
    thread.answer(1, request, "null".to_string()).unwrap();
    driver.begin(&thread, 2, job(1));
    assert_eq!(driver.run(2), done("\"b\""));
    driver.gone(1);
}

/// The event "the turn ended" (races, item 1): a request of a call reaches its caller only after the turn that made it
/// ended, so when the caller has the request, `running()` names no call. A test that moves its clock after it saw a
/// request (`seen`) moves it outside any turn of that call. Mutation: the native `request` sends at once → the request
/// comes before `block:g`, while the turn still runs.
#[test]
fn a_request_reaches_its_caller_after_its_turn_ended() {
    let body = code("jobs.define('w', async () => { const asked = __test.wait('x'); __test.block('g'); await asked; return 'w' })\n");
    for kind in [shared(), RuntimeKind::Write] {
        let timer = TestTimer::new();
        let thread = start(&body, kind, timer.clone());
        let gate = Gate::new(&thread, "g");
        let mut driver = Driver::new(timer);
        driver.begin(&thread, 1, job(0));
        driver.started(1);
        assert_eq!(driver.request(1).1, "block:g", "{kind:?}: the request of the turn came before the turn ended");
        gate.open();
        let (request, text) = driver.request(1);
        assert_eq!(text, "wait:x", "{kind:?}");
        assert_eq!(thread.running(), None, "{kind:?}: the turn of the request still runs");
        thread.answer(1, request, "null".to_string()).unwrap();
        assert_eq!(driver.ended(1), done("\"w\""), "{kind:?}");
    }
}

#[test]
fn work_left_behind_ends_the_call_as_floating_and_is_never_served() {
    let body = code("jobs.define('x', () => { __test.wait('x'); return 'done' })\njobs.define('b', () => 'b')\n");
    for (kind, recreations) in [(shared(), 0), (RuntimeKind::Write, 1)] {
        let events = collect_events();
        let timer = TestTimer::new();
        let thread = start(&body, kind, timer.clone());
        let mut driver = Driver::new(timer);
        driver.begin(&thread, 1, job(0));
        driver.started(1);
        // The request of the promise that the call did not await is never sent: the call ended in its turn (spec 7.3).
        assert_eq!(driver.ended(1), CallEnd::Floating(Box::new(done("\"done\""))), "{kind:?}");
        let floating = events.named("floating_promise");
        assert_eq!(floating.len(), 1, "{kind:?}: {floating:?}");
        assert_eq!(floating[0].level, tracing::Level::WARN);
        assert_eq!(thread.recreations(), recreations, "{kind:?}");
        driver.begin(&thread, 2, job(1));
        assert_eq!(driver.next(2), Some(CallEvent::Started), "{kind:?}");
        assert_eq!(driver.ended(2), done("\"b\""));
        driver.gone(1);
    }
}

#[test]
fn a_loop_ends_at_the_turn_limit_and_fails_only_its_call() {
    let body = code(
        "jobs.define('a', async () => { await __test.wait('a'); for (let i = 0; i < 1e6; i++) {} return 'a' })\n\
         jobs.define('b', () => { __test.block('g'); for (;;) {} })\n",
    );
    let timer = TestTimer::new();
    let thread = start(&body, shared_with_turn(Duration::from_secs(1)), timer.clone());
    let gate = Gate::new(&thread, "g");
    let mut driver = Driver::new(timer.clone());
    driver.begin(&thread, 1, job(0));
    driver.started(1);
    let (request, _) = driver.request(1);
    driver.begin(&thread, 2, job(1));
    driver.started(2);
    assert_eq!(driver.request(2).1, "block:g");
    // The turn of B began before this step: its end is now past.
    timer.advance(Duration::from_secs(2));
    gate.open();
    assert_eq!(driver.ended(2), timeout(TimeoutOf::Turn));
    thread.answer(1, request, "null".to_string()).unwrap();
    assert_eq!(driver.ended(1), done("\"a\""));
    assert_eq!(thread.recreations(), 0);
}

#[test]
fn a_job_that_a_stopped_call_left_never_runs() {
    let body = code(
        "jobs.define('a', () => { Promise.resolve().then(() => __test.mark('late')); (async () => { for (;;) await null })(); \
         __test.block('g'); for (;;) {} })\n\
         jobs.define('b', async () => { await null; await null; return 'b' })\n",
    );
    let timer = TestTimer::new();
    let thread = start(&body, shared_with_turn(Duration::from_secs(1)), timer.clone());
    let gate = Gate::new(&thread, "g");
    let mut driver = Driver::new(timer.clone());
    driver.begin(&thread, 1, job(0));
    driver.started(1);
    assert_eq!(driver.request(1).1, "block:g");
    timer.advance(Duration::from_secs(2));
    gate.open();
    assert_eq!(driver.ended(1), timeout(TimeoutOf::Turn));
    // B's turn would run A's async loop and its `late` request, in a runtime that the calls share.
    driver.begin(&thread, 2, job(1));
    assert_eq!(driver.run(2), done("\"b\""));
    driver.gone(1);
    assert_eq!(thread.kept(), 0);
}

#[test]
fn a_deadline_that_passes_while_another_call_runs_does_not_stop_that_call() {
    let body = code(
        "jobs.define('a', async () => { await __test.wait('a'); return 'a' })\n\
         jobs.define('b', () => { __test.block('g'); for (let i = 0; i < 1e6; i++) {} return 'ran' })\n",
    );
    let timer = TestTimer::new();
    let thread = start(&body, shared(), timer.clone());
    let gate = Gate::new(&thread, "g");
    let mut driver = Driver::new(timer.clone());
    let a_deadline = driver.after(Duration::from_secs(1));
    driver.begin_with(&thread, 1, None, job(0), "{}", a_deadline);
    driver.started(1);
    driver.request(1);
    driver.begin(&thread, 2, job(1));
    driver.started(2);
    assert_eq!(driver.request(2).1, "block:g");
    timer.advance(Duration::from_secs(2));
    gate.open();
    assert_eq!(driver.ended(2), done("\"ran\""));
    thread.cut(1).unwrap();
    assert_eq!(driver.ended(1), timeout(TimeoutOf::Call));
}

/// G105 (a): a shared call whose deadline passed before its begin reached the thread ends `timeout` with no `Started`
/// and loads no runtime: no JS of it runs, and the watchdog never sees a turn of it.
#[test]
fn a_shared_call_whose_deadline_is_past_ends_timeout_with_no_start_and_no_load() {
    let timer = TestTimer::held();
    let thread = start(&code("jobs.define('a', () => { __test.mark('ran'); return 'a' })\n"), shared(), timer.clone());
    let mut driver = Driver::new(timer.clone());
    let deadline = driver.after(Duration::from_secs(1));
    timer.advance(Duration::from_secs(2));
    let loads = thread.loads_for_tests();
    driver.begin_with(&thread, 1, None, job(0), NO_INPUT, deadline);
    let first = driver.next(1);
    assert_eq!(
        (first, thread.loads_for_tests()),
        (Some(CallEvent::Ended(timeout(TimeoutOf::Call))), loads),
        "the first event of the call is its end, and no load ran; seen: {:?}",
        driver.seen()
    );
}

/// The bundle of the late-answer tests: `a` marks its runtime, awaits one request and then a second one; `b` gives the
/// mark of its runtime, or `fresh` in a new runtime.
const LATE_ANSWER: &str =
    "jobs.define('a', async () => { globalThis.used = 'old'; await __test.wait('a'); await __test.wait('late'); return 'a' })
jobs.define('b', () => globalThis.used ?? 'fresh')
";

/// G105 (a): an answer that reaches a shared call after its deadline ends the call `timeout` with no turn: the JS after
/// the `await` does not run, so its second request never comes. The runtime of the call is dropped, not kept aside (the
/// resolve function of the answer goes before the end), so the one place of the thread is free again; the next call on
/// it gets a new runtime, not the timed-out one, although the thread keeps one idle runtime.
#[test]
fn a_turn_whose_deadline_is_past_ends_with_no_js() {
    let RuntimeKind::Shared { call_memory_bytes, turn_limit, .. } = shared() else { unreachable!() };
    let kind = RuntimeKind::Shared { calls: 1, call_memory_bytes, turn_limit, idle_runtimes: 1 };
    let timer = TestTimer::held();
    let thread = start(&code(LATE_ANSWER), kind, timer.clone());
    let mut driver = Driver::new(timer.clone());
    let deadline = driver.after(Duration::from_secs(1));
    driver.begin_with(&thread, 1, None, job(0), NO_INPUT, deadline);
    driver.started(1);
    let (request, text) = driver.request(1);
    assert_eq!(text, "wait:a");
    timer.advance(Duration::from_secs(2));
    thread.answer(1, request, "null".to_string()).unwrap();
    // `Ended` goes out after the release of the runtime, so the kept count is final here.
    assert_eq!(
        (driver.next(1), thread.kept()),
        (Some(CallEvent::Ended(timeout(TimeoutOf::Call))), 0),
        "the call ends with no turn after its deadline, and its runtime is not kept aside; seen: {:?}",
        driver.seen()
    );
    driver.begin(&thread, 2, job(1));
    assert_eq!(driver.run(2), done("\"fresh\""), "the one place is free again, and the next call gets a new runtime");
}

/// G105 (a), the write path: an answer that reaches a call of a write runtime after its deadline ends the call
/// `timeout` with no turn. The runtime is made again, and the old one is dropped, not kept aside: the resolve function
/// of the answer goes before the end. The next call runs on the new runtime.
#[test]
fn a_late_answer_on_a_write_runtime_keeps_no_runtime_aside() {
    let timer = TestTimer::held();
    let thread = start(&code(LATE_ANSWER), RuntimeKind::Write, timer.clone());
    let mut driver = Driver::new(timer.clone());
    let deadline = driver.after(Duration::from_secs(1));
    driver.begin_with(&thread, 1, None, job(0), NO_INPUT, deadline);
    driver.started(1);
    let (request, text) = driver.request(1);
    assert_eq!(text, "wait:a");
    timer.advance(Duration::from_secs(2));
    thread.answer(1, request, "null".to_string()).unwrap();
    assert_eq!(
        (driver.next(1), thread.kept()),
        (Some(CallEvent::Ended(timeout(TimeoutOf::Call))), 0),
        "the call ends with no turn after its deadline, and the old runtime is not kept aside; seen: {:?}",
        driver.seen()
    );
    driver.begin(&thread, 2, job(1));
    assert_eq!(driver.run(2), done("\"fresh\""), "the next call runs on the new runtime");
}

/// The memory limit of a call runtime ends only its call. A call that does not catch the error ends `OutOfMemory`,
/// for the two forms of the thrown value. A call that catches it can end with its own result, when QuickJS threw the
/// catchable `null` form (facts file, section 13.5; the owner, 2026-12-09): the test does not assert that result; it
/// asserts that the runtime of the call is dropped at its end (not kept, and its place is free again).
#[test]
fn the_memory_limit_ends_only_its_call() {
    let body = code(
        "jobs.define('a', async () => { globalThis.held = 'a'.repeat(8 << 20); await __test.wait('a'); return held.length + 'b'.repeat(4 << 20).length })\n\
         jobs.define('b', () => { const a = []; for (;;) a.push({ i: a.length }) })\n\
         jobs.define('catches', () => { try { const a = []; for (;;) a.push('x'.repeat(1 << 16) + a.length) } catch (e) { return 'caught' } })\n\
         jobs.define('c', () => { throw null })\n",
    );
    let events = collect_events();
    let RuntimeKind::Shared { call_memory_bytes, turn_limit, idle_runtimes, .. } = shared() else { unreachable!() };
    // Two places: A holds one, so each later call starts only when the runtime of the call before it was dropped.
    let kind = RuntimeKind::Shared { calls: 2, call_memory_bytes, turn_limit, idle_runtimes };
    let timer = TestTimer::new();
    let thread = start(&body, kind, timer.clone());
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(0));
    driver.started(1);
    let (request, _) = driver.request(1);
    driver.begin(&thread, 2, job(1));
    assert_eq!(driver.run(2), CallEnd::OutOfMemory);
    driver.begin(&thread, 3, job(2));
    let caught = driver.run(3);
    assert!(matches!(caught, CallEnd::OutOfMemory) || caught == done("\"caught\""), "{caught:?}");
    println!("the call that catches the limit ended with {caught:?}");
    assert_eq!(thread.kept(), 0, "the runtime of the call that caught the limit was kept");
    driver.begin(&thread, 4, job(3));
    assert_eq!(driver.run(4), CallEnd::OutOfMemory);
    thread.answer(1, request, "null".to_string()).unwrap();
    assert_eq!(driver.ended(1), done("12582912"));
    assert_eq!(thread.recreations(), 0);
    assert!(events.named("runtime_recreated").is_empty(), "{:?}", events.named("runtime_recreated"));
    assert_eq!(thread.kept(), 0);
}

/// Final review of 3a, item 3 (the part-1 ruling): the texts of the requests that JS queues to Rust count against the
/// memory limit of the call (16 MiB) until their answers. A call that queues 100 texts of 4 MiB in one turn (the
/// review's probe) ends `OutOfMemory`, and Rust holds at most the limit of its texts: the caller gets fewer than 16 MiB
/// of requests. The second call sends the same requests one at a time, each answered before the next: it ends `done`.
/// Mutation: no count of the request texts → the caller gets 100 requests (400 MiB), and the call waits for answers.
#[test]
fn request_texts_that_queue_count_against_the_memory_limit_of_the_call() {
    let body = code(
        "jobs.define('flood', async () => {\n\
           const s = 'x'.repeat(4 << 20)\n\
           const all = []\n\
           for (let i = 0; i < 100; i++) all.push(__test.wait(s))\n\
           await Promise.all(all)\n\
         })\n\
         jobs.define('steady', async () => {\n\
           const s = 'x'.repeat(4 << 20)\n\
           for (let i = 0; i < 8; i++) await __test.wait(s)\n\
           return 'steady'\n\
         })\n",
    );
    let RuntimeKind::Shared { call_memory_bytes, .. } = shared() else { unreachable!() };
    let timer = TestTimer::new();
    let thread = start(&body, shared(), timer.clone());
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(0));
    driver.started(1);
    let mut held = 0usize;
    let end = loop {
        match driver.next(1) {
            Some(CallEvent::Request { text, .. }) => held += text.len(),
            Some(CallEvent::Ended(end)) => break end,
            other => panic!("unexpected {other:?} after {held} bytes of requests"),
        }
    };
    assert_eq!(end, CallEnd::OutOfMemory);
    assert!(held <= call_memory_bytes, "Rust got {held} bytes of requests of one call; the limit is {call_memory_bytes}");
    driver.begin(&thread, 2, job(1));
    driver.started(2);
    for _ in 0..8 {
        let (request, text) = driver.request(2);
        assert_eq!(text.len(), (4 << 20) + "wait:".len());
        thread.answer(2, request, "null".to_string()).unwrap();
    }
    assert_eq!(driver.ended(2), done("\"steady\""));
}

#[test]
fn a_call_that_can_never_end_fails_at_once_while_another_call_waits() {
    let body = code(
        "jobs.define('a', async () => { await __test.wait('a'); return 'a' })\njobs.define('b', async () => { await new Promise(() => {}) })\n",
    );
    let timer = TestTimer::new();
    let thread = start(&body, shared(), timer.clone());
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(0));
    driver.started(1);
    let (request, _) = driver.request(1);
    driver.begin(&thread, 2, job(1));
    assert_eq!(driver.run(2), CallEnd::NeverEnds);
    thread.answer(1, request, "null".to_string()).unwrap();
    assert_eq!(driver.ended(1), done("\"a\""));
}

#[test]
fn the_log_budget_is_for_each_call() {
    // Each field of a log call is cut to 8 KiB: 50 calls of three fields are 1.2 MiB, past the budget of 1 MiB.
    let body = code(
        "jobs.define('a', () => { const big = 'x'.repeat(64 << 10); for (let i = 0; i < 50; i++) log.info(big, big, big); log.info('a', 'after the budget') })\n\
         jobs.define('b', () => { log.info('b', 'the line of b') })\n",
    );
    let events = collect_events();
    let timer = TestTimer::new();
    let thread = start(&body, RuntimeKind::Write, timer.clone());
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(0));
    assert_eq!(driver.run(1), done("null"));
    let spent = events.named("log_budget_spent");
    assert_eq!(spent.len(), 1, "{spent:?}");
    assert_eq!(spent[0].level, tracing::Level::WARN);
    let after = events.all().into_iter().filter(|event| event.message == "after the budget").count();
    assert_eq!(after, 0, "a log call after the budget was spent was not dropped");
    driver.begin(&thread, 2, job(1));
    assert_eq!(driver.run(2), done("null"));
    let line_of_b =
        events.all().into_iter().filter(|event| event.target == "ferrobase::server_code" && event.message == "the line of b").count();
    assert_eq!(line_of_b, 1);
}

#[test]
fn a_load_of_a_call_runtime_that_throws_fails_only_its_call() {
    let body = code("if (__test.loads() === 3) throw new Error('third load')\njobs.define('j', () => 'ok')\n");
    let events = collect_events();
    let timer = TestTimer::new();
    let thread = start(&body, shared(), timer.clone());
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(0));
    assert_eq!(driver.run(1), done("\"ok\""));
    driver.begin(&thread, 2, job(0));
    let failed = driver.run(2);
    assert!(matches!(&failed, CallEnd::LoadFailed(reason) if reason.contains("third load")), "{failed:?}");
    let warned = events.named("call_load_failed");
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert_eq!(warned[0].level, tracing::Level::WARN);
    driver.begin(&thread, 3, job(0));
    assert_eq!(driver.run(3), done("\"ok\""));
    assert_eq!(thread.recreations(), 0);
    assert_eq!(thread.kept(), 0);
}

/// A map of `server/notes.js` that maps the start of each of its first 3 lines to the same line of `server/load.ts` (a
/// map may not name a line that its bundle does not have: the bundles of these tests have 3 lines and a line feed).
const LINE_MAP: &str = r#"{"version":3,"sources":["server/load.ts"],"names":[],"mappings":"AAAA;AACA;AACA"}"#;

/// Starts a runtime thread of `kind` for `code` with the source map `LINE_MAP`.
fn start_mapped(code: &str, kind: RuntimeKind, timer: Arc<TestTimer>) -> ferrobase_js::RuntimeThread {
    let bundle =
        ferrobase_js::Bundle::single(ferrobase_data::PackageName::parse("notes").unwrap(), code, Some(LINE_MAP.to_string()), "engine-test");
    match ferrobase_js::RuntimeThread::start_kind(&bundle, &ferrobase_js::RuntimeSettings::default(), kind, timer) {
        Ok((thread, _)) => thread,
        Err(error) => panic!("the runtime thread did not start: {error}"),
    }
}

/// The field `stack` of the one event `name`: present, mapped to `server/load.ts:<line>:`, with no bundle position.
fn mapped_stack_of(events: &support::Events, name: &str, line: usize) {
    let named = events.named(name);
    assert_eq!(named.len(), 1, "{named:?}");
    let stack = named[0].field("stack").unwrap_or_else(|| panic!("{name} has no field stack: {:?}", named[0]));
    assert!(stack.contains(&format!("server/load.ts:{line}:")), "{stack}");
    assert!(!stack.contains("server/notes.js"), "{stack}");
}

/// Task 5 follow-up (a ruling): the engine's `call_load_failed` event carries the stack of the throw, mapped through
/// the source map of the bundle. Mutation: log the event with no `stack` field, or with the stack not mapped.
#[test]
fn the_call_load_failed_event_has_the_mapped_stack() {
    let body = code("if (__test.loads() === 2) throw new Error('second load')\njobs.define('j', () => 'ok')\n");
    let events = collect_events();
    let timer = TestTimer::new();
    let thread = start_mapped(&body, shared(), timer.clone());
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(0));
    assert!(matches!(driver.run(1), CallEnd::LoadFailed(_)));
    mapped_stack_of(&events, "call_load_failed", 2);
}

/// As above, for the event `runtime_load_failed` of a write runtime that is made again (here after a floating
/// promise) and whose new load throws.
#[test]
fn the_runtime_load_failed_event_has_the_mapped_stack() {
    let body =
        code("if (__test.loads() === 2) throw new Error('second load')\njobs.define('x', () => { __test.wait('x'); return 'done' })\n");
    let events = collect_events();
    let timer = TestTimer::new();
    let thread = start_mapped(&body, RuntimeKind::Write, timer.clone());
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(0));
    driver.started(1);
    assert!(matches!(driver.ended(1), CallEnd::Floating(_)));
    // The second load (at the end of call 1) throws; the next call loads again (the third load) and runs. Its end comes
    // after the event of the second load, on the one thread.
    driver.begin(&thread, 2, job(0));
    driver.started(2);
    assert!(matches!(driver.ended(2), CallEnd::Floating(_)));
    mapped_stack_of(&events, "runtime_load_failed", 2);
}

#[test]
fn a_call_runtime_whose_table_differs_fails_its_call() {
    let body = code("jobs.define('j' + __test.loads(), () => {})\n");
    let events = collect_events();
    let timer = TestTimer::new();
    let thread = start(&body, shared(), timer.clone());
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(0));
    assert_eq!(driver.run(1), CallEnd::LoadFailed("registration_differs".to_string()));
    let differs = events.named("registration_differs");
    assert_eq!(differs.len(), 1, "{differs:?}");
    assert_eq!(differs[0].level, tracing::Level::ERROR);
}

#[test]
fn an_idle_runtime_is_used_again_only_after_a_clean_end() {
    let body = code(
        "let count = 0\njobs.define('count', () => [++count, __test.loads()])\njobs.define('wait', async () => { await __test.wait('w') })\n",
    );
    let RuntimeKind::Shared { calls, call_memory_bytes, turn_limit, .. } = shared() else { unreachable!() };
    let kind = RuntimeKind::Shared { calls, call_memory_bytes, turn_limit, idle_runtimes: 1 };
    let timer = TestTimer::new();
    let thread = start(&body, kind, timer.clone());
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(0));
    assert_eq!(driver.run(1), done("[1,2]"));
    driver.begin(&thread, 2, job(0));
    assert_eq!(driver.run(2), done("[2,2]"));
    driver.begin(&thread, 3, job(1));
    driver.started(3);
    driver.request(3);
    thread.cut(3).unwrap();
    assert_eq!(driver.ended(3), timeout(TimeoutOf::Call));
    driver.begin(&thread, 4, job(0));
    assert_eq!(driver.run(4), done("[1,3]"));
}

#[test]
fn a_nested_call_on_a_write_runtime_runs_while_its_parent_waits() {
    let body = code(
        "hooks.before('notes/notes', 'create', async () => { await __test.wait('w') })\n\
         hooks.before('notes/notes', 'update', ({ record }) => { record.title = 'b' })\n\
         hooks.before('notes/notes', 'delete', async () => { await __test.wait('b') })\n",
    );
    let hook = |index| CallTarget::Hook { kind: HookKind::Before, index };
    let input = "{\"record\":{\"id\":\"r\"}}";
    let timer = TestTimer::new();
    let thread = start(&body, RuntimeKind::Write, timer.clone());
    let mut driver = Driver::new(timer);
    let far = driver.far();
    driver.begin_with(&thread, 1, None, hook(0), input, far);
    driver.started(1);
    let (request, _) = driver.request(1);
    driver.begin_with(&thread, 2, Some(1), hook(1), input, far);
    // The answer of a before hook holds only the fields that the hook changed.
    let patch = |set: &str| Some(format!("{{\"set\":{set},\"removed\":[]}}"));
    assert_eq!(driver.run(2), CallEnd::Done { result: "null".to_string(), record: patch("{\"title\":\"b\"}") });
    thread.answer(1, request, "null".to_string()).unwrap();
    assert_eq!(driver.ended(1), CallEnd::Done { result: "null".to_string(), record: patch("{}") });
    // A cut of the nested call while its parent waits ends the parent too, and the runtime is made again (Task 12
    // fix round 1, a ruling of spec 7.3): the lost wake-up of facts section 7, item 9, cannot occur, as the parent
    // does not wait.
    driver.begin_with(&thread, 3, None, hook(0), input, far);
    driver.started(3);
    let (request, _) = driver.request(3);
    driver.begin_with(&thread, 4, Some(3), hook(2), input, far);
    driver.started(4);
    driver.request(4);
    thread.cut(4).unwrap();
    assert_eq!(driver.ended(4), timeout(TimeoutOf::Call));
    assert_eq!(driver.ended(3), timeout(TimeoutOf::Call));
    assert!(thread.answer(3, request, "null".to_string()).is_ok());
    driver.gone(3);
    assert_eq!(thread.recreations(), 1);
}

/// Task 12 fix round 1, finding 2. On a write runtime a nested call that waits can hang a reaction on a promise of
/// module state; when the nested call is cut (or can never end), that reaction would run later in its parent's turn,
/// filed under the parent. The engine ends each call of the runtime and makes it again (spec 7.3).
#[test]
fn a_nested_call_that_is_cut_or_never_ends_ends_its_parent() {
    let body = code(
        "let open\n\
         hooks.before('notes/notes', 'create', async () => { globalThis.gate = new Promise((r) => { open = r }); await __test.wait('a1'); open(); await __test.wait('a2') })\n\
         jobs.define('cut', async () => { globalThis.gate.then(() => __test.wait('late of b')); await __test.wait('b') })\n\
         jobs.define('never', async () => { await globalThis.gate; await __test.wait('late of b') })\n",
    );
    for (index, cut) in [(1, true), (2, false)] {
        let timer = TestTimer::new();
        let thread = start(&body, RuntimeKind::Write, timer.clone());
        let mut driver = Driver::new(timer.clone());
        let far = driver.far();
        driver.begin_with(&thread, 1, None, CallTarget::Hook { kind: HookKind::Before, index: 0 }, "{\"record\":{}}", far);
        driver.started(1);
        let (a1, _) = driver.request(1);
        driver.begin_with(&thread, 2, Some(1), job(index), "{}", far);
        driver.started(2);
        if cut {
            assert_eq!(driver.request(2).1, "wait:b");
            thread.cut(2).unwrap();
            assert_eq!(driver.ended(2), timeout(TimeoutOf::Call));
        } else {
            assert_eq!(driver.ended(2), CallEnd::NeverEnds);
        }
        assert_eq!(driver.next(1), Some(CallEvent::Ended(timeout(TimeoutOf::Call))), "cut {cut}: the parent did not end");
        assert!(thread.answer(1, a1, "null".to_string()).is_ok());
        driver.gone(1);
        assert_eq!(thread.recreations(), 1, "cut {cut}");
    }
}

/// Task 12 fix round 1, finding 4. An out-of-memory error in a promise reaction rejects a promise that nothing
/// handles; the call ends `OutOfMemory`, not with its own result. Each reaction keeps an object: a chain that keeps
/// nothing is garbage that the collector frees, and it reaches the limit only when the collector runs late (on macOS
/// it ran for minutes after Task 13 made the module larger).
#[test]
fn an_out_of_memory_error_in_a_promise_reaction_ends_the_call() {
    let body = code(
        "jobs.define('chain', () => { const held = []; const again = () => { held.push({ i: held.length }); return Promise.resolve().then(again) }; again(); return 1 })\n",
    );
    let timer = TestTimer::new();
    let thread = start(&body, shared(), timer.clone());
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(0));
    assert_eq!(driver.run(1), CallEnd::OutOfMemory);
}

#[test]
fn a_drop_stops_a_running_call_before_the_join() {
    let counts = EngineCounts::new();
    let body = code("jobs.define('spin', () => { __test.mark('spin'); for (;;) {} })\n");
    let timer = TestTimer::new();
    let thread = start_counted(&body, RuntimeKind::Write, timer.clone(), counts.clone());
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(0));
    driver.started(1);
    assert_eq!(driver.request(1).1, "mark:spin");
    let ended = thread.ended_for_tests().unwrap();
    drop(thread);
    assert_eq!(ended.recv_timeout(HANG_GUARD), Err(std::sync::mpsc::RecvTimeoutError::Disconnected));
    driver.gone(1);
    assert_eq!(counts.abandoned(), 0);
}

#[test]
fn a_thread_that_ended_on_a_panic_disconnects_each_call() {
    let body = code("jobs.define('a', async () => { await __test.wait('a') })\njobs.define('b', () => { __test.panic() })\n");
    let timer = TestTimer::new();
    let thread = start(&body, shared(), timer.clone());
    let mut driver = Driver::new(timer.clone());
    driver.begin(&thread, 1, job(0));
    driver.started(1);
    driver.request(1);
    driver.begin(&thread, 2, job(1));
    driver.started(2);
    assert_eq!(driver.ended(2), CallEnd::Recreated("panic"));
    assert_eq!(driver.ended(1), CallEnd::Recreated("panic"));
    driver.gone(1);
    driver.gone(2);
    let call = driver.call(3, None, job(0), "{}", driver.far());
    assert_eq!(thread.begin(call), Err(ThreadGone));
    // A write runtime: a panic in a host function while a call waits.
    let thread = start(&body, RuntimeKind::Write, timer.clone());
    driver.begin(&thread, 4, job(0));
    driver.started(4);
    driver.request(4);
    assert!(thread.panic_in_host_for_tests().is_err());
    assert_eq!(driver.next(4), Some(CallEvent::Ended(CallEnd::Recreated("panic"))));
    driver.gone(4);
}

#[test]
fn a_call_above_the_places_of_its_thread_waits() {
    let body = code("jobs.define('w', async () => { await __test.wait('w'); return 'w' })\njobs.define('c', () => 'c')\n");
    let RuntimeKind::Shared { call_memory_bytes, turn_limit, idle_runtimes, .. } = shared() else { unreachable!() };
    let kind = RuntimeKind::Shared { calls: 2, call_memory_bytes, turn_limit, idle_runtimes };
    let timer = TestTimer::new();
    let thread = start(&body, kind, timer.clone());
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(0));
    driver.started(1);
    let (a_request, _) = driver.request(1);
    driver.begin(&thread, 2, job(0));
    driver.started(2);
    let (b_request, _) = driver.request(2);
    driver.begin(&thread, 3, job(1));
    // A mark of the order: the cut of a call that waits for a place ends it, after the begin of C was served.
    driver.begin(&thread, 4, job(1));
    thread.cut(4).unwrap();
    assert_eq!(driver.next(4), Some(CallEvent::Ended(timeout(TimeoutOf::Call))));
    assert_eq!(driver.try_next(3), None, "C started while the two places of the thread were taken");
    thread.answer(1, a_request, "null".to_string()).unwrap();
    assert_eq!(driver.ended(1), done("\"w\""));
    assert_eq!(driver.run(3), done("\"c\""));
    let a_ended = driver.position(1, &Seen::Event(CallEvent::Ended(done("\"w\"")))).unwrap();
    let c_started = driver.position(3, &Seen::Event(CallEvent::Started)).unwrap();
    assert!(a_ended < c_started, "{:?}", driver.seen());
    // A ended and B waits: one place is free.
    driver.begin(&thread, 5, job(1));
    driver.started(5);
    assert_eq!(driver.ended(5), done("\"c\""));
    // Two calls wait: a call above the places that is cut ends with no `Started`.
    driver.begin(&thread, 6, job(0));
    driver.started(6);
    driver.request(6);
    driver.begin(&thread, 7, job(1));
    thread.cut(7).unwrap();
    assert_eq!(driver.next(7), Some(CallEvent::Ended(timeout(TimeoutOf::Call))));
    thread.answer(2, b_request, "null".to_string()).unwrap();
    assert_eq!(driver.ended(2), done("\"w\""));
}

#[test]
fn the_events_of_a_call_go_to_a_tokio_channel_and_a_caller_that_is_gone_blocks_nothing() {
    let body = code("jobs.define('b', () => 'b')\n");
    let RuntimeKind::Shared { call_memory_bytes, turn_limit, idle_runtimes, .. } = shared() else { unreachable!() };
    // One place: a call that kept its runtime would make the next call wait.
    let kind = RuntimeKind::Shared { calls: 1, call_memory_bytes, turn_limit, idle_runtimes };
    let timer = TestTimer::new();
    let thread = start(&body, kind, timer.clone());
    let mut driver = Driver::new(timer);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
    let next = |receiver: &mut tokio::sync::mpsc::UnboundedReceiver<CallEvent>| {
        runtime.block_on(async { tokio::time::timeout(HANG_GUARD, receiver.recv()).await }).expect("no event of the call came")
    };
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut call = driver.call(1, None, job(0), NO_INPUT, driver.far());
    call.events = EventSink::Tokio(sender);
    thread.begin(call).unwrap();
    assert_eq!(next(&mut receiver), Some(CallEvent::Started));
    assert_eq!(next(&mut receiver), Some(CallEvent::Ended(done("\"b\""))));
    assert_eq!(next(&mut receiver), None, "the channel of a call that ended disconnects");
    // The receivers of calls 2 (tokio) and 3 (std) are dropped before their begin: the caller is gone.
    let (gone_tokio, dropped) = tokio::sync::mpsc::unbounded_channel();
    drop(dropped);
    let mut call = driver.call(2, None, job(0), NO_INPUT, driver.far());
    call.events = EventSink::Tokio(gone_tokio);
    thread.begin(call).unwrap();
    let (gone_std, dropped) = std::sync::mpsc::channel();
    drop(dropped);
    let mut call = driver.call(3, None, job(0), NO_INPUT, driver.far());
    call.events = EventSink::Std(gone_std);
    thread.begin(call).unwrap();
    // Calls 2 and 3 ended and freed the one place, and the thread lives.
    driver.begin(&thread, 4, job(0));
    assert_eq!(driver.run(4), done("\"b\""));
}

#[test]
fn a_job_that_throws_does_not_end_the_turn() {
    let body = code(
        "jobs.define('m', async () => { queueMicrotask(() => { throw new Error('micro') }); await null; __test.mark('second'); await __test.wait('w') })\n\
         jobs.define('b', () => 'b')\n",
    );
    for kind in [RuntimeKind::Write, shared()] {
        let timer = TestTimer::new();
        let thread = start(&body, kind, timer.clone());
        let mut driver = Driver::new(timer);
        driver.begin(&thread, 1, job(0));
        driver.started(1);
        // The mark after the throw is the proof that the throw did not end the turn. The call ends with the error of
        // the job at the end of that turn, so its request `wait:w` of the same turn is never sent (spec 7.3).
        assert_eq!(driver.request(1).1, "mark:second", "{kind:?}");
        match driver.ended(1) {
            CallEnd::Thrown { message, .. } => assert!(message.contains("micro"), "{kind:?}: {message}"),
            other => panic!("{kind:?}: {other:?}"),
        }
        driver.begin(&thread, 2, job(1));
        assert_eq!(driver.run(2), done("\"b\""), "{kind:?}");
        driver.gone(1);
    }
}

#[test]
fn a_native_loop_on_a_shared_thread_loses_each_runtime_of_the_thread() {
    const NAME: &str = "a_native_loop_on_a_shared_thread_loses_each_runtime_of_the_thread";
    let row = native_rows::NOT_QUICK.iter().find(|(_, class)| *class == "abandoned").map(|(row, _)| *row);
    let Some(row) = row else { panic!("the table of native loops has no abandoned row") };
    if in_child(NAME) {
        let Some(loop_code) = native_rows::code_of(row) else { panic!("no code for the row {row}") };
        let body = code(&format!(
            "jobs.define('a', async () => {{ await __test.wait('a') }})\njobs.define('b', () => {{ __test.mark('loop')\n{loop_code}}})\n"
        ));
        // The turn limit does not come on the held timer: the drop of the thread while B runs is what abandons it.
        let timer = TestTimer::held();
        let counts = EngineCounts::new();
        let thread = start_counted(&body, shared_with_turn(Duration::from_millis(30)), timer.clone(), counts.clone());
        let mut driver = Driver::new(timer);
        driver.begin(&thread, 1, job(0));
        driver.started(1);
        driver.request(1);
        let turns = Arc::new(tokio::sync::Notify::new());
        thread.on_turn(turns.clone());
        driver.begin(&thread, 2, job(1));
        driver.started(2);
        assert_eq!(driver.request(2).1, "mark:loop");
        let waiter = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        while thread.running().map(|(call, _)| call) != Some(2) {
            let woken = waiter.block_on(async { tokio::time::timeout(HANG_GUARD, turns.notified()).await });
            assert!(woken.is_ok(), "no turn started");
        }
        println!("running B");
        drop(thread);
        println!("abandoned {}", counts.abandoned());
        if driver.next(1).is_none() {
            println!("A gone");
        }
        if driver.next(2).is_none() {
            println!("B gone");
        }
        return;
    }
    println!("the row: {row}");
    let child = run_child(support::CHILD_CASE, module_path!(), NAME);
    let report = format!("status {:?}\n{}\n{}", child.status, child.stdout, child.stderr);
    assert!(child.status.success(), "{report}");
    for line in ["running B", "abandoned 1", "A gone", "B gone"] {
        assert!(child.printed(line), "no line {line:?}: {report}");
    }
}

/// K1 of plan 9-0 (ruling 6): the counts of one start never meet the counts of another. A thread that the host abandons
/// under the counts A adds 1 to A; the counts B of a thread that ran and ended in the same process stay at 0. The case
/// runs in a child process: the abandoned thread keeps one core busy until its process ends.
#[test]
fn two_counts_do_not_meet() {
    const NAME: &str = "two_counts_do_not_meet";
    let row = native_rows::NOT_QUICK.iter().find(|(_, class)| *class == "abandoned").map(|(row, _)| *row);
    let Some(row) = row else { panic!("the table of native loops has no abandoned row") };
    if in_child(NAME) {
        let Some(loop_code) = native_rows::code_of(row) else { panic!("no code for the row {row}") };
        let (a, b) = (EngineCounts::new(), EngineCounts::new());
        // B: a thread that runs a call and ends in order.
        let body_b = code("jobs.define('b', () => 'b')\n");
        let timer_b = TestTimer::new();
        let thread_b = start_counted(&body_b, RuntimeKind::Write, timer_b.clone(), b.clone());
        let mut driver_b = Driver::new(timer_b);
        driver_b.begin(&thread_b, 1, job(0));
        if driver_b.run(1) == done("\"b\"") {
            println!("B done");
        }
        drop(thread_b);
        // A: a thread in a native loop at its drop, which the host abandons.
        let body_a = code(&format!("jobs.define('a', () => {{ __test.mark('loop')\n{loop_code}}})\n"));
        let timer_a = TestTimer::held();
        let thread_a = start_counted(&body_a, shared_with_turn(Duration::from_millis(30)), timer_a.clone(), a.clone());
        let turns = Arc::new(tokio::sync::Notify::new());
        thread_a.on_turn(turns.clone());
        let mut driver_a = Driver::new(timer_a);
        driver_a.begin(&thread_a, 1, job(0));
        driver_a.started(1);
        assert_eq!(driver_a.request(1).1, "mark:loop");
        let waiter = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        while thread_a.running().map(|(call, _)| call) != Some(1) {
            let woken = waiter.block_on(async { tokio::time::timeout(HANG_GUARD, turns.notified()).await });
            assert!(woken.is_ok(), "no turn started");
        }
        drop(thread_a);
        println!("A {}", a.abandoned());
        println!("B {}", b.abandoned());
        return;
    }
    let child = run_child(support::CHILD_CASE, module_path!(), NAME);
    let report = format!("status {:?}\n{}\n{}", child.status, child.stdout, child.stderr);
    assert!(child.status.success(), "{report}");
    for line in ["B done", "A 1", "B 0"] {
        assert!(child.printed(line), "no line {line:?}: {report}");
    }
}

/// Task 12B fix round 1, finding 1. The engine reads the end value of a call (its thrown value, through `toString` or a
/// `message` getter) inside the turn of the call: the limits stay armed and `running()` names the call. The getter
/// blocks at a gate on its third read (the rejection tracker reads the value two times in the turn): the test sees the
/// block while `running()` names the call, moves the timer past the turn limit and opens the gate; the loop after the
/// gate then ends the call by the turn limit.
#[test]
fn the_end_value_of_a_call_is_read_inside_its_turn() {
    let body = code(
        "jobs.define('text', async () => { let n = 0; throw { toString() { if (n++ < 2) return 'fast'; __test.block('g'); for (;;) {} } } })\n\
         jobs.define('message', async () => {\n\
             const error = new Error('m'); let n = 0\n\
             Object.defineProperty(error, 'message', { get() { if (n++ < 2) return 'fast'; __test.block('g'); for (;;) {} } })\n\
             throw error\n\
         })\n",
    );
    let timer = TestTimer::new();
    let thread = start(&body, shared_with_turn(Duration::from_secs(1)), timer.clone());
    let mut driver = Driver::new(timer.clone());
    for (id, index) in [(1, 0), (2, 1)] {
        let gate = Gate::new(&thread, "g");
        driver.begin(&thread, id, job(index));
        driver.started(id);
        assert_eq!(driver.request(id).1, "block:g", "job {index}");
        assert_eq!(thread.running().map(|(call, _)| call), Some(id), "job {index}: the read ran outside the turn of its call");
        timer.advance(Duration::from_secs(2));
        gate.open();
        assert_eq!(driver.ended(id), timeout(TimeoutOf::Turn), "job {index}");
    }
}

/// Task 12B fix round 1, finding 1: a `toString` that throws gives the fixed text of a value with no text, and the
/// thread goes on.
#[test]
fn an_end_value_whose_reading_throws_gives_a_fixed_text() {
    let body = code("jobs.define('t', async () => { throw { toString() { throw new Error('inner') } } })\njobs.define('b', () => 'b')\n");
    let timer = TestTimer::new();
    let thread = start(&body, shared(), timer.clone());
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(0));
    match driver.run(1) {
        CallEnd::Thrown { message, .. } => assert_eq!(message, "the script threw a value with no text"),
        other => panic!("expected a throw, got {other:?}"),
    }
    driver.begin(&thread, 2, job(1));
    assert_eq!(driver.run(2), done("\"b\""));
}

/// Task 12B fix round 1, finding 2. A nested call of a write runtime that a limit stops inside its turn can leave jobs
/// in the one job queue of the runtime. The engine ends each call of the runtime and makes the runtime again, so that
/// no job of the stopped call runs in the turn of its parent (spec 7.3).
#[test]
fn a_stopped_nested_call_ends_its_parents_and_none_of_its_jobs_runs() {
    let body = code(
        "hooks.before('notes/notes', 'create', async () => { await __test.wait('w'); return 'a' })\n\
         jobs.define('b', () => { Promise.resolve().then(() => __test.mark('late of b')); __test.block('g'); for (;;) {} })\n\
         jobs.define('c', () => 'c')\n",
    );
    let timer = TestTimer::new();
    let thread = start(&body, RuntimeKind::Write, timer.clone());
    let gate = Gate::new(&thread, "g");
    let mut driver = Driver::new(timer.clone());
    let before = CallTarget::Hook { kind: HookKind::Before, index: 0 };
    let far = driver.far();
    driver.begin_with(&thread, 1, None, before, "{\"record\":{}}", far);
    driver.started(1);
    let (request, _) = driver.request(1);
    let soon = driver.after(Duration::from_secs(1));
    driver.begin_with(&thread, 2, Some(1), job(1), "{}", soon);
    driver.started(2);
    assert_eq!(driver.request(2).1, "block:g");
    timer.advance(Duration::from_secs(2));
    gate.open();
    assert_eq!(driver.ended(2), timeout(TimeoutOf::Call));
    assert_eq!(driver.next(1), Some(CallEvent::Ended(timeout(TimeoutOf::Call))), "the parent of the stopped call did not end");
    assert!(thread.answer(1, request, "null".to_string()).is_ok());
    driver.gone(1);
    assert_eq!(thread.recreations(), 1);
    driver.begin(&thread, 3, job(2));
    assert_eq!(driver.run(3), done("\"c\""));
}

/// Task 12B fix round 1, finding 4: a cut of a call whose JS runs stops it at once, through the flag that `cut` sets
/// (the message of the cut comes after the turn). The timer never moves, so no limit ends the loop.
#[test]
fn a_cut_stops_a_call_whose_js_runs() {
    let body = code("jobs.define('loop', () => { __test.block('g'); for (;;) {} })\n");
    for kind in [shared(), RuntimeKind::Write] {
        let timer = TestTimer::new();
        let thread = start(&body, kind, timer.clone());
        let gate = Gate::new(&thread, "g");
        let mut driver = Driver::new(timer);
        driver.begin(&thread, 1, job(0));
        driver.started(1);
        assert_eq!(driver.request(1).1, "block:g");
        thread.cut(1).unwrap();
        gate.open();
        assert_eq!(driver.ended(1), timeout(TimeoutOf::Call), "{kind:?}");
    }
}

/// Task 12B fix round 1, finding 5: an idle runtime whose heap is above half of the memory limit of a call is not kept
/// for the next call: the next call loads a new runtime.
#[test]
fn an_idle_runtime_with_a_large_heap_is_not_used_again() {
    let body = code(
        "jobs.define('large', () => { globalThis.held = 'a'.repeat(10 << 20); return __test.loads() })\n\
         jobs.define('small', () => __test.loads())\n",
    );
    let RuntimeKind::Shared { calls, call_memory_bytes, turn_limit, .. } = shared() else { unreachable!() };
    let kind = RuntimeKind::Shared { calls, call_memory_bytes, turn_limit, idle_runtimes: 1 };
    let timer = TestTimer::new();
    let thread = start(&body, kind, timer.clone());
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(1));
    assert_eq!(driver.run(1), done("2"), "the start and call 1");
    driver.begin(&thread, 2, job(1));
    assert_eq!(driver.run(2), done("2"), "call 2 takes the idle runtime of call 1");
    driver.begin(&thread, 3, job(0));
    assert_eq!(driver.run(3), done("2"), "call 3 takes the idle runtime too");
    driver.begin(&thread, 4, job(1));
    assert_eq!(driver.run(4), done("3"), "call 4 got the runtime of call 3, which holds 10 MiB of a limit of 16 MiB");
}

/// Ruling 16 of user-sql-read: an idle runtime serves only a call of its own memory limit. A raised runtime (48 MiB)
/// must not serve a normal call (16 MiB), which would get more memory than its places, nor the reverse. Mutation: any
/// idle runtime serves → call 2 takes the idle runtime of call 1.
#[test]
fn an_idle_runtime_is_not_shared_between_sizes() {
    let body = code("jobs.define('loads', () => __test.loads())\n");
    let RuntimeKind::Shared { calls, call_memory_bytes, turn_limit, .. } = shared() else { unreachable!() };
    let kind = RuntimeKind::Shared { calls, call_memory_bytes, turn_limit, idle_runtimes: 2 };
    let raised = Some(3 * call_memory_bytes);
    let timer = TestTimer::new();
    let thread = start(&body, kind, timer.clone());
    let mut driver = Driver::new(timer);
    driver.begin_with_memory(&thread, 1, job(0), raised);
    assert_eq!(driver.run(1), done("2"), "the start and the raised call 1");
    driver.begin_with_memory(&thread, 2, job(0), None);
    assert_eq!(driver.run(2), done("3"), "the normal call 2 loads a new runtime: the idle one of call 1 is raised");
    driver.begin_with_memory(&thread, 3, job(0), raised);
    assert_eq!(driver.run(3), done("3"), "the raised call 3 takes the idle runtime of call 1");
    driver.begin_with_memory(&thread, 4, job(0), None);
    assert_eq!(driver.run(4), done("3"), "the normal call 4 takes the idle runtime of call 2");
}

/// The bundle of a call that makes eight requests that take a permit (four sends and four file reads) and then a ninth.
fn nine_requests(ninth: &str) -> String {
    format!(
        "import {{ jobs, mail, files }} from 'ferrobase:server'
jobs.define('j', async () => {{
    const options = {{ to: 'a@b.example', subject: 's', text: 't' }}
    const all = []
    for (let i = 0; i < 4; i++) all.push(mail.send(options).catch(() => 0))
    for (let i = 0; i < 4; i++) all.push(files.get('01ARZ3NDEKTSV4RRFFQ69G5FAV').catch(() => 0))
    all.push({ninth}.catch(() => 0))
    await Promise.all(all)
    return 'done'
}})
"
    )
}

/// A call has 8 permits for the requests that wait on the network, a peer or the disk, and the JS takes one when it makes
/// the request: the ninth request of one turn is refused whatever the first eight did in the meantime (here: they all
/// ended, and their permits are back). Mutation: the permit is taken when the caller serves the request → request 9 has
/// no refusal on its thread and the caller takes a free permit for it.
#[test]
fn the_ninth_request_of_a_call_is_refused_by_the_order_of_the_js() {
    for ninth in [
        "fetch('http://127.0.0.1:9/')",
        "mail.send({ to: 'a@b.example', subject: 's', text: 't' })",
        "files.get('01ARZ3NDEKTSV4RRFFQ69G5FAV')",
    ] {
        let timer = TestTimer::new();
        let thread = start(&nine_requests(ninth), shared(), timer.clone());
        let permits = Arc::new(tokio::sync::Semaphore::new(8));
        let mut driver = Driver::new(timer);
        driver.begin_with_permits(&thread, 1, job(0), permits.clone());
        driver.started(1);
        let requests: Vec<u64> = (0..9).map(|_| driver.request(1).0).collect();
        let held: Vec<_> = requests[..8].iter().map(|request| thread.take_permit_for_tests(1, *request)).collect();
        assert!(held.iter().all(|taken| matches!(taken, Some(Some(_)))), "{ninth}: each of the first eight took a permit");
        assert_eq!(permits.available_permits(), 0, "{ninth}");
        // The first eight end before the caller serves the ninth.
        drop(held);
        assert_eq!(permits.available_permits(), 8, "{ninth}");
        assert!(matches!(thread.take_permit_for_tests(1, requests[8]), Some(None)), "{ninth}: the ninth is refused");
        for request in requests {
            thread.answer(1, request, "{}".to_string()).unwrap();
        }
        assert_eq!(driver.ended(1), done("\"done\""), "{ninth}");
        assert_eq!(thread.permit_entries_for_tests(), (0, 0), "{ninth}: the end of the call drops its permits");
    }
}

/// Each end of a call drops its permits: a call that waits for its start and is cut, and a call whose load fails.
#[test]
fn each_end_of_a_call_drops_its_permits() {
    let body = "import { jobs } from 'ferrobase:server'
if (__test.flag('fail-load')) throw new Error('the load fails while the flag is set')
jobs.define('w', async () => { await __test.wait('w'); return 'w' })
";
    let RuntimeKind::Shared { call_memory_bytes, turn_limit, idle_runtimes, .. } = shared() else { unreachable!() };
    let kind = RuntimeKind::Shared { calls: 1, call_memory_bytes, turn_limit, idle_runtimes };
    let timer = TestTimer::new();
    let thread = start(body, kind, timer.clone());
    let mut driver = Driver::new(timer);
    let permits = || Arc::new(tokio::sync::Semaphore::new(8));
    driver.begin_with_permits(&thread, 1, job(0), permits());
    driver.started(1);
    let (request, _) = driver.request(1);
    // Call 2 waits for the one place of the thread, and its cut ends it before its start.
    driver.begin_with_permits(&thread, 2, job(0), permits());
    thread.cut(2).unwrap();
    assert_eq!(driver.ended(2), timeout(TimeoutOf::Call));
    assert_eq!(thread.permit_entries_for_tests(), (1, 0), "only call 1 holds permits");
    thread.answer(1, request, "null".to_string()).unwrap();
    assert_eq!(driver.ended(1), done("\"w\""));
    assert_eq!(thread.permit_entries_for_tests(), (0, 0));
    // A call whose load fails.
    TestFlags(&thread).set("fail-load");
    driver.begin_with_permits(&thread, 3, job(0), permits());
    driver.started(3);
    let end = driver.ended(3);
    assert!(!matches!(end, CallEnd::Done { .. }), "the load failed: {end:?}");
    assert_eq!(thread.permit_entries_for_tests(), (0, 0), "a load that fails drops the permits of its call");
}
