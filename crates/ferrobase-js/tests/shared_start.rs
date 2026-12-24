//! The start of a call on a shared thread (G105): a call that waited in the mailbox of its thread past its deadline
//! starts no load and no turn, and its thread is not abandoned for it.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. A test waits on the
//! counts of the pool, on a request that the pool's test server recorded, on a gate, or on the result of a call. The
//! pools run on a held timer, and the limits of the calls are held: only the test moves the clock, and no limit of the
//! pool side ends a call. The watchdog reads the same clock (`watchdog.rs`), so it cannot find a turn past its end while
//! the clock stands still. `HANG_GUARD` is a failure path only.
use crate::support;

use std::time::Duration;

use ferrobase_js::{CallError, Class, PoolSettings, RuntimeSettings, TimeoutOf};
use support::{job_result, seen, shared_settings, spawn_call, spawn_job, tokio_runtime, wait_for_shared};

/// One hour: the limit of a call that must not end by time.
const HOUR: Duration = Duration::from_secs(3600);

/// The bundle of these tests: a top-level gate `load` that holds the one load that takes it (the first load of the
/// thread runs before the test makes the gate, so it throws there; so does each load after the one that took the gate),
/// and a job `ok`.
const BODY: &str = "try { __test.block('load') } catch {}
jobs.define('ok', () => 'ok')
";

/// G105 (a). The load of job X holds the one shared thread at the gate `load`; a route-class call R (limit 10 s) waits
/// in the mailbox of the thread. The clock moves 13 s: past R's deadline and past its deadline plus the grace of the
/// watchdog. Then the gate opens. R must end `timeout` before any load of its own, and the watchdog must not abandon
/// the thread for R. The load limit is one hour, so X's load is never past its own end.
#[test]
fn a_call_that_waited_past_its_limit_does_not_abandon_its_thread() {
    let runtime = tokio_runtime();
    let settings = PoolSettings { runtime: RuntimeSettings { load_limit: HOUR, ..RuntimeSettings::default() }, ..shared_settings(1, 8) };
    let (pool, timer) = support::pool_timed(BODY, settings);
    pool.hold_limits_for_tests();
    let gate = pool.shared_gate_for_tests(0, "load");
    let loads = pool.shared_loads_for_tests(0);
    let x = spawn_job(&runtime, &pool, "ok", HOUR);
    seen(&pool, "block:load");
    let r = spawn_call(&runtime, &pool, "ok", Duration::from_secs(10), Class::Route);
    wait_for_shared(&pool, |counts| counts.begun_calls == 2);
    timer.advance(Duration::from_secs(13));
    gate.send(()).unwrap();
    assert_eq!(job_result(&x, "X"), Ok("\"ok\"".to_string()));
    let r = job_result(&r, "R");
    assert_eq!(
        (r, pool.shared_loads_for_tests(0), pool.counts().abandoned),
        (Err(CallError::Timeout(TimeoutOf::Call)), loads.map(|loads| loads + 1), 0),
        "R ends timeout with no load of its own (only X's load ran), and no thread is abandoned"
    );
}

/// The bundle of the order tests: for each name `x`, the job `block-x` holds the thread at the gate `x` (a block holds
/// the whole thread, so the order of the requests `block:x` is the order of the starts).
const BLOCKS: &str = "for (const name of ['a', 'j', 'r', 'l', 'r1', 'r2', 'r3']) {
    jobs.define(`block-${name}`, () => { __test.block(name); return 1 })
}
";

/// The requests `block:<name>` of the shared calls of `pool`, in order.
fn blocks_of(pool: &ferrobase_js::Pool) -> Vec<String> {
    pool.requests_for_tests().into_iter().filter(|text| text.starts_with("block:")).collect()
}

/// G105 (c). Job A holds the one thread at its gate; job J, then the route-class call R, wait in the mailbox. When A
/// ends, the thread takes both begins, and R starts first: a route-class call starts before an earlier job.
#[test]
fn an_ahead_call_starts_before_earlier_low_calls() {
    let runtime = tokio_runtime();
    let (pool, _timer) = support::pool_timed(BLOCKS, shared_settings(1, 8));
    let gates: Vec<_> = ["a", "j", "r"].iter().map(|name| pool.shared_gate_for_tests(0, name)).collect();
    let a = spawn_job(&runtime, &pool, "block-a", HOUR);
    seen(&pool, "block:a");
    let j = spawn_job(&runtime, &pool, "block-j", HOUR);
    let r = spawn_call(&runtime, &pool, "block-r", HOUR, Class::Route);
    wait_for_shared(&pool, |counts| counts.begun_calls == 3);
    gates[0].send(()).unwrap();
    pool.wait_for_requests_containing_for_tests("block:", 2);
    assert_eq!(blocks_of(&pool), ["block:a", "block:r"], "R starts before J; J cannot start while R holds the thread");
    gates[2].send(()).unwrap();
    gates[1].send(()).unwrap();
    for (call, what) in [(a, "A"), (j, "J"), (r, "R")] {
        assert_eq!(job_result(&call, what), Ok("1".to_string()));
    }
}

