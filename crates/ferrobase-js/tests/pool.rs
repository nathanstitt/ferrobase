//! The write runtimes of the pool (docs/specs/2026-12-06-js-runtime-3-design.md, sections 7.1, 7.4, 7.5 and 8.3;
//! Task 12): leases, the queue in arrival order, recreation, a slot whose thread ended, and the drop of the pool.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. A test waits on
//! `Pool::wait_for_counts`, on a channel, or on the result of a call. Each pool runs on a held timer: a test about a
//! limit moves the timer past it. `HANG_GUARD` is a failure path only.
use crate::support;

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use ferrobase_data::{Busy, HookError, HookSession, HookTimer, TimeoutKind, TxRequest};
use ferrobase_js::{EngineCounts, Lease, LoadError, Pool, PoolError, PoolSettings, RuntimeSettings};
use support::{
    CallUntil, MemoryTx, before_create, call_on_thread, collect_events, far, guard_at, note, on_thread, pool_schema, pool_settings,
    pool_timed, pool_with, seen, within_guard,
};

/// The message of a rejection, or a failure of the test.
fn rejected(result: Result<ferrobase_data::HookReply, HookError>) -> String {
    match result {
        Err(HookError::Rejected { message, .. }) => message,
        other => panic!("expected a rejection, got {other:?}"),
    }
}

/// The count of a guard that rejects with `String(++count)`, on `lease`.
fn count_on(lease: &mut Lease) -> String {
    rejected(lease.call_until(guard_at(0, note("n", "x")), &mut MemoryTx::default(), far()))
}

/// A bundle whose guard 0 rejects with its count, and whose guard 1 never ends.
const COUNTER: &str = "let count = 0
hooks.guard('notes/notes', 'create', () => { throw rejectWith('count', String(++count)) })
hooks.guard('notes/notes', 'update', () => { __test.mark('loop'); for (;;) {} })
";

/// A lease for the test; a refusal fails it.
fn lease(pool: &Arc<Pool>) -> Lease {
    pool.lease().unwrap_or_else(|Busy| panic!("the pool gave no lease"))
}

#[test]
fn module_level_state_stays_on_one_write_runtime() {
    let pool = pool_with(COUNTER, pool_settings(2));
    let mut first = lease(&pool);
    let mut second = lease(&pool);
    assert_eq!(count_on(&mut first), "1");
    assert_eq!(count_on(&mut first), "2");
    assert_eq!(count_on(&mut second), "1", "the second runtime has its own module state");
    assert_eq!(count_on(&mut first), "3");
}

#[test]
fn two_runtimes_with_different_tables_refuse_the_bundle() {
    let body = "jobs.define(crypto.randomUUID(), () => {})\n";
    let result = Pool::start(support::bundle(&format!("{}{body}", support::POOL_PRELUDE)), Arc::new(pool_schema()), pool_settings(2));
    match result {
        Err(PoolError::Load(LoadError::RegistrationDiffers)) => {}
        Err(other) => panic!("expected registration_differs, got {other}"),
        Ok(_) => panic!("the pool started with two different tables"),
    }
}

/// The settings with a queue limit and a queue wait.
fn queued(write_runtimes: usize, queue_limit: usize, queue_wait: Duration) -> PoolSettings {
    PoolSettings { queue_limit, queue_wait, ..pool_settings(write_runtimes) }
}

/// Takes a lease on a new thread and gives a receiver of its result.
fn lease_on_thread(pool: &Arc<Pool>) -> Receiver<Result<Lease, Busy>> {
    let pool = pool.clone();
    on_thread(move || pool.lease())
}

