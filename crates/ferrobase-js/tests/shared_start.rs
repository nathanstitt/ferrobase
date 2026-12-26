//! The start of a call on a shared thread (G105): a call that waited in the mailbox of its thread past its deadline
//! starts no load and no turn, and its thread is not abandoned for it. G107: a call that holds the writer goes before
//! new starts on its thread.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. A test waits on the
//! counts of the pool, on a request that the pool's test server recorded, on a gate, or on the result of a call. The
//! pools run on a held timer, and the limits of the calls are held: only the test moves the clock, and no limit of the
//! pool side ends a call. The watchdog reads the same clock (`watchdog.rs`), so it cannot find a turn past its end while
//! the clock stands still. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{Database, Durability, HookLimits, Options};
use ferrobase_js::{CallError, Class, Pool, PoolSettings, RuntimeSettings, THREAD_GRACE, TimeoutOf, call_backstop};
use support::{TestTimer, job_result, seen, shared_settings, spawn_call, spawn_job, tokio_runtime, wait_for_shared};

/// One hour: the limit of a call that must not end by time.
const HOUR: Duration = Duration::from_secs(3600);

/// The limit of a call that a test moves the clock past; its wall backstop is `call_backstop` of it.
const LIMIT: Duration = Duration::from_secs(10);

/// How far before or past an end the clock stops.
const MARGIN: Duration = Duration::from_secs(1);

/// The bundle of these tests: a top-level gate `load` that holds the one load that takes it (the first load of the
/// thread runs before the test makes the gate, so it throws there; so does each load after the one that took the gate),
/// and a job `ok`.
const BODY: &str = "try { __test.block('load') } catch {}
jobs.define('ok', () => 'ok')
";

/// G105 (a). The load of job X holds the one shared thread at the gate `load`; a route-class call R (limit `LIMIT`)
/// waits in the mailbox of the thread. The clock moves past R's deadline (its wall backstop) and past that deadline plus
/// the grace of the watchdog. Then the gate opens. R must end `timeout` before any load of its own, and the watchdog must not abandon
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
    let r = spawn_call(&runtime, &pool, "ok", LIMIT, Class::Route);
    wait_for_shared(&pool, |counts| counts.begun_calls == 2);
    timer.advance(call_backstop(LIMIT) + THREAD_GRACE + MARGIN);
    gate.send(()).unwrap();
    assert_eq!(job_result(&x, "X"), Ok("\"ok\"".to_string()));
    let r = job_result(&r, "R");
    assert_eq!(
        (r, pool.shared_loads_for_tests(0), pool.counts().abandoned),
        (Err(CallError::Timeout(TimeoutOf::Call)), loads.map(|loads| loads + 1), 0),
        "R ends timeout with no load of its own (only X's load ran), and no thread is abandoned"
    );
}

/// The bundle of the order tests: for each name `x`, the job `block-x` holds the thread at the gate `x`. The task of each
/// call records its own request `block:x`, so two records are in the order of the starts only when the test opens the
/// gate of the first call after it saw that record: until then the call holds the whole thread.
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

/// The rounds of `a_started_job_is_not_cut_when_its_start_and_its_start_bound_are_ready_at_once`. The select of an attempt
/// takes a random first branch, so one round of the old code can take the start by chance. In 4 of the 5 orders of its
/// branches the bound comes before the events, so 8 rounds make a pass of the old code about 1 in 390,000 (the old
/// code cut J in each of the 8 rounds of the first run).
const RACE_ROUNDS: usize = 8;

