//! The limits of a call on a shared thread count CPU time (plan g88, rulings 14, 15 and 17): the call limit is the CPU
//! time of the call's own turns, with a wall backstop of three limits from its first attempt; the turn limit is the CPU
//! time of the turn, with a wall backstop of three turn limits from the start of the turn. A CPU clock that cannot be
//! read counts wall time (fail closed).
//!
//! Test rules: no sleep and no bound of time except `HANG_GUARD`. Time is a `TestTimer` that only the test moves: a
//! turn that the test holds at a gate uses CPU time when the test moves the timer with `advance`, and waits off the CPU
//! when it moves only the wall clock with `advance_wall`.
use crate::support;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ferrobase_data::HookTimer;
use ferrobase_js::{CallEnd, CallError, CallEvent, PoolSettings, RuntimeKind, TimeoutOf};
use support::{Driver, Gate, TestTimer, done, job, job_result, seen, shared, shared_settings, spawn_job, start, tokio_runtime};

/// The import of the bundles of these tests.
const IMPORT: &str = "import { jobs } from 'ferrobase:server'\n";

/// The call limit of the tests: its CPU limit is 10 s and its wall backstop 30 s.
const LIMIT: Duration = Duration::from_secs(10);

/// The turn limit of the tests of the turn limit: its wall backstop is 3 s.
const TURN: Duration = Duration::from_secs(1);

fn code(body: &str) -> String {
    format!("{IMPORT}{body}")
}

/// The shared kind with the turn limit `turn_limit`.
fn shared_with_turn(turn_limit: Duration) -> RuntimeKind {
    let RuntimeKind::Shared { calls, call_memory_bytes, idle_runtimes, .. } = shared() else { unreachable!() };
    RuntimeKind::Shared { calls, call_memory_bytes, turn_limit, idle_runtimes }
}

/// A timer whose wall time the test moves and whose thread CPU clock cannot be read.
struct NoCpu {
    base: Instant,
    wall: Mutex<Duration>,
}

impl NoCpu {
    fn advance_wall(&self, by: Duration) {
        *self.wall.lock().unwrap() += by;
    }
}

impl HookTimer for NoCpu {
    fn now(&self) -> Instant {
        self.base + *self.wall.lock().unwrap()
    }

    fn thread_cpu(&self) -> Option<Duration> {
        None
    }
}

/// Two calls whose turns interleave on one shared thread: each turn of a call holds at a gate while the test moves the
/// CPU clock. Each call uses 6 s of CPU time in its own turns and ends well under its 10 s limit, also though the turns
/// of the other call ran between its own (11 s of thread CPU time from the first turn of A to its end).
#[test]
fn two_interleaved_calls_each_count_only_their_own_turns() {
    let body = code(
        "jobs.define('a', async () => { __test.block('a1'); await __test.wait('a'); __test.block('a2'); return 'a' })\n\
         jobs.define('b', async () => { __test.block('b1'); await __test.wait('b'); __test.block('b2'); return 'b' })\n",
    );
    let timer = TestTimer::new();
    let thread = start(&body, shared(), timer.clone());
    let gates: Vec<Gate> = ["a1", "a2", "b1", "b2"].into_iter().map(|name| Gate::new(&thread, name)).collect();
    let mut driver = Driver::new(timer.clone());
    for (id, target) in [(1, job(0)), (2, job(1))] {
        let mut call = driver.call(id, None, target, "{}", driver.far());
        call.cpu = Some(LIMIT);
        assert!(thread.begin(call).is_ok());
    }
    driver.started(1);
    assert_eq!(driver.request(1).1, "block:a1");
    timer.advance(Duration::from_secs(5));
    gates[0].open();
    let (wait_a, _) = driver.request(1);
    driver.started(2);
    assert_eq!(driver.request(2).1, "block:b1");
    timer.advance(Duration::from_secs(5));
    gates[2].open();
    let (wait_b, _) = driver.request(2);
    thread.answer(1, wait_a, "null".to_string()).unwrap();
    assert_eq!(driver.request(1).1, "block:a2");
    timer.advance(Duration::from_secs(1));
    gates[1].open();
    assert_eq!(driver.next(1), Some(CallEvent::Used { cpu: Duration::from_secs(6) }));
    assert_eq!(driver.ended(1), done("\"a\""));
    thread.answer(2, wait_b, "null".to_string()).unwrap();
    assert_eq!(driver.request(2).1, "block:b2");
    timer.advance(Duration::from_secs(1));
    gates[3].open();
    assert_eq!(driver.next(2), Some(CallEvent::Used { cpu: Duration::from_secs(6) }));
    assert_eq!(driver.ended(2), done("\"b\""));
}