#[test]
fn a_write_session_beyond_the_queue_limit_is_busy_at_once() {
    let pool = pool_with(COUNTER, queued(2, 1, Duration::from_secs(3600)));
    let held = [lease(&pool), lease(&pool)];
    let third = lease_on_thread(&pool);
    pool.wait_for_counts(|counts| counts.waiting_sessions == 1);
    // The fourth runs on a thread too, so that a pool that makes it wait fails at the hang guard and does not block.
    let fourth = lease_on_thread(&pool);
    assert!(matches!(within_guard(&fourth, "the answer of the fourth lease"), Err(Busy)), "the fourth session waited");
    assert_eq!(pool.counts().waiting_sessions, 1);
    let [first, _second] = held;
    drop(first);
    let mut granted = within_guard(&third, "the grant of the third lease").unwrap_or_else(|Busy| panic!("the third session got no lease"));
    assert_eq!(count_on(&mut granted), "1");
}

/// Review 4 of 3a, item 5: a full queue logs one `runtime_queue_full` for each period of the pool's timer, with the
/// count of the writes that it refused since the event before. The held timer moves only when the test moves it: the
/// count, not the time, decides what the test sees. Mutation: one event for each refusal (the code before the fix) →
/// 5 events in the first period.
#[test]
fn a_full_queue_logs_one_event_for_each_period_with_the_count_of_refused_writes() {
    let events = collect_events();
    let (pool, timer) = pool_timed(COUNTER, queued(2, 0, Duration::from_secs(3600)));
    let _held = [lease(&pool), lease(&pool)];
    for _ in 0..5 {
        assert!(matches!(pool.lease(), Err(Busy)));
    }
    let full = || events.named("runtime_queue_full");
    assert_eq!(full().len(), 1, "{:?}", full());
    assert_eq!(full()[0].field("refused"), Some("1"), "the first refusal logs at once");
    // Within the period: counted, not logged.
    timer.advance(ferrobase_js::QUEUE_FULL_LOG_PERIOD - Duration::from_millis(1));
    assert!(matches!(pool.lease(), Err(Busy)));
    assert_eq!(full().len(), 1, "{:?}", full());
    // At the end of the period: one event with the refusals since the first event (4, then 1). The tick of the pool's
    // timer can log it, so the test waits for that event before the next refusal: a refusal that came first would log
    // the count itself, with itself in it, and the count would depend on which thread ran first.
    timer.advance(Duration::from_millis(1));
    pool.wake_limits_for_tests();
    pool.wait_for_queue_full_logs_for_tests(2);
    assert_eq!(full()[1].field("refused"), Some("5"), "{:?}", full());
    // The refusal after it starts a new period: counted, not logged.
    assert!(matches!(pool.lease(), Err(Busy)));
    assert_eq!(full().len(), 2, "{:?}", full());
}

/// Review 5 of 3a, item 7: a burst of refusals with no later refusal logs its count at the next tick of the pool's
/// timer after its period, and the count of a period that has not ended is logged when the pool stops. The timer is
/// held: the test moves it and wakes the pool. Mutation: count the refusals only at the next refusal (the code before
/// the fix) → the second event never comes, and the stop logs nothing.
#[test]
fn a_burst_of_refusals_logs_its_count_after_its_period_and_at_the_stop() {
    let events = collect_events();
    let (pool, timer) = pool_timed(COUNTER, queued(2, 0, Duration::from_secs(3600)));
    let held = [lease(&pool), lease(&pool)];
    for _ in 0..3 {
        assert!(matches!(pool.lease(), Err(Busy)));
    }
    let full = || events.named("runtime_queue_full");
    assert_eq!(full().len(), 1, "{:?}", full());
    timer.advance(ferrobase_js::QUEUE_FULL_LOG_PERIOD);
    pool.wake_limits_for_tests();
    pool.wait_for_queue_full_logs_for_tests(2);
    assert_eq!(full()[1].field("refused"), Some("2"), "{:?}", full());
    // A second burst; the pool stops before its period ends.
    for _ in 0..4 {
        assert!(matches!(pool.lease(), Err(Busy)));
    }
    assert_eq!(full().len(), 2, "{:?}", full());
    drop(held);
    drop(pool);
    assert_eq!(full().len(), 3, "{:?}", full());
    assert_eq!(full()[2].field("refused"), Some("4"), "{:?}", full());
}