/// One round of the race of review Minor 1 of g105: the attempt of job J sees its `Started` and the end of its start
/// bound in the same poll. The calls run on a current-thread tokio runtime that only the test drives, so the attempt
/// of J is not polled between the two events. Job A holds the one thread at its gate; J (limit `LIMIT`, so a start
/// bound of `call_backstop(LIMIT)`) has its place at 0 s and waits in the mailbox. `MARGIN` before the bound the gate of
/// A opens; the thread starts J, and J sends `Started` and then its end. The clock moves to `MARGIN` past the bound and
/// the test wakes the held limits.
/// Only then does the runtime run again: the attempt must take the start, and J ends `Ok`, not `Timeout(Call)`.
fn start_and_bound_at_once() -> Result<String, CallError> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let (pool, timer) = support::pool_timed(BLOCKS, shared_settings(1, 8));
    pool.hold_limits_for_tests();
    let gates: Vec<_> = ["a", "j"].iter().map(|name| pool.shared_gate_for_tests(0, name)).collect();
    let a = spawn_job(&runtime, &pool, "block-a", HOUR);
    let j = spawn_job(&runtime, &pool, "block-j", LIMIT);
    let waiter = pool.clone();
    runtime
        .block_on(ferrobase_log::spawn_blocking_on(runtime.handle(), move || {
            seen(&waiter, "block:a");
            wait_for_shared(&waiter, |counts| counts.begun_calls == 2 && counts.started_limits == 2);
        }))
        .unwrap();
    // The runtime does not run from here: the attempt of J reads no event until the test drives it again.
    timer.advance(call_backstop(LIMIT) - MARGIN);
    // The gate of J opens first, so J runs to its end with no wait. Then A ends, J starts before its bound and ends, and
    // the thread parks: J's `Started` and its end wait in its channel. The record of `block:j` is made by the attempt of J, which
    // does not run now, so the test waits for the park of the thread.
    gates[1].send(()).unwrap();
    gates[0].send(()).unwrap();
    pool.wait_for_shared_parked_for_tests(0);
    timer.advance(MARGIN + MARGIN);
    {
        // The wake needs the handle of the runtime, but it does not run the runtime.
        let _context = runtime.enter();
        pool.wake_limits_for_tests();
    }
    let result = runtime.block_on(ferrobase_log::spawn_blocking_on(runtime.handle(), move || job_result(&j, "J"))).unwrap();
    let a_result = runtime.block_on(ferrobase_log::spawn_blocking_on(runtime.handle(), move || job_result(&a, "A"))).unwrap();
    assert_eq!(a_result, Ok("1".to_string()));
    result
}

/// Review Minor 1 of g105. A started job whose `Started` and start bound are ready in one poll runs to its end: the
/// bound does not cut a call that has started.
#[test]
fn a_started_job_is_not_cut_when_its_start_and_its_start_bound_are_ready_at_once() {
    let results: Vec<_> = (0..RACE_ROUNDS).map(|_| start_and_bound_at_once()).collect();
    assert_eq!(results, vec![Ok("1".to_string()); RACE_ROUNDS], "each round: J started, so its bound does not cut it");
}

/// Review Focus 1. A low job L, then three route-class calls, wait behind job A. The ahead calls go first, and L still
/// starts after them: priority never keeps a low call from its start.
#[test]
fn a_low_call_still_starts_after_the_ahead_calls() {
    let runtime = tokio_runtime();
    let (pool, _timer) = support::pool_timed(BLOCKS, shared_settings(1, 8));
    let names = ["a", "l", "r1", "r2", "r3"];
    let gates: Vec<_> = names.iter().map(|name| pool.shared_gate_for_tests(0, name)).collect();
    let a = spawn_job(&runtime, &pool, "block-a", HOUR);
    seen(&pool, "block:a");
    let l = spawn_job(&runtime, &pool, "block-l", HOUR);
    wait_for_shared(&pool, |counts| counts.begun_calls == 2);
    let mut routes = Vec::new();
    for (begun, name) in (3..).zip(["r1", "r2", "r3"]) {
        routes.push(spawn_call(&runtime, &pool, &format!("block-{name}"), HOUR, Class::Route));
        wait_for_shared(&pool, move |counts| counts.begun_calls == begun);
    }
    // Open the gate of the call that holds the thread, one call at a time: the records are then in the order of the
    // starts.
    gates[0].send(()).unwrap();
    for started in 2..=names.len() {
        pool.wait_for_requests_containing_for_tests("block:", started);
        let holder = blocks_of(&pool).swap_remove(started - 1);
        let at = names.iter().position(|name| holder == format!("block:{name}")).unwrap();
        gates[at].send(()).unwrap();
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
///
/// The order is read from the thread, not from the order of the records: each request is recorded by the task of its
/// own call, so two calls can record in either order. L holds the whole thread at its gate. While it holds it, no call
/// can start, so `wait:raised` comes only when the raised call started before L. With the gate of L closed, a raised
/// call that did not start first never makes the request, and the wait fails at `HANG_GUARD`.
#[test]
fn a_raised_ahead_call_keeps_its_places_rule_with_low_calls_waiting() {
    let body = "jobs.define('block-x', () => { __test.block('x'); return 1 })
jobs.define('block-l', () => { __test.block('l'); return 1 })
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
    let gate_l = pool.shared_gate_for_tests(0, "l");
    let x = spawn_job(&routes.runtime, pool, "block-x", HOUR);
    seen(pool, "block:x");
    let l = spawn_job(&routes.runtime, pool, "block-l", HOUR);
    wait_for_shared(pool, |counts| counts.begun_calls == 5);
    let raised = routes.spawn_route("notes", "/big/raised");
    wait_for_shared(pool, |counts| counts.begun_calls == 6);
    gate.send(()).unwrap();
    assert_eq!(job_result(&x, "X"), Ok("1".to_string()));
    // L holds the thread from here until its gate opens.
    seen(pool, "block:l");
    // The raised route starts before L: its request comes while L holds the thread.
    seen(pool, "wait:raised");
    gate_l.send(()).unwrap();
    assert_eq!(job_result(&l, "L"), Ok("1".to_string()));
    pool.open_for_tests("raised");
    assert_eq!(routes.status(raised), 200);
    let peaks = pool.memory_peaks_of_shared_for_tests();
    assert!(peaks.iter().all(|peak| *peak <= 4 * support::CALL_MEMORY), "a peak passes the thread memory: {peaks:?}");
}

/// The bundle of the drain test: job `stream` waits for three answers (`w0`, `w1`, `w2`); the turns of the first two
/// hold the thread at the gates `b0` and `b1`, the turn of the third at the gate `c2`. Job `block-b` holds the thread
/// at the gate `bb`.
const STREAM: &str = "jobs.define('stream', async () => {
    const zero = __test.wait('w0').then(() => __test.block('b0'))
    const first = __test.wait('w1').then(() => __test.block('b1'))
    const second = __test.wait('w2').then(() => __test.block('c2'))
    await Promise.all([zero, first, second])
    return 1
})
jobs.define('block-b', () => { __test.block('bb'); return 1 })
";