/// When the thread CPU clock cannot be read, the CPU limit of a call counts the wall time of its turns (fail closed): a
/// turn that waits its limit of wall time at a gate ends the call `cpu` at the end of the turn.
#[test]
fn an_unreadable_cpu_clock_counts_wall_time() {
    let timer = Arc::new(NoCpu { base: Instant::now(), wall: Mutex::new(Duration::ZERO) });
    let thread = start(&code("jobs.define('a', () => { __test.block('g'); return 'a' })\n"), shared(), timer.clone());
    let gate = Gate::new(&thread, "g");
    let mut driver = Driver::new(timer.clone());
    let mut call = driver.call(1, None, job(0), "{}", driver.far());
    call.cpu = Some(LIMIT);
    assert!(thread.begin(call).is_ok());
    driver.started(1);
    assert_eq!(driver.request(1).1, "block:g");
    timer.advance_wall(LIMIT);
    gate.open();
    assert_eq!(driver.next(1), Some(CallEvent::Used { cpu: LIMIT }));
    assert_eq!(driver.ended(1), CallEnd::Timeout(TimeoutOf::Cpu));
}

/// A turn that uses more CPU time than the turn limit ends its call `turn`, before the wall backstop of the turn.
#[test]
fn a_turn_past_its_cpu_ends_timeout_turn() {
    let timer = TestTimer::new();
    let thread = start(&code("jobs.define('a', () => { __test.block('g'); for (;;) {} })\n"), shared_with_turn(TURN), timer.clone());
    let gate = Gate::new(&thread, "g");
    let mut driver = Driver::new(timer.clone());
    driver.begin(&thread, 1, job(0));
    driver.started(1);
    assert_eq!(driver.request(1).1, "block:g");
    timer.advance(TURN * 2);
    gate.open();
    assert_eq!(driver.ended(1), CallEnd::Timeout(TimeoutOf::Turn));
}

/// A turn that waits off the CPU past the turn limit, and below its wall backstop, goes on: the call ends with its
/// result.
#[test]
fn a_turn_that_waits_past_the_turn_limit_but_uses_little_cpu_goes_on() {
    let timer = TestTimer::new();
    let body = code("jobs.define('a', () => { __test.block('g'); for (let i = 0; i < 1e6; i++) {} return 'ran' })\n");
    let thread = start(&body, shared_with_turn(TURN), timer.clone());
    let gate = Gate::new(&thread, "g");
    let mut driver = Driver::new(timer.clone());
    driver.begin(&thread, 1, job(0));
    driver.started(1);
    assert_eq!(driver.request(1).1, "block:g");
    timer.advance_wall(TURN * 2);
    gate.open();
    assert_eq!(driver.ended(1), done("\"ran\""));
}

/// A turn that waits off the CPU for three turn limits of wall time ends its call `turn` (the wall backstop).
#[test]
fn a_turn_past_three_times_the_turn_limit_of_wall_ends_timeout_turn() {
    let timer = TestTimer::new();
    let thread = start(&code("jobs.define('a', () => { __test.block('g'); for (;;) {} })\n"), shared_with_turn(TURN), timer.clone());
    let gate = Gate::new(&thread, "g");
    let mut driver = Driver::new(timer.clone());
    driver.begin(&thread, 1, job(0));
    driver.started(1);
    assert_eq!(driver.request(1).1, "block:g");
    timer.advance_wall(TURN * 3);
    gate.open();
    assert_eq!(driver.ended(1), CallEnd::Timeout(TimeoutOf::Turn));
}

/// When the thread CPU clock cannot be read, the turn limit counts the wall time of the turn (fail closed, ruling 17
/// of g88): a turn that waits one turn limit of wall time ends `turn`, before its wall backstop of three.
#[test]
fn an_unreadable_cpu_clock_ends_a_turn_at_one_turn_limit_of_wall_time() {
    let timer = Arc::new(NoCpu { base: Instant::now(), wall: Mutex::new(Duration::ZERO) });
    let thread = start(&code("jobs.define('a', () => { __test.block('g'); for (;;) {} })\n"), shared_with_turn(TURN), timer.clone());
    let gate = Gate::new(&thread, "g");
    let mut driver = Driver::new(timer.clone());
    driver.begin(&thread, 1, job(0));
    driver.started(1);
    assert_eq!(driver.request(1).1, "block:g");
    timer.advance_wall(TURN);
    gate.open();
    assert_eq!(driver.ended(1), CallEnd::Timeout(TimeoutOf::Turn));
}