#[test]
fn waiting_sessions_get_a_runtime_in_arrival_order() {
    let pool = pool_with(COUNTER, queued(2, 10, Duration::from_secs(3600)));
    let mut held = vec![lease(&pool), lease(&pool)];
    let (grants, granted) = std::sync::mpsc::channel();
    let mut releases = Vec::new();
    for number in 1..=3 {
        let (waiter, grants) = (pool.clone(), grants.clone());
        let (release, released) = std::sync::mpsc::channel::<()>();
        releases.push(release);
        ferrobase_log::spawn_thread(move || {
            let lease = waiter.lease();
            let _ = grants.send((number, lease.is_ok()));
            // The lease is held until the test releases it, so that each grant comes from one release.
            let _ = released.recv();
            drop(lease);
        });
        pool.wait_for_counts(|counts| counts.waiting_sessions == number);
    }
    held.remove(0);
    assert_eq!(within_guard(&granted, "the first grant"), (1, true));
    held.remove(0);
    assert_eq!(within_guard(&granted, "the second grant"), (2, true));
    releases[0].send(()).unwrap();
    assert_eq!(within_guard(&granted, "the third grant"), (3, true));
}

#[test]
fn a_session_that_waits_longer_than_the_queue_wait_is_busy() {
    let wait = Duration::from_millis(20);
    let (pool, timer) = pool_timed(COUNTER, queued(2, 10, wait));
    let held = [lease(&pool), lease(&pool)];
    let third = lease_on_thread(&pool);
    pool.wait_for_counts(|counts| counts.waiting_sessions == 1);
    timer.advance(wait);
    pool.wake_limits_for_tests();
    assert!(matches!(within_guard(&third, "the end of the wait"), Err(Busy)), "a session got a lease while each runtime was held");
    assert_eq!(pool.counts().waiting_sessions, 0, "the session that gave up left the queue");
    drop(held);
    let mut free = lease(&pool);
    assert_eq!(count_on(&mut free), "1");
}

#[test]
fn a_recreated_runtime_has_fresh_state_and_the_next_call_works() {
    let (pool, timer) = pool_timed(COUNTER, pool_settings(1));
    let mut session = lease(&pool);
    assert_eq!(count_on(&mut session), "1");
    assert_eq!(count_on(&mut session), "2");
    let mut update = guard_at(1, note("n", "x"));
    update.operation = Some(ferrobase_data::Operation::Update);
    let limit = Duration::from_millis(30);
    let running = call_on_thread(session, update, MemoryTx::default(), timer.now() + limit);
    seen(&pool, "mark:loop");
    timer.advance(limit);
    let (timed_out, mut session, _) = within_guard(&running, "the end of the loop");
    assert_eq!(timed_out, Err(HookError::Timeout(TimeoutKind::Wall)));
    // The runtime thread serves its mailbox in order: this call runs after the end of the call that timed out, so on
    // the runtime that was made again.
    assert_eq!(count_on(&mut session), "1", "the module state of the runtime before the time-out is gone");
    drop(session);
    assert_eq!(pool.counts().write_recreations, 1);
}

#[test]
fn a_runtime_whose_thread_ended_is_started_again_at_the_next_lease() {
    let pool = pool_with(COUNTER, pool_settings(2));
    // The first lease of a pool takes the first slot.
    let mut session = lease(&pool);
    pool.panic_runtime_for_tests(0);
    let failed = session.call_until(guard_at(0, note("n", "x")), &mut MemoryTx::default(), far());
    assert!(matches!(failed, Err(HookError::Failed(_))), "the call on a thread that ended gave {failed:?}");
    drop(session);
    let (first, second) = (lease_on_thread(&pool), lease_on_thread(&pool));
    let mut first = within_guard(&first, "the first lease after the restart").unwrap_or_else(|Busy| panic!("no first lease"));
    let mut second = within_guard(&second, "the second lease after the restart").unwrap_or_else(|Busy| panic!("no second lease"));
    assert_eq!(count_on(&mut first), "1");
    assert_eq!(count_on(&mut second), "1");
}