/// G105 (c), loop rule 2. Job S runs; job B waits for its start. The answer `w0` of S holds the thread in its turn;
/// B's begin and the answer `w1` come into the mailbox, so the drain after `w0` takes both. The turn of `w1` holds the
/// thread again, and the answer `w2` comes. The drain began before `w2`: B starts before the turn of `w2`, so a steady
/// stream of answers of the running calls does not keep a waiting call from its start.
#[test]
fn a_stream_of_answers_does_not_keep_a_waiting_call_from_its_start() {
    let runtime = tokio_runtime();
    let (pool, _timer) = support::pool_timed(STREAM, shared_settings(1, 8));
    let gates: Vec<_> = ["b0", "b1", "c2", "bb"].iter().map(|name| pool.shared_gate_for_tests(0, name)).collect();
    let s = spawn_job(&runtime, &pool, "stream", HOUR);
    pool.wait_for_requests_for_tests("wait:w2", 1);
    pool.wait_for_shared_parked_for_tests(0);
    pool.open_for_tests("w0");
    seen(&pool, "block:b0");
    let b = spawn_job(&runtime, &pool, "block-b", HOUR);
    wait_for_shared(&pool, |counts| counts.begun_calls == 2);
    pool.open_for_tests("w1");
    // In the mailbox since the last park: the answer `w0`, B's begin and the answer `w1`.
    pool.wait_for_shared_pending_for_tests(0, |pending| pending >= 3);
    gates[0].send(()).unwrap();
    seen(&pool, "block:b1");
    pool.open_for_tests("w2");
    pool.wait_for_shared_pending_for_tests(0, |pending| pending >= 4);
    gates[1].send(()).unwrap();
    // The block that comes next holds the thread: no other block can come before the test opens it.
    pool.wait_for_requests_containing_for_tests("block:", 3);
    let blocks = blocks_of(&pool);
    gates[2].send(()).unwrap();
    gates[3].send(()).unwrap();
    assert_eq!(job_result(&s, "S"), Ok("1".to_string()));
    assert_eq!(job_result(&b, "B"), Ok("1".to_string()));
    assert_eq!(blocks, ["block:b0", "block:b1", "block:bb"], "B starts after one drain, before the answer that came after it began");
}

/// The import of the bundles of the transaction tests.
const TX_PRELUDE: &str = "import { hooks, jobs, db, kv } from 'ferrobase:server'\n";