/// Review Focus 1. A low job L, then three route-class calls, wait behind job A. The ahead calls go first, and L still
/// starts after them: priority never keeps a low call from its start.
#[test]
fn a_low_call_still_starts_after_the_ahead_calls() {
    let runtime = tokio_runtime();
    let (pool, _timer) = support::pool_timed(BLOCKS, shared_settings(1, 8));
    let gates: Vec<_> = ["a", "l", "r1", "r2", "r3"].iter().map(|name| pool.shared_gate_for_tests(0, name)).collect();
    let a = spawn_job(&runtime, &pool, "block-a", HOUR);
    seen(&pool, "block:a");
    let l = spawn_job(&runtime, &pool, "block-l", HOUR);
    wait_for_shared(&pool, |counts| counts.begun_calls == 2);
    let mut routes = Vec::new();
    for (begun, name) in (3..).zip(["r1", "r2", "r3"]) {
        routes.push(spawn_call(&runtime, &pool, &format!("block-{name}"), HOUR, Class::Route));
        wait_for_shared(&pool, move |counts| counts.begun_calls == begun);
    }
    // Each gate is open before its block: the starts alone decide the order.
    for gate in &gates {
        gate.send(()).unwrap();
    }
    assert_eq!(job_result(&a, "A"), Ok("1".to_string()));
    assert_eq!(job_result(&l, "L"), Ok("1".to_string()));
    for (call, what) in routes.iter().zip(["R1", "R2", "R3"]) {
        assert_eq!(job_result(call, what), Ok("1".to_string()));
    }
    assert_eq!(blocks_of(&pool), ["block:a", "block:r1", "block:r2", "block:r3", "block:l"], "the ahead calls go first, then L");
}

/// Review Focus 3. A raised route call (2 places of a thread of 4) waits with a low job L that came before it. The
/// thread keeps 3 idle runtimes of one place: with them the raised call does not fit, so the engine must drop one
/// before the start. The raised call starts first, each call ends, and no peak of the thread passes its memory.
#[test]
fn a_raised_ahead_call_keeps_its_places_rule_with_low_calls_waiting() {
    let body = "jobs.define('block-x', () => { __test.block('x'); return 1 })
jobs.define('mark-l', () => { __test.mark('l'); return 1 })
";
    let settings = PoolSettings { idle_runtimes: 3, ..shared_settings(1, 4) };
    let routes = support::RoutePool::start_with(&[("notes", Some(2 * support::CALL_MEMORY))], settings, body);
    let pool = &routes.pool;
    // Three jobs at one time, then their end: the thread keeps their 3 runtimes idle.
    let holds: Vec<_> = (0..3).map(|_| spawn_job(&routes.runtime, pool, "hold", HOUR)).collect();
    pool.wait_for_requests_for_tests("wait:job", 3);
    pool.open_for_tests("job");
    for hold in &holds {
        assert_eq!(job_result(hold, "hold"), Ok("\"held\"".to_string()));
    }
    let gate = pool.shared_gate_for_tests(0, "x");
    let x = spawn_job(&routes.runtime, pool, "block-x", HOUR);
    seen(pool, "block:x");
    let l = spawn_job(&routes.runtime, pool, "mark-l", HOUR);
    wait_for_shared(pool, |counts| counts.begun_calls == 5);
    let raised = routes.spawn_route("notes", "/big/raised");
    wait_for_shared(pool, |counts| counts.begun_calls == 6);
    gate.send(()).unwrap();
    assert_eq!(job_result(&x, "X"), Ok("1".to_string()));
    assert_eq!(job_result(&l, "L"), Ok("1".to_string()));
    pool.open_for_tests("raised");
    assert_eq!(routes.status(raised), 200);
    let order: Vec<String> = pool.requests_for_tests().into_iter().filter(|text| text == "wait:raised" || text == "mark:l").collect();
    assert_eq!(order, ["wait:raised", "mark:l"], "the raised route starts before L");
    let peaks = pool.memory_peaks_of_shared_for_tests();
    assert!(peaks.iter().all(|peak| *peak <= 4 * support::CALL_MEMORY), "a peak passes the thread memory: {peaks:?}");
}