#[test]
fn dropping_the_pool_stops_a_call_that_runs() {
    let counts = EngineCounts::new();
    let settings = PoolSettings { counts: counts.clone(), ..pool_settings(1) };
    let pool = pool_with("hooks.before('notes/notes', 'create', () => { __test.mark('looping'); for (;;) {} })\n", settings);
    let (seen, looping) = std::sync::mpsc::channel();
    let mut session = lease(&pool);
    let call = on_thread(move || {
        let mut tx = MemoryTx::with_seen(seen);
        session.call_until(before_create(note("n", "x")), &mut tx, far())
    });
    assert_eq!(within_guard(&looping, "the start of the loop"), "mark:looping");
    drop(pool);
    let result = within_guard(&call, "the end of the call after the drop of the pool");
    assert!(matches!(result, Err(HookError::Timeout(_) | HookError::Failed(_))), "the call gave {result:?}");
    assert_eq!(counts.abandoned(), 0, "the drop abandoned a thread");
}

#[test]
fn a_floating_promise_makes_no_write_after_the_call_ended() {
    // The threads of the pool log to the subscriber of the thread that starts the pool.
    let events = collect_events();
    let pool = pool_with(
        r"
        hooks.before('notes/notes', 'create', async ({ record }) => {
            if (record.title === 'second') await __test.wait('update:' + record.title)
            else __test.wait('update:' + record.title) // no await
        })
    ",
        pool_settings(1),
    );
    let text_of = |request: &TxRequest| match request {
        TxRequest::Sql { text, .. } => text.clone(),
        other => format!("{other:?}"),
    };
    let (reply, requests) = {
        let mut lease = pool.lease().unwrap();
        let mut tx = MemoryTx::default();
        let reply = lease.call_until(before_create(note("n1", "first")), &mut tx, far());
        (reply, tx.requests())
    };
    assert!(reply.is_ok(), "{reply:?}");
    // The request of the promise that the hook did not await is never sent: the hook ended in its turn (spec 7.3).
    assert!(requests.is_empty(), "{requests:?}");
    assert_eq!(events.named("floating_promise").len(), 1);
    assert_eq!(pool.counts().write_recreations, 1);
    // A late request finds no server: the lease is gone, and the transaction (here the map) does not change. The
    // second call awaits its request, so its server sees the request of the second call only.
    let mut tx = MemoryTx::default();
    pool.lease().unwrap().call_until(before_create(note("n2", "second")), &mut tx, far()).unwrap();
    let seen: Vec<String> = tx.requests().iter().map(text_of).collect();
    assert_eq!(seen, ["wait:update:second"], "the second call saw a request of the first");
}

#[test]
fn a_batch_gets_a_session_only_when_a_hook_can_run() {
    use ferrobase_data::{Op, ServerCode};
    let insert = || vec![Op::Insert { collection: support::notes(), row: note("n", "x") }];
    let update = || vec![Op::Update { collection: support::notes(), id: ferrobase_data::test_id("n").into(), set: note("n", "y") }];
    let guarded = pool_with("hooks.guard('notes/notes', 'update', () => {})\n", pool_settings(1));
    assert!(guarded.session(&insert()).unwrap_or_else(|Busy| panic!("busy")).is_none(), "an insert with no hook got a session");
    assert!(guarded.session(&update()).unwrap_or_else(|Busy| panic!("busy")).is_some(), "an update with a guard got no session");
    let before = pool_with("hooks.before('notes/notes', 'create', () => {})\n", pool_settings(1));
    assert!(before.session(&insert()).unwrap_or_else(|Busy| panic!("busy")).is_some(), "an insert with a before hook got no session");
    let committed = pool_with("hooks.beforeCommit('notes/notes', () => {})\n", pool_settings(1));
    assert!(committed.session(&update()).unwrap_or_else(|Busy| panic!("busy")).is_some(), "a beforeCommit hook gave no session");
    // A bundle with an `after` hook needs a server session (review 8 of 3a, item 3): two write runtimes.
    let after = pool_with("hooks.after('notes/notes', 'create', () => {})\n", pool_settings(2));
    assert!(after.session(&insert()).unwrap_or_else(|Busy| panic!("busy")).is_none(), "an after hook gave a session");
}