/// A pool on a held timer with a database on the same timer, for the transaction tests (G107).
struct TxServer {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    timer: Arc<TestTimer>,
}

impl TxServer {
    /// A pool of `code` (after `TX_PRELUDE`) with `settings`, over a database whose transaction limit is
    /// `db_transaction` (its wall backstop the same). The other limits of the database are one hour: only the limit of a
    /// transaction can end one.
    fn start(code: &str, settings: PoolSettings, db_transaction: Duration) -> TxServer {
        TxServer::start_with_wall(code, settings, db_transaction, db_transaction)
    }

    /// As `start`, with its own wall backstop of a transaction.
    fn start_with_wall(code: &str, settings: PoolSettings, db_transaction: Duration, db_transaction_wall: Duration) -> TxServer {
        let timer = TestTimer::held();
        let schema = support::pool_schema();
        let bundle = support::bundle(&format!("{TX_PRELUDE}{code}"));
        let pool = Pool::start_with_timer(bundle, Arc::new(schema.clone()), settings, timer.clone())
            .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
        let dir = ferrobase_testlog::private_tempdir();
        let hook_limits = HookLimits {
            record: HOUR,
            commit: HOUR,
            transaction: HOUR,
            wall: HOUR,
            db_transaction,
            db_transaction_wall,
            ..HookLimits::default()
        };
        let options = Options { durability: Durability::Off, hook_timer: timer.clone(), hook_limits, ..Options::default() };
        let db = Database::open(&dir.path().join("data"), schema.clone(), options).unwrap();
        let ddl = data_support::ddl(&schema);
        db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
        let db = Arc::new(db);
        pool.attach(db.clone());
        TxServer { _dir: dir, db, pool, timer }
    }

    /// The value of the KV key `key` of the package `notes`, as its JSON text; `None` when it has none.
    fn kv_value(&self, key: &str) -> Option<String> {
        let key = key.to_string();
        self.db
            .read_for_tests(move |conn| {
                let mut statement = conn.prepare("SELECT value FROM _kv WHERE package = 'notes' AND key = ?1")?;
                let values: Vec<String> = statement.query_map([key], |row| row.get(0))?.collect::<Result<_, _>>()?;
                Ok(values.into_iter().next())
            })
            .unwrap()
    }
}

/// The pool settings of the hold tests: one shared thread of 8 places, no idle runtime (each start is a load), and the
/// transaction limit and wall backstop of the pool (the bound of a hold) 1 s.
fn hold_settings() -> PoolSettings {
    let second = Duration::from_secs(1);
    PoolSettings {
        guard_limits: HookLimits { db_transaction: second, db_transaction_wall: second, ..HookLimits::default() },
        idle_runtimes: 0,
        ..shared_settings(1, 8)
    }
}

/// The code of the hold tests: job `tx` holds a transaction open at the gate `w`, job `a` marks its start.
const HOLDER: &str = "jobs.define('tx', async () => { await db.transaction(async () => { await kv.get('n'); await __test.wait('w'); __test.mark('t'); await kv.set('n', 1) }); return 1 })
jobs.define('a', () => { __test.mark('a'); return 1 })
";

/// The marks of the shared calls of `pool`, in order.
fn marks_of(pool: &Pool) -> Vec<String> {
    pool.requests_for_tests().into_iter().filter(|text| text.starts_with("mark:")).collect()
}

/// The result of a job of `spawn_job`.
type JobResult = std::sync::mpsc::Receiver<Option<Result<String, CallError>>>;

/// Job T holds an open transaction at the gate `w`; job A comes to the thread and the thread parks. Gives T, A and the
/// loads of the thread before A came. The database's transaction limit is one hour: the writer keeps T's transaction.
fn hold_then_wait(runtime: &tokio::runtime::Runtime, server: &TxServer) -> (JobResult, JobResult, Option<u64>) {
    let pool = &server.pool;
    let t = spawn_job(runtime, pool, "tx", HOUR);
    // T is in its transaction: its hold was set before its "begun" was answered.
    pool.wait_for_requests_for_tests("wait:w", 1);
    let before = pool.shared_loads_for_tests(0);
    let a = spawn_job(runtime, pool, "a", HOUR);
    wait_for_shared(pool, |counts| counts.begun_calls == 2);
    // The thread took A's begin and has nothing to do.
    pool.wait_for_shared_parked_for_tests(0);
    (t, a, before)
}

