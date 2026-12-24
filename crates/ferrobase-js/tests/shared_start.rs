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