#[test]
fn settings_that_cannot_work_refuse_the_start() {
    let settings = PoolSettings { shared_threads: 1, shared_thread_memory_bytes: 1024, ..pool_settings(1) };
    match Pool::start(support::bundle(""), Arc::new(pool_schema()), settings) {
        Err(PoolError::Settings(text)) => {
            assert!(text.contains("shared_thread_memory_bytes") && text.contains("shared_call_memory_bytes"), "{text}");
        }
        Err(other) => panic!("expected a settings error, got {other}"),
        Ok(_) => panic!("the pool started with no place on its shared threads"),
    }
    let defaults = PoolSettings::default();
    assert_eq!(defaults.places_of_a_thread(), 102);
    assert!(defaults.write_runtimes >= 2 && defaults.shared_threads >= 1 && defaults.server_sessions >= 1);
}

/// g123: a memory limit of 0 means no limit to QuickJS and gives the reads of a call no default byte bound, so the pool
/// refuses it at the start, also with no shared thread.
#[test]
fn a_memory_limit_of_0_refuses_the_start() {
    let runtime = RuntimeSettings { memory_bytes: 0, ..RuntimeSettings::default() };
    let cases = [
        ("runtime.memory_bytes", PoolSettings { runtime, ..pool_settings(1) }),
        ("shared_call_memory_bytes", PoolSettings { shared_threads: 0, shared_call_memory_bytes: 0, ..pool_settings(1) }),
    ];
    for (name, settings) in cases {
        match Pool::start(support::bundle(""), Arc::new(pool_schema()), settings) {
            Err(PoolError::Settings(text)) => assert!(text.contains(&format!("{name} is 0")), "{text}"),
            Err(other) => panic!("expected a settings error for {name}, got {other}"),
            Ok(_) => panic!("the pool started with {name} of 0"),
        }
    }
}

#[test]
fn the_table_of_a_lease_is_the_table_of_the_pool() {
    let pool = pool_with(COUNTER, pool_settings(1));
    let session = lease(&pool);
    assert_eq!(session.table(), &pool.registrations().hooks);
    assert_eq!(session.table().guard.values().map(Vec::len).sum::<usize>(), 2);
}

/// A transaction server that panics: the writer catches a panic of the session ("a panic fails only its batch").
struct Panics;

impl ferrobase_data::TxServer for Panics {
    fn serve(&mut self, _request: TxRequest, _session: &mut dyn HookSession) -> ferrobase_data::TxReply {
        panic!("the transaction server of the test panics")
    }
}

/// Task 12 fix round 1, finding 1: a panic that unwinds through `Lease::call` cuts the call, so the call does not
/// hold its write runtime for good; the next lease of the slot works, and the runtime is made again.
#[test]
fn a_panic_that_unwinds_through_a_call_cuts_the_call() {
    let pool = pool_with(
        "hooks.guard('notes/notes', 'create', () => {})\nhooks.before('notes/notes', 'create', async () => { await __test.wait('x') })\n",
        pool_settings(1),
    );
    let mut session = lease(&pool);
    let call = support::before_at(1, note("n", "a"));
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| session.call_until(call, &mut Panics, far())));
    assert!(caught.is_err(), "the panic of the server did not unwind through the call");
    drop(session);
    // A runtime that the call still holds makes this call end at the hang guard of the held wait.
    let next = lease(&pool).call_until(guard_at(0, note("m", "b")), &mut MemoryTx::default(), far());
    assert_eq!(next, Ok(ferrobase_data::HookReply::Done), "the next lease of the slot did not get its runtime");
    assert_eq!(pool.counts().write_recreations, 1, "the cut call did not make its runtime again");
}