/// Review Focus 6 (G107). Job T holds an open transaction; job A waits on the same thread. No load starts until T's
/// transaction ends, and then A starts.
#[test]
fn a_call_that_holds_the_writer_is_served_before_a_new_call_starts() {
    let runtime = tokio_runtime();
    let server = TxServer::start(HOLDER, hold_settings(), HOUR);
    let pool = &server.pool;
    let (t, a, before) = hold_then_wait(&runtime, &server);
    assert_eq!(pool.shared_loads_for_tests(0), before, "no call starts while a call of the thread holds the writer");
    pool.open_for_tests("w");
    assert_eq!(job_result(&t, "T"), Ok("1".to_string()));
    assert_eq!(job_result(&a, "A"), Ok("1".to_string()));
    assert_eq!(marks_of(pool), ["mark:t", "mark:a"], "A starts after T's transaction ended");
}

/// Review Focus 7 (G107). Job T holds an open transaction and sends no request. At the transaction limit of the pool
/// (1 s) the hold ends and A starts; the hold does not end T's transaction (the database's limit is one hour), and T
/// commits after A.
#[test]
fn a_writer_hold_ends_at_the_transaction_limit() {
    let runtime = tokio_runtime();
    let server = TxServer::start(HOLDER, hold_settings(), HOUR);
    let pool = &server.pool;
    let (t, a, before) = hold_then_wait(&runtime, &server);
    assert_eq!(pool.shared_loads_for_tests(0), before, "no call starts while a call of the thread holds the writer");
    server.timer.advance(Duration::from_secs(1));
    pool.wake_limits_for_tests();
    pool.wait_for_requests_for_tests("mark:a", 1);
    assert_eq!(job_result(&a, "A"), Ok("1".to_string()), "A ends while T still holds its transaction open");
    pool.open_for_tests("w");
    assert_eq!(job_result(&t, "T"), Ok("1".to_string()));
    assert_eq!(marks_of(pool), ["mark:a", "mark:t"]);
}

/// G112: the hold of the writer lasts to the wall backstop (3 s), not to the CPU limit of `db.transaction` (1 s): a
/// transaction that waits can hold the writer that long.
#[test]
fn the_writer_hold_lasts_to_the_wall_backstop() {
    let runtime = tokio_runtime();
    let second = Duration::from_secs(1);
    let settings = PoolSettings {
        guard_limits: HookLimits { db_transaction: second, db_transaction_wall: 3 * second, ..HookLimits::default() },
        ..hold_settings()
    };
    let server = TxServer::start(HOLDER, settings, HOUR);
    let pool = &server.pool;
    let (t, a, before) = hold_then_wait(&runtime, &server);
    // The hold looked at its end one time and waits.
    pool.wait_for_requests_containing_for_tests("writer_hold:", 1);
    server.timer.advance_wall(2 * second);
    pool.wake_limits_for_tests();
    pool.wait_for_requests_containing_for_tests("writer_hold:", 2);
    let checks: Vec<String> = pool.requests_for_tests().into_iter().filter(|text| text.starts_with("writer_hold:")).collect();
    assert_eq!(checks, ["writer_hold:waits", "writer_hold:waits"], "the hold goes on past the CPU limit");
    assert_eq!(pool.shared_loads_for_tests(0), before, "no call starts while the hold goes on");
    server.timer.advance_wall(second);
    pool.wake_limits_for_tests();
    pool.wait_for_requests_for_tests("mark:a", 1);
    assert_eq!(job_result(&a, "A"), Ok("1".to_string()), "the hold ends at the wall backstop");
    pool.open_for_tests("w");
    assert_eq!(job_result(&t, "T"), Ok("1".to_string()));
}

/// The code of the test of the CPU time of the holding call: job `spin` runs on in its transaction after the answer of
/// its write, at the gate `spin`.
const SPINNER: &str = "jobs.define('spin', async () => {
    try {
        await db.transaction(async () => { await kv.set('n', 1); __test.block('spin') })
        return 'ok'
    } catch (error) {
        return [error?.code ?? 'error', error?.reason].filter(Boolean).join(':')
    }
})
";