/// A call past its CPU budget and its wall end at the start of its turn ends with the one reason `call` (the
/// controller's ruling of fix round 1 of Task 4), not `cpu`. The engine alone ends it here, with no timer of the pool.
/// The call starts before its deadline, and its run limit of zero puts its end at its start (G105). It takes the idle
/// runtime of the call before it, so no load ends it before its turn.
#[test]
fn a_zero_limit_ends_with_reason_call() {
    let timer = TestTimer::new();
    let RuntimeKind::Shared { calls, call_memory_bytes, turn_limit, .. } = shared() else { unreachable!() };
    let kind = RuntimeKind::Shared { calls, call_memory_bytes, turn_limit, idle_runtimes: 1 };
    let thread = start(&code("jobs.define('a', () => 'a')\n"), kind, timer.clone());
    let mut driver = Driver::new(timer.clone());
    driver.begin(&thread, 1, job(0));
    driver.started(1);
    assert_eq!(driver.ended(1), done("\"a\""));
    let mut call = driver.call(2, None, job(0), "{}", driver.after(Duration::from_secs(1)));
    call.run_limit = Some(Duration::ZERO);
    call.cpu = Some(Duration::ZERO);
    assert!(thread.begin(call).is_ok());
    driver.started(2);
    assert_eq!(driver.next(2), Some(CallEvent::Used { cpu: Duration::ZERO }));
    assert_eq!(driver.ended(2), CallEnd::Timeout(TimeoutOf::Call));
}

/// The bundle of the pool tests: `spin` holds its turn at the gate `g` and then loops; `wait` holds its turn at the
/// gate `g` and then waits for the gate `w` of the pool's test server; `settle` holds its turn at the gate `g` and then
/// returns.
const POOL_BODY: &str = "jobs.define('spin', () => { __test.block('g'); for (;;) {} })\n\
                         jobs.define('wait', async () => { __test.block('g'); await __test.wait('w'); return 'w' })\n\
                         jobs.define('settle', () => { __test.block('g'); return 's' })\n";

/// A call whose turn goes past its CPU limit and its wall backstop ends with the one reason `call`. The test does not
/// wake the limits of the pool, so the end of the engine is the only end: the order of the two ends is forced.
#[test]
fn a_call_past_its_cpu_and_its_wall_backstop_ends_call() {
    let runtime = tokio_runtime();
    let (pool, timer) = pool();
    let gate = pool.shared_gate_for_tests(0, "g");
    let result = spawn_job(&runtime, &pool, "settle", LIMIT);
    seen(&pool, "block:g");
    timer.advance(ferrobase_js::call_backstop(LIMIT));
    gate.send(()).unwrap();
    assert_eq!(job_result(&result, "the end of the call"), Err(CallError::Timeout(TimeoutOf::Call)));
}

/// A pool of one shared thread with the call limit `LIMIT`, on a held timer.
fn pool() -> (Arc<ferrobase_js::Pool>, Arc<TestTimer>) {
    support::pool_timed(POOL_BODY, PoolSettings { call_limit: LIMIT, ..shared_settings(1, 2) })
}

/// A call whose turn uses its CPU limit ends `cpu`, before its wall backstop.
#[test]
fn a_call_past_its_cpu_ends_timeout_cpu() {
    let runtime = tokio_runtime();
    let (pool, timer) = pool();
    let gate = pool.shared_gate_for_tests(0, "g");
    let result = spawn_job(&runtime, &pool, "spin", LIMIT);
    seen(&pool, "block:g");
    timer.advance(LIMIT);
    gate.send(()).unwrap();
    assert_eq!(job_result(&result, "the end of the call"), Err(CallError::Timeout(TimeoutOf::Cpu)));
}

/// A call that waits off the CPU past its CPU limit (15 s of wall time, 1 ms of CPU time) and below its wall backstop
/// (30 s) ends with its result.
#[test]
fn a_call_that_waits_past_the_cpu_limit_but_uses_little_cpu_ends_well() {
    let runtime = tokio_runtime();
    let (pool, timer) = pool();
    let gate = pool.shared_gate_for_tests(0, "g");
    let result = spawn_job(&runtime, &pool, "wait", LIMIT);
    seen(&pool, "block:g");
    timer.advance(Duration::from_millis(1));
    gate.send(()).unwrap();
    seen(&pool, "wait:w");
    timer.advance_wall(Duration::from_secs(15));
    // A limit of the pool that is past ends now: the wall backstop is not.
    pool.wake_limits_for_tests();
    pool.open_for_tests("w");
    assert_eq!(job_result(&result, "the end of the call"), Ok("\"w\"".to_string()));
}

/// A call that waits off the CPU for its wall backstop (three limits) ends `call`.
#[test]
fn a_call_past_the_wall_backstop_ends_timeout_call() {
    let runtime = tokio_runtime();
    let (pool, timer) = pool();
    let gate = pool.shared_gate_for_tests(0, "g");
    let result = spawn_job(&runtime, &pool, "wait", LIMIT);
    seen(&pool, "block:g");
    gate.send(()).unwrap();
    seen(&pool, "wait:w");
    timer.advance_wall(ferrobase_js::call_backstop(LIMIT));
    pool.wake_limits_for_tests();
    assert_eq!(job_result(&result, "the end of the call"), Err(CallError::Timeout(TimeoutOf::Call)));
}