/// Ruling 16 of user-sql-read: the pool cuts a route memory of the bundle above `call_memory_max_bytes` to it, with one
/// `error` line that names the package, at the start and at a swap; a value at the maximum stays, and the cut never
/// stops the start. The bundle that the pool serves has the cut value.
#[test]
fn a_route_memory_above_the_maximum_is_cut_with_one_error() {
    const MIB: usize = 1024 * 1024;
    let notes = ferrobase_data::PackageName::parse("notes").unwrap();
    let raised = |memory: usize| {
        let mut raised = support::bundle(&format!("{}{}", support::POOL_PRELUDE, "jobs.define('ok', () => 'ok')\n"));
        raised.route_memory.insert(notes.clone(), memory);
        raised
    };
    let settings = PoolSettings { call_memory_max_bytes: 256 * MIB, ..support::shared_settings(1, 128) };
    // The pool logs to the dispatcher of its start, also at a swap.
    let log = ferrobase_testlog::Capturing::start();
    let pool = Pool::start_with_timer(raised(512 * MIB), Arc::new(pool_schema()), settings, support::TestTimer::held())
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    assert_eq!(pool.current_bundle().route_memory.get(&notes), Some(&(256 * MIB)));
    let cut = log.named("route_memory_cut");
    assert_eq!(cut.len(), 1, "{:?}", log.all());
    assert_eq!((cut[0].level, cut[0].field("package")), (tracing::Level::ERROR, Some("notes")), "{:?}", cut[0]);
    pool.swap(raised(256 * MIB)).unwrap_or_else(|error| panic!("the swap failed: {error}"));
    assert_eq!(pool.current_bundle().route_memory.get(&notes), Some(&(256 * MIB)));
    assert_eq!(log.named("route_memory_cut").len(), 1, "a value at the maximum is kept");
    pool.swap(raised(1024 * MIB)).unwrap_or_else(|error| panic!("the swap failed: {error}"));
    assert_eq!(log.named("route_memory_cut").len(), 2, "a swap cuts too");
    assert_eq!(pool.current_bundle().route_memory.get(&notes), Some(&(256 * MIB)));
}

/// A thread memory that is not a whole number of places (72 MiB: 3 places of 20 MiB, the call memory and the growth cap,
/// and 12 MiB more): the pool cuts a route memory to the call memory of the whole places (48 MiB), so a route call of
/// the most memory fits one thread.
#[test]
fn a_route_memory_is_cut_to_the_whole_places_of_a_thread() {
    const MIB: usize = 1024 * 1024;
    let notes = ferrobase_data::PackageName::parse("notes").unwrap();
    let mut raised = support::bundle(&format!("{}{}", support::POOL_PRELUDE, "jobs.define('ok', () => 'ok')\n"));
    raised.route_memory.insert(notes.clone(), 72 * MIB);
    let settings = PoolSettings { shared_thread_memory_bytes: 72 * MIB, ..support::shared_settings(1, 4) };
    let log = ferrobase_testlog::Capturing::start();
    let pool = Pool::start_with_timer(raised, Arc::new(pool_schema()), settings, support::TestTimer::held())
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    assert_eq!(pool.current_bundle().route_memory.get(&notes), Some(&(48 * MIB)));
    assert_eq!(log.named("route_memory_cut").len(), 1, "{:?}", log.all());
}