/// G112: the CPU time of the JS turns of the call that holds a transaction counts in the limit of `db.transaction`
/// (1 s): 1.1 s of it in one turn refuses the commit, and the same time off the CPU does not. The writer used no CPU,
/// and the wall backstop is far.
#[test]
fn the_js_cpu_of_the_turns_of_the_holding_call_counts() {
    let past = Duration::from_millis(1100);
    let (result, stored) = spin_for(|timer| timer.advance(past));
    assert_eq!(result, Ok("\"hook_timeout:db_transaction\"".to_string()));
    assert_eq!(stored, None, "the transaction rolled back");
    let (result, stored) = spin_for(|timer| timer.advance_wall(past));
    assert_eq!(result, Ok("\"ok\"".to_string()), "a wait does not count");
    assert_eq!(stored, Some("1".to_string()));
}

/// Runs the job of [`SPINNER`] with a transaction limit of 1 s and a far wall backstop, and moves the clock with
/// `spin` while its turn holds the gate. Gives the result of the job and the value that its transaction wrote.
fn spin_for(spin: impl FnOnce(&TestTimer)) -> (Result<String, CallError>, Option<String>) {
    let runtime = tokio_runtime();
    let server = TxServer::start_with_wall(SPINNER, shared_settings(1, 8), Duration::from_secs(1), HOUR);
    let pool = &server.pool;
    let gate = pool.shared_gate_for_tests(0, "spin");
    let call = spawn_job(&runtime, pool, "spin", HOUR);
    seen(pool, "block:spin");
    spin(&server.timer);
    gate.send(()).unwrap();
    (job_result(&call, "spin"), server.kv_value("n"))
}

/// The code of the test of two holds of one call. Job `c` waits for two answers (`wc`, `wc2`); the turn of each holds
/// the thread at a gate (`c1`, `c2`). Job `tx2` runs two transactions back to back: the first creates a note and stays
/// open at the gate `w1`, and its commit waits in the `beforeCommit` hook at the gate `hk`; the second stays open at the
/// gate `w2`. Job `a` marks its start.
fn two_holds_code() -> String {
    let (id, owner) = (ferrobase_data::test_id("h1"), ferrobase_data::test_id("alice"));
    format!(
        "hooks.beforeCommit('notes/notes', async () => {{ await __test.wait('hk') }})
jobs.define('c', async () => {{
    const first = __test.wait('wc').then(() => __test.block('c1'))
    const second = __test.wait('wc2').then(() => __test.block('c2'))
    await Promise.all([first, second])
    return 1
}})
jobs.define('tx2', async () => {{
    await db.transaction(async (tx) => {{ await tx.create('notes/notes', {{ id: '{id}', owner: '{owner}', private: false, title: 'h' }}); await __test.wait('w1') }})
    await db.transaction(async () => {{ await kv.get('n'); await __test.wait('w2') }})
    return 1
}})
jobs.define('a', () => {{ __test.mark('a'); return 1 }})
"
    )
}

/// Fix round 1 (G107, ruling R16). Job C runs; job T holds its first transaction open; job A waits, held back by T's
/// hold. T's commit waits in its `beforeCommit` hook, so the thread parks with T's first hold still set. Then C's turns
/// hold the thread from before the end of that hold to after T began its second transaction: the thread runs no start
/// while T has no hold. So T's second hold is the first thing that the thread sees. It is a new hold of the same call:
/// one start comes first, and A starts during T's second transaction. A hold known only by its call would read the
/// second hold as the first one, and A would wait for the end of T's whole chain.
#[test]
fn a_call_starts_between_two_transactions_of_one_call() {
    let runtime = tokio_runtime();
    let server = TxServer::start(&two_holds_code(), hold_settings(), HOUR);
    let pool = &server.pool;
    let gates: Vec<_> = ["c1", "c2"].iter().map(|name| pool.shared_gate_for_tests(0, name)).collect();
    pool.gate_hooks_for_tests("hk");
    let c = spawn_job(&runtime, pool, "c", HOUR);
    pool.wait_for_requests_for_tests("wait:wc2", 1);
    let t = spawn_job(&runtime, pool, "tx2", HOUR);
    pool.wait_for_requests_for_tests("wait:w1", 1);
    let a = spawn_job(&runtime, pool, "a", HOUR);
    wait_for_shared(pool, |counts| counts.begun_calls == 3);
    pool.open_for_tests("w1");
    // T's commit waits in its hook: its first hold is still set, and the thread parks with A held back.
    pool.wait_for_requests_for_tests("wait:hk", 1);
    pool.wait_for_shared_parked_for_tests(0);
    let before = pool.shared_loads_for_tests(0);
    pool.open_for_tests("wc");
    seen(pool, "block:c1");
    // The commit ends T's first hold; its answer comes, then the answer `wc2`.
    pool.open_for_tests("hk");
    pool.wait_for_shared_pending_for_tests(0, |pending| pending >= 2);
    pool.open_for_tests("wc2");
    pool.wait_for_shared_pending_for_tests(0, |pending| pending >= 3);
    gates[0].send(()).unwrap();
    // The drain took the answer of the commit (T began its second transaction) and holds the thread in C's turn.
    seen(pool, "block:c2");
    wait_for_shared(pool, |counts| counts.begun_transactions == 2);
    gates[1].send(()).unwrap();
    assert_eq!(job_result(&c, "C"), Ok("1".to_string()));
    pool.wait_for_requests_for_tests("wait:w2", 1);
    pool.wait_for_shared_parked_for_tests(0);
    assert_eq!(
        pool.shared_loads_for_tests(0),
        before.map(|loads| loads + 1),
        "A starts (its load) between T's two transactions, while T holds the second one"
    );
    pool.open_for_tests("w2");
    assert_eq!(job_result(&a, "A"), Ok("1".to_string()));
    assert_eq!(job_result(&t, "T"), Ok("1".to_string()));
}

/// The transactions of the forced-queue test.
const TX_CALLS: usize = 20;

/// The move of the clock during each load in the forced-queue test: more than half of the transaction limit (1 s), so
/// that two loads in one transaction pass the limit and one does not.
const LOAD_STEP: Duration = Duration::from_millis(600);

/// The code of the forced-queue test: each load takes the first gate `g<i>` that is still there and waits at it (the
/// first load of the thread runs before the test makes the gates); job `tx` does a `kv.get` and a `kv.set` in one
/// `db.transaction`, and gives "ok" or the code and the reason of its error.
const TX_BURST: &str = "for (let index = 1; index <= 20; index++) {
    try { __test.block(`g${index}`); break } catch {}
}
jobs.define('tx', async () => {
    try {
        await db.transaction(async () => { const n = (await kv.get('n')) ?? 0; await kv.set('n', n + 1) })
        return 'ok'
    } catch (error) {
        return [error?.code ?? 'error', error?.reason].filter(Boolean).join(':')
    }
})
";

/// G107, the deterministic form of the bar (ruling 5): 20 jobs on one shared thread, each with a `kv.get` and a
/// `kv.set` in one `db.transaction`, at the database's limit of 1 s. Each start is a load, and the clock moves 600 ms
/// during each load, so a transaction whose answers wait behind two loads passes its limit. The writer holds each
/// transaction before its begin until the test lets it go, during a load and after the move of the clock: so the
/// limit of each transaction starts at a known time, and the thread sees the hold of its call (the answer "begun" went
/// to the thread) before its next start. Expected: all 20 commit, no refusal, the counter is 20, no thread abandoned.
#[test]
fn twenty_transactions_behind_gated_loads_get_no_refusal() {
    let runtime = tokio_runtime();
    let second = Duration::from_secs(1);
    let settings = PoolSettings {
        guard_limits: HookLimits { db_transaction: second, db_transaction_wall: second, ..HookLimits::default() },
        // Each start is a load: no idle runtime.
        idle_runtimes: 0,
        ..shared_settings(1, 32)
    };
    let server = TxServer::start(TX_BURST, settings, Duration::from_secs(1));
    let pool = &server.pool;
    let gates: Vec<_> = (1..=TX_CALLS).map(|index| pool.shared_gate_for_tests(0, &format!("g{index}"))).collect();
    let (mut held, mut release) = server.db.hold_next_write_for_tests("transaction");
    let calls: Vec<_> = (0..TX_CALLS).map(|_| spawn_job(&runtime, pool, "tx", HOUR)).collect();
    let mut begun = 0;
    for (index, gate) in gates.iter().enumerate() {
        seen(pool, &format!("block:g{}", index + 1));
        if index == 0 {
            let all = u64::try_from(TX_CALLS).unwrap();
            wait_for_shared(pool, move |counts| counts.begun_calls == all);
        }
        server.timer.advance(LOAD_STEP);
        // A transaction that the writer holds a moment after this check goes at the next gate (or at the drop below).
        // The green result does not depend on when this check sees it: each limit starts after a move of the clock,
        // and the hold is set before the next start, so a transaction sees at most one load. The red at main (the red of
        // record) does depend on it: the first transactions see two loads or more only when they begin at a gate before
        // the next loads start.
        if held.try_recv().is_ok() {
            release.send(()).unwrap();
            begun += 1;
            wait_for_shared(pool, move |counts| counts.begun_transactions == begun);
            (held, release) = server.db.hold_next_write_for_tests("transaction");
        }
        gate.send(()).unwrap();
    }
    // The transactions after the last load begin with no hold; the clock no longer moves.
    drop((held, release));
    let mut results = BTreeMap::new();
    for call in &calls {
        let result = match job_result(call, "tx") {
            Ok(text) => text,
            Err(error) => format!("{error:?}"),
        };
        *results.entry(result).or_insert(0usize) += 1;
    }
    assert_eq!(
        (results, server.kv_value("n"), pool.counts().abandoned),
        (BTreeMap::from([("\"ok\"".to_string(), TX_CALLS)]), Some("20".to_string()), 0),
        "each transaction commits: no transaction_closed or other refusal, the counter is 20, no thread is abandoned"
    );
}

/// The bundle of the reuse tests: the job `count-<gate>` adds one to the module counter `n` of its runtime, waits at
/// its gate, and gives `n`. A gate stays open after the test opens it, so each round has its own gate: the two calls of
/// a round then run at one time on two runtimes.
const COUNT: &str = "for (const gate of ['r1', 'r2']) {
    jobs.define(`count-${gate}`, async () => { globalThis.n = (globalThis.n ?? 0) + 1; await __test.wait(gate); return globalThis.n })
}
";

/// Two rounds of two calls at one time on one shared thread of 4 places that keeps 1 idle runtime; gives the sorted
/// results of round 2.
fn second_round_with(always_reuse_runtimes: bool) -> Vec<String> {
    let runtime = tokio_runtime();
    let settings = PoolSettings { idle_runtimes: 1, always_reuse_runtimes, ..shared_settings(1, 4) };
    let (pool, _timer) = support::pool_timed(COUNT, settings);
    let mut rounds = Vec::new();
    for gate in ["r1", "r2"] {
        let calls: Vec<_> = (0..2).map(|_| spawn_job(&runtime, &pool, &format!("count-{gate}"), HOUR)).collect();
        pool.wait_for_requests_for_tests(&format!("wait:{gate}"), 2);
        pool.open_for_tests(gate);
        let mut results: Vec<String> = calls.iter().map(|call| job_result(call, gate).unwrap()).collect();
        results.sort();
        rounds.push(results);
    }
    assert_eq!((rounds.len(), pool.counts().abandoned), (2, 0), "two rounds, and no thread is abandoned");
    rounds.swap_remove(1)
}

/// G105 (e). With `always_reuse_runtimes`, the thread keeps both runtimes of round 1 (not only `idle_runtimes`, 1), so
/// each call of round 2 gets a kept runtime and sees the counter of an earlier call.
#[test]
fn with_always_reuse_every_clean_runtime_is_kept() {
    assert_eq!(second_round_with(true), ["2", "2"], "each call of round 2 runs in a kept runtime of round 1");
}

/// G105 (e). The idle runtimes that the pool reports (`idle_runtimes_for_tests`, which `idleRuntimes` of the live state
/// of the binary reads) are those that each thread keeps: every place with `always_reuse_runtimes`, else
/// `idle_runtimes`.
#[test]
fn the_reported_idle_runtimes_are_those_that_a_thread_keeps() {
    for (always_reuse_runtimes, kept) in [(false, 1), (true, 4)] {
        let settings = PoolSettings { idle_runtimes: 1, always_reuse_runtimes, ..shared_settings(1, 4) };
        let (pool, _timer) = support::pool_timed(COUNT, settings);
        assert_eq!(pool.idle_runtimes_for_tests(), kept, "always_reuse_runtimes: {always_reuse_runtimes}");
    }
}

/// The twin: with no flag, the thread keeps 1 runtime of round 1, so one call of round 2 gets a new runtime.
#[test]
fn without_always_reuse_only_the_idle_runtimes_are_kept() {
    assert_eq!(second_round_with(false), ["1", "2"], "one kept runtime, and one new runtime");
}
