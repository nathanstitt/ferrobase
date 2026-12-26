//! The hook limits count CPU time (docs/specs/2026-12-06-js-runtime-3-design.md, sections 8.7 and 8.9; the plan of hook
//! limits that count CPU time, rulings 2, 8 and 13): the engine ends a hook call at its CPU budget, the wall end stays
//! as a backstop, the serves of the requests of a call charge their CPU time to the outermost call of its chain once,
//! and the guards count CPU time.
//!
//! Test rules: no sleep and no bound of time except `HANG_GUARD`. A test of CPU time spent in JS uses `SystemTimer`
//! and a small budget, so its outcome does not depend on the load of the machine. A test of time off the CPU uses a held
//! test timer: the wall clock moves with `advance_wall`, the CPU clock of a serving thread with `advance_cpu_of`.
use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use ferrobase_data::{
    HookCall, HookDeadline, HookError, HookInput, HookLimits, HookOutcome, HookReply, HookSession, HookTimer, Limit, Op, OpKind, Operation,
    RecordChange, RowId, ServerCode, SystemTimer, TimeoutKind, WriteError, test_id,
};
use ferrobase_js::{EngineCounts, Lease, Pool, PoolSettings};
use support::{
    MemoryTx, Nest, POOL_PRELUDE, TestTimer, alice, before_at, before_commit_at, before_create, bundle, far, note, notes, on_thread,
    pool_schema, pool_settings, pool_timed, seen, within_guard,
};

/// The name of the thread that serves the requests of a hook in a test with a moved CPU clock: in these tests the
/// thread that calls `Lease::call` serves them (there is no writer).
const SERVING: &str = "hook-cpu-serving";

/// A CPU budget that a hook of a test uses up.
const SHORT: Duration = Duration::from_millis(30);

/// A wall end that no test reaches on a held timer, unless it moves the timer that far.
const WALL: Duration = Duration::from_secs(3600);

fn lease(pool: &Arc<Pool>) -> Lease {
    pool.lease().unwrap_or_else(|_| panic!("the pool gave no lease"))
}

/// A pool for `POOL_PRELUDE` + `body` with `settings` on the real clocks of `SystemTimer`.
fn system_pool(body: &str, settings: PoolSettings) -> Arc<Pool> {
    let timer: Arc<dyn HookTimer> = Arc::new(SystemTimer);
    match Pool::start_with_timer(bundle(&format!("{POOL_PRELUDE}{body}")), Arc::new(pool_schema()), settings, timer) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    }
}

/// Runs `call` of `session` on `tx` with `deadline` on a new thread named `SERVING`, which serves the requests of the
/// call. The receiver gets the outcome and the server.
fn call_serving(mut session: Lease, call: HookCall, mut tx: MemoryTx, deadline: HookDeadline) -> Receiver<(HookOutcome, MemoryTx)> {
    let (sender, receiver) = std::sync::mpsc::channel();
    ferrobase_log::thread(SERVING)
        .spawn(move || {
            let outcome = session.call(call, &mut tx, deadline);
            drop(session);
            let _ = sender.send((outcome, tx));
        })
        .unwrap();
    receiver
}

#[test]
fn a_hook_that_runs_on_the_cpu_ends_at_its_cpu_budget() {
    let pool = system_pool("hooks.before('notes/notes', 'create', () => { for (;;) {} })\n", pool_settings(1));
    let budget = Duration::from_millis(20);
    // The wall end is the hang guard: only the CPU budget can end the loop in a passing run.
    let outcome =
        lease(&pool).call(before_create(note("n", "x")), &mut MemoryTx::default(), HookDeadline { cpu: Some(budget), wall: far() });
    assert_eq!(outcome.reply, Err(HookError::Timeout(TimeoutKind::Cpu)));
    assert!(outcome.cpu >= budget, "the call used {:?} of CPU time, less than its budget", outcome.cpu);
}

/// A zero CPU budget refuses the call before it starts (fail closed): the runtime gets no call, so it is not made
/// again. A call that the engine started would end at its budget at the start of its first turn, and its runtime
/// would be made again.
#[test]
fn a_call_with_a_zero_cpu_budget_is_refused_before_it_starts() {
    let (pool, timer) = pool_timed("hooks.before('notes/notes', 'create', () => {})\n", pool_settings(1));
    let recreations = pool.counts().write_recreations;
    let deadline = HookDeadline { cpu: Some(Duration::ZERO), wall: timer.now() + WALL };
    let outcome = lease(&pool).call(before_create(note("n", "x")), &mut MemoryTx::default(), deadline);
    assert_eq!(outcome.reply, Err(HookError::Timeout(TimeoutKind::Cpu)));
    assert_eq!(pool.counts().write_recreations, recreations, "the runtime got the call");
}

#[test]
fn a_hook_that_waits_off_the_cpu_past_its_cpu_budget_ends_ok() {
    let (pool, timer) = pool_timed("hooks.before('notes/notes', 'create', async () => { await __test.wait('g') })\n", pool_settings(1));
    pool.gate_hooks_for_tests("g");
    let deadline = HookDeadline { cpu: Some(SHORT), wall: timer.now() + WALL };
    let running = call_serving(lease(&pool), before_create(note("n", "x")), MemoryTx::default(), deadline);
    seen(&pool, "wait:g");
    timer.advance_wall(SHORT * 2);
    pool.open_for_tests("g");
    let (outcome, _) = within_guard(&running, "the end of the call");
    assert!(matches!(outcome.reply, Ok(HookReply::Record(_))), "{:?}", outcome.reply);
    assert_eq!(outcome.cpu, Duration::ZERO, "the wait used no CPU time");
}

/// A call that settles in a turn that used up its CPU budget, with no poll of the interrupt handler past the end, ends
/// at its budget at the end of the turn: the engine does not give a result past the budget. The `Used` event comes
/// just before the end.
#[test]
fn a_call_that_settles_past_its_cpu_budget_ends_at_its_budget() {
    let timer = TestTimer::new();
    let thread = support::start(
        "import { hooks } from 'ferrobase:server'\nhooks.before('notes/notes', 'create', () => { __test.block('b') })\n",
        ferrobase_js::RuntimeKind::Write,
        timer.clone(),
    );
    let gate = support::Gate::new(&thread, "b");
    let mut driver = support::Driver::new(timer.clone());
    let mut call = driver.call(
        1,
        None,
        ferrobase_js::CallTarget::Hook { kind: ferrobase_data::HookKind::Before, index: 0 },
        "{\"record\":{}}",
        driver.far(),
    );
    call.cpu = Some(SHORT);
    assert!(thread.begin(call).is_ok());
    driver.started(1);
    assert_eq!(driver.request(1).1, "block:b");
    // The turn is held in JS: the CPU clock of the runtime thread moves by the budget.
    timer.advance(SHORT);
    gate.open();
    assert_eq!(driver.next(1), Some(ferrobase_js::CallEvent::Used { cpu: SHORT }));
    assert_eq!(driver.ended(1), ferrobase_js::CallEnd::Timeout(ferrobase_js::TimeoutOf::Cpu));
}

/// A call with no CPU budget (the data step of a migration) that settles in a turn that ran past its wall end, with no
/// poll of the interrupt handler past it, ends with its result: the check at the end of a turn is for calls with a CPU
/// budget only, so the data step keeps the end it had before the hook limits counted CPU time.
#[test]
fn a_call_with_no_cpu_budget_that_settles_past_its_wall_end_ends_with_its_result() {
    let timer = TestTimer::new();
    let thread = support::start(
        "import { hooks } from 'ferrobase:server'\nhooks.before('notes/notes', 'create', () => { __test.block('b') })\n",
        ferrobase_js::RuntimeKind::Write,
        timer.clone(),
    );
    let gate = support::Gate::new(&thread, "b");
    let mut driver = support::Driver::new(timer.clone());
    let wall = Duration::from_secs(1);
    let target = ferrobase_js::CallTarget::Hook { kind: ferrobase_data::HookKind::Before, index: 0 };
    let call = driver.call(1, None, target, "{\"record\":{}}", timer.now() + wall);
    assert_eq!(call.cpu, None);
    assert!(thread.begin(call).is_ok());
    driver.started(1);
    assert_eq!(driver.request(1).1, "block:b");
    // The turn is held in JS while the wall clock passes the end.
    timer.advance_wall(wall);
    gate.open();
    let end = driver.ended(1);
    assert!(matches!(end, ferrobase_js::CallEnd::Done { .. }), "the call did not end with its result: {end:?}");
}

#[test]
fn a_hook_that_waits_past_its_wall_end_ends_with_the_wall_end() {
    let (pool, timer) =
        pool_timed("hooks.before('notes/notes', 'create', async () => { await __test.wait('g'); __test.mark('ran') })\n", pool_settings(1));
    pool.gate_hooks_for_tests("g");
    let wall = Duration::from_secs(1);
    let deadline = HookDeadline { cpu: Some(SHORT), wall: timer.now() + wall };
    let running = call_serving(lease(&pool), before_create(note("n", "x")), MemoryTx::default(), deadline);
    seen(&pool, "wait:g");
    // On a held timer the lease waits on: the engine ends the call at the start of the turn of the answer.
    timer.advance_wall(wall);
    pool.open_for_tests("g");
    let (outcome, _) = within_guard(&running, "the end of the call");
    assert_eq!(outcome.reply, Err(HookError::Timeout(TimeoutKind::Wall)));
    assert!(!pool.requests_for_tests().contains(&"mark:ran".to_string()), "JS of the call ran after its wall end");
}

#[test]
fn the_cpu_time_of_a_serve_is_charged_to_the_call() {
    let (pool, timer) =
        pool_timed("hooks.before('notes/notes', 'create', async () => { await __test.wait('g'); __test.mark('ran') })\n", pool_settings(1));
    pool.gate_hooks_for_tests("g");
    let deadline = HookDeadline { cpu: Some(SHORT), wall: timer.now() + WALL };
    let running = call_serving(lease(&pool), before_create(note("n", "x")), MemoryTx::default(), deadline);
    // The gate holds the serve on the serving thread: its CPU clock moves by the budget.
    seen(&pool, "wait:g");
    timer.advance_cpu_of(SERVING, SHORT);
    pool.open_for_tests("g");
    let (outcome, _) = within_guard(&running, "the end of the call");
    assert_eq!(outcome.reply, Err(HookError::Timeout(TimeoutKind::Cpu)));
    assert_eq!(outcome.cpu, SHORT);
    // The start of the turn of the answer checks the budget before any JS.
    assert!(!pool.requests_for_tests().contains(&"mark:ran".to_string()), "JS of the call ran after its CPU budget");
}

/// The call sends two requests in one turn and settles on the answer of the first while the lease serves the second
/// (a `Floating` end, which is `Ok`). The engine drops the answer of the second with its charge; the CPU time of the
/// call still counts that serve, because the lease adds the charges that it sent.
#[test]
fn the_charge_of_a_serve_whose_answer_is_dropped_counts_in_the_cpu_time_of_the_call() {
    let (pool, timer) = pool_timed(
        "hooks.before('notes/notes', 'create', async () => { const first = __test.wait('first'); __test.wait('second'); await first })\n",
        pool_settings(1),
    );
    pool.gate_hooks_for_tests("first");
    pool.gate_hooks_for_tests("second");
    let deadline = HookDeadline { cpu: Some(WALL), wall: timer.now() + WALL };
    let running = call_serving(lease(&pool), before_create(note("n", "x")), MemoryTx::default(), deadline);
    seen(&pool, "wait:first");
    pool.open_for_tests("first");
    // The serve of the second request holds the serving thread: its CPU clock moves while the call settles.
    seen(&pool, "wait:second");
    timer.advance_cpu_of(SERVING, SHORT);
    pool.open_for_tests("second");
    let (outcome, _) = within_guard(&running, "the end of the call");
    assert!(matches!(outcome.reply, Ok(HookReply::Record(_))), "{:?}", outcome.reply);
    assert_eq!(outcome.cpu, SHORT);
}

/// The outer `before` hook of a create (index 0) waits for the nested call; the nested `before` hook of an update
/// (index 1) waits at the gate `inner`. Gives the pool, the timer and the nested call.
fn nested_pool(outer: &str) -> (Arc<Pool>, Arc<TestTimer>, HookCall) {
    let (pool, timer) = pool_timed(
        &format!(
            "hooks.before('notes/notes', 'create', async () => {{ {outer} await __test.wait('nest') }})
hooks.before('notes/notes', 'update', async () => {{ await __test.wait('inner') }})
"
        ),
        pool_settings(1),
    );
    pool.gate_hooks_for_tests("inner");
    let mut nested = before_at(1, note("n", "x"));
    nested.operation = Some(Operation::Update);
    (pool, timer, nested)
}

#[test]
fn a_nested_serve_is_charged_once() {
    let (pool, timer, nested) = nested_pool("");
    let budget = Duration::from_millis(100);
    let charged = Duration::from_millis(60);
    // The writer gives a nested call the deadline of its outer call.
    let deadline = HookDeadline { cpu: Some(budget), wall: timer.now() + WALL };
    let tx = MemoryTx::with_nest(Nest { call: nested, deadline: deadline.wall, cpu: deadline.cpu });
    let running = call_serving(lease(&pool), before_create(note("n", "x")), tx, deadline);
    // The serve of the nested request runs inside the serve of the outer request `wait:nest`: its 60 ms count once.
    seen(&pool, "wait:inner");
    timer.advance_cpu_of(SERVING, charged);
    pool.open_for_tests("inner");
    let (outcome, tx) = within_guard(&running, "the end of the outer call");
    assert_eq!(tx.nested(), vec![Ok(HookReply::Record(note("n", "x")))], "the nested call");
    assert!(matches!(outcome.reply, Ok(HookReply::Record(_))), "the outer call: {:?}", outcome.reply);
    assert_eq!(outcome.cpu, charged);
}

#[test]
fn a_nested_call_shares_the_cpu_budget_of_the_outer_call() {
    // Each part uses 60 ms of a budget of 100 ms: the outer serve of `wait:outer`, then the nested serve of `wait:inner`.
    let (pool, timer, nested) = nested_pool("await __test.wait('outer');");
    pool.gate_hooks_for_tests("outer");
    let budget = Duration::from_millis(100);
    let part = Duration::from_millis(60);
    let deadline = HookDeadline { cpu: Some(budget), wall: timer.now() + WALL };
    let tx = MemoryTx::with_nest(Nest { call: nested, deadline: deadline.wall, cpu: deadline.cpu });
    let running = call_serving(lease(&pool), before_create(note("n", "x")), tx, deadline);
    seen(&pool, "wait:outer");
    timer.advance_cpu_of(SERVING, part);
    pool.open_for_tests("outer");
    seen(&pool, "wait:inner");
    timer.advance_cpu_of(SERVING, part);
    pool.open_for_tests("inner");
    let (outcome, tx) = within_guard(&running, "the end of the outer call");
    assert_eq!(tx.nested(), vec![Err(HookError::Timeout(TimeoutKind::Cpu))], "the nested call");
    assert_eq!(outcome.reply, Err(HookError::Timeout(TimeoutKind::Cpu)), "the outer call");
}

#[test]
fn a_short_hook_reads_no_cpu_clock_in_the_interrupt_handler() {
    let counts = EngineCounts::new();
    let settings = PoolSettings { counts: counts.clone(), ..pool_settings(1) };
    // The loop polls the interrupt handler many times (once each 10,000 steps of bytecode).
    let pool =
        system_pool("hooks.before('notes/notes', 'create', () => { let sum = 0; for (let i = 0; i < 300000; i++) sum += i })\n", settings);
    let (polls, reads) = (counts.interrupt_polls(), counts.interrupt_cpu_reads());
    // A budget much longer than the wall time of the hook: the cheap check never needs the CPU clock.
    let outcome = lease(&pool).call(before_create(note("n", "x")), &mut MemoryTx::default(), HookDeadline { cpu: Some(WALL), wall: far() });
    assert!(matches!(outcome.reply, Ok(HookReply::Record(_))), "{:?}", outcome.reply);
    assert!(counts.interrupt_polls() > polls, "the hook did not poll the interrupt handler");
    assert_eq!(counts.interrupt_cpu_reads() - reads, 0);
}

/// Runs the guards of an insert of a note for alice on a new thread.
fn guards_on_thread(pool: &Arc<Pool>) -> Receiver<Result<(), WriteError>> {
    let (guards, session) = (pool.clone(), lease(pool));
    on_thread(move || {
        let mut session = session;
        guards.guard(
            &mut session,
            &alice(),
            &support::client_origin("hook-cpu-test", &alice()),
            &[Op::Insert { collection: notes(), row: note("n", "x") }],
            &[None],
        )
    })
}

#[test]
fn a_guard_that_runs_on_the_cpu_ends_at_the_guard_limit() {
    let limits = HookLimits { guard: Duration::from_millis(20), transaction: WALL, wall: WALL, ..HookLimits::default() };
    let pool = system_pool(
        "hooks.guard('notes/notes', 'create', () => { for (;;) {} })\n",
        PoolSettings { guard_limits: limits, ..pool_settings(1) },
    );
    let result = within_guard(&guards_on_thread(&pool), "the end of the guards");
    assert_eq!(result, Err(WriteError::HookTimeout { limit: Limit::Guard, op: OpKind::Write }));
}

#[test]
fn a_guard_that_waits_off_the_cpu_past_the_guard_limit_passes() {
    let limits = HookLimits { guard: SHORT, ..HookLimits::default() };
    let (pool, timer) = pool_timed(
        "hooks.guard('notes/notes', 'create', async () => { await __test.wait('g') })\n",
        PoolSettings { guard_limits: limits, ..pool_settings(1) },
    );
    pool.gate_hooks_for_tests("g");
    let running = guards_on_thread(&pool);
    seen(&pool, "wait:g");
    timer.advance_wall(SHORT * 2);
    pool.open_for_tests("g");
    assert_eq!(within_guard(&running, "the end of the guards"), Ok(()));
}

#[test]
fn the_guards_of_a_batch_end_at_the_wall_limit() {
    let limits = HookLimits { guard: WALL, transaction: WALL, wall: Duration::from_secs(1), ..HookLimits::default() };
    let (pool, timer) = pool_timed(
        "hooks.guard('notes/notes', 'create', async () => { await __test.wait('g') })\n",
        PoolSettings { guard_limits: limits, ..pool_settings(1) },
    );
    pool.gate_hooks_for_tests("g");
    let running = guards_on_thread(&pool);
    seen(&pool, "wait:g");
    timer.advance_wall(Duration::from_secs(1));
    pool.open_for_tests("g");
    assert_eq!(within_guard(&running, "the end of the guards"), Err(WriteError::HookTimeout { limit: Limit::HookWall, op: OpKind::Write }));
}

/// The guard limit is a CPU budget of the guards of one op together: the first guard's CPU time leaves the second
/// guard the rest.
#[test]
fn the_guards_of_one_op_share_a_cpu_budget() {
    let limits = HookLimits { guard: SHORT, transaction: WALL, wall: WALL, ..HookLimits::default() };
    let (pool, timer) = pool_timed(
        "hooks.guard('notes/notes', 'create', async () => { await __test.wait('first') })
hooks.guard('notes/notes', 'create', async () => { await __test.wait('second') })
",
        PoolSettings { guard_limits: limits, ..pool_settings(1) },
    );
    pool.gate_hooks_for_tests("first");
    pool.gate_hooks_for_tests("second");
    let (guards, session) = (pool.clone(), lease(&pool));
    let running = {
        let (sender, receiver) = std::sync::mpsc::channel();
        ferrobase_log::thread(SERVING)
            .spawn(move || {
                let mut session = session;
                let op = Op::Insert { collection: notes(), row: note("n", "x") };
                let _ =
                    sender.send(guards.guard(&mut session, &alice(), &support::client_origin("hook-cpu-test", &alice()), &[op], &[None]));
            })
            .unwrap();
        receiver
    };
    // Each serve charges half of the budget: the two guards use it up together.
    seen(&pool, "wait:first");
    timer.advance_cpu_of(SERVING, SHORT / 2);
    pool.open_for_tests("first");
    seen(&pool, "wait:second");
    timer.advance_cpu_of(SERVING, SHORT / 2);
    pool.open_for_tests("second");
    assert_eq!(within_guard(&running, "the end of the guards"), Err(WriteError::HookTimeout { limit: Limit::Guard, op: OpKind::Write }));
}

/// A session with the table of `inner` that answers each call `Done` at once and reports `cpu` of CPU time for it.
struct Spender {
    inner: Lease,
    cpu: Duration,
    calls: usize,
}

impl HookSession for Spender {
    fn table(&self) -> &ferrobase_data::HookTable {
        self.inner.table()
    }

    fn call(&mut self, _call: HookCall, _tx: &mut dyn ferrobase_data::TxServer, _deadline: HookDeadline) -> HookOutcome {
        self.calls += 1;
        HookOutcome { reply: Ok(HookReply::Done), cpu: self.cpu }
    }
}

/// The guards of one op share the guard limit: when the first guard reports CPU time equal to the limit and ends `Ok`,
/// the second guard of the op is refused before its call (fail closed: a zero budget never reaches a session).
#[test]
fn a_guard_after_its_op_used_the_guard_limit_is_refused_before_its_call() {
    let limits = HookLimits { guard: SHORT, transaction: WALL, wall: WALL, ..HookLimits::default() };
    let pool = support::pool_with(
        "hooks.guard('notes/notes', 'create', () => {})\nhooks.guard('notes/notes', 'create', () => {})\n",
        PoolSettings { guard_limits: limits, ..pool_settings(1) },
    );
    let mut session = Spender { inner: lease(&pool), cpu: SHORT, calls: 0 };
    let op = Op::Insert { collection: notes(), row: note("n", "x") };
    let result = pool.guard(&mut session, &alice(), &support::client_origin("hook-cpu-test", &alice()), &[op], &[None]);
    assert_eq!(result, Err(WriteError::HookTimeout { limit: Limit::Guard, op: OpKind::Write }));
    assert_eq!(session.calls, 1, "the second guard of the op was called");
}

/// A guard call gets the CPU budget of its op and the wall end of its batch.
#[test]
fn a_guard_call_gets_a_cpu_budget_and_a_wall_end() {
    let limits = HookLimits { guard: SHORT, transaction: WALL, wall: Duration::from_secs(2), ..HookLimits::default() };
    let pool =
        support::pool_with("hooks.guard('notes/notes', 'create', () => {})\n", PoolSettings { guard_limits: limits, ..pool_settings(1) });
    let mut session = Recorder { inner: lease(&pool), deadlines: Vec::new() };
    let before = pool.hook_timer().now();
    let op = Op::Insert { collection: notes(), row: note("n", "x") };
    assert_eq!(pool.guard(&mut session, &alice(), &support::client_origin("hook-cpu-test", &alice()), &[op], &[None]), Ok(()));
    let [deadline] = session.deadlines.as_slice() else { panic!("expected one guard call, got {:?}", session.deadlines) };
    assert_eq!(deadline.cpu, Some(SHORT));
    assert_eq!(deadline.wall, before + Duration::from_secs(2));
}

/// A session that records the deadline of each call and passes it on.
struct Recorder {
    inner: Lease,
    deadlines: Vec<HookDeadline>,
}

impl HookSession for Recorder {
    fn table(&self) -> &ferrobase_data::HookTable {
        self.inner.table()
    }

    fn call(&mut self, call: HookCall, tx: &mut dyn ferrobase_data::TxServer, deadline: HookDeadline) -> HookOutcome {
        self.deadlines.push(deadline);
        self.inner.call(call, tx, deadline)
    }
}

/// A guard that waits at the gate named by the title of its note: each op of a batch has its own gate.
const GATED_GUARD: &str = "hooks.guard('notes/notes', 'create', async ({ values }) => { await __test.wait(values.title) })\n";

/// A held pool with `GATED_GUARD` and the guard limits `limits`.
fn gated_guard_pool(limits: HookLimits) -> (Arc<Pool>, Arc<TestTimer>) {
    let (pool, timer) = pool_timed(GATED_GUARD, PoolSettings { guard_limits: limits, ..pool_settings(1) });
    pool.gate_hooks_for_tests("first");
    pool.gate_hooks_for_tests("second");
    (pool, timer)
}

/// Runs the guards of two inserts (titles `first` and `second`) on a thread named `SERVING`, which serves the requests
/// of the guards. With `until`, the guards also end there (`guard_until`, the end of the call of a `db.as(user)` write).
fn two_ops_serving(pool: &Arc<Pool>, until: Option<std::time::Instant>) -> Receiver<Result<(), WriteError>> {
    let (guards, session) = (pool.clone(), lease(pool));
    let (sender, receiver) = std::sync::mpsc::channel();
    ferrobase_log::thread(SERVING)
        .spawn(move || {
            let mut session = session;
            let ops = [
                Op::Insert { collection: notes(), row: note("n1", "first") },
                Op::Insert { collection: notes(), row: note("n2", "second") },
            ];
            let result = match until {
                Some(until) => guards.guard_until_for_tests(&mut session, &alice(), &ops, &[None, None], until),
                None => guards.guard(&mut session, &alice(), &support::client_origin("hook-cpu-test", &alice()), &ops, &[None, None]),
            };
            let _ = sender.send(result);
        })
        .unwrap();
    receiver
}

/// The guards of a batch share a CPU budget of the transaction limit for hooks: each op's guard uses 60% of it, so the
/// guard of op 2 gets the rest of the batch (less than the guard limit) and ends at it.
#[test]
fn the_guards_of_a_batch_share_a_cpu_budget() {
    let transaction = Duration::from_millis(100);
    let (pool, timer) = gated_guard_pool(HookLimits { guard: WALL, transaction, wall: WALL, ..HookLimits::default() });
    let running = two_ops_serving(&pool, None);
    seen(&pool, "wait:first");
    timer.advance_cpu_of(SERVING, transaction * 6 / 10);
    pool.open_for_tests("first");
    seen(&pool, "wait:second");
    timer.advance_cpu_of(SERVING, transaction * 6 / 10);
    pool.open_for_tests("second");
    assert_eq!(
        within_guard(&running, "the end of the guards"),
        Err(WriteError::HookTimeout { limit: Limit::GuardBatch, op: OpKind::Write })
    );
}

/// The guards of a batch share the wall limit for hooks: each op's guard waits 60% of it off the CPU, so the guard of
/// op 2 ends at the rest.
#[test]
fn the_guards_of_a_batch_share_the_wall_limit() {
    let wall = Duration::from_millis(100);
    let (pool, timer) = gated_guard_pool(HookLimits { guard: WALL, transaction: WALL, wall, ..HookLimits::default() });
    let running = two_ops_serving(&pool, None);
    seen(&pool, "wait:first");
    timer.advance_wall(wall * 6 / 10);
    pool.open_for_tests("first");
    seen(&pool, "wait:second");
    timer.advance_wall(wall * 6 / 10);
    pool.open_for_tests("second");
    assert_eq!(within_guard(&running, "the end of the guards"), Err(WriteError::HookTimeout { limit: Limit::HookWall, op: OpKind::Write }));
}

/// The guards of a batch sum their wall time on the clock of the pool's timer, as the writer does, also when the timer
/// is not held (the wall ends of the sessions are then on the real clock): each op's guard waits 60% of the wall limit
/// on the timer, so the guard of op 2 ends at the rest. The wall limit is 1 h, so the real clock never reaches it.
#[test]
fn the_guards_of_a_batch_sum_their_wall_time_on_the_clock_of_the_pool() {
    let timer = TestTimer::new();
    let clock: Arc<dyn HookTimer> = timer.clone();
    let settings = PoolSettings {
        guard_limits: HookLimits { guard: WALL, transaction: WALL, wall: WALL, ..HookLimits::default() },
        ..pool_settings(1)
    };
    let pool = match Pool::start_with_timer(bundle(&format!("{POOL_PRELUDE}{GATED_GUARD}")), Arc::new(pool_schema()), settings, clock) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    pool.gate_hooks_for_tests("first");
    pool.gate_hooks_for_tests("second");
    let running = two_ops_serving(&pool, None);
    seen(&pool, "wait:first");
    timer.advance_wall(WALL * 6 / 10);
    pool.open_for_tests("first");
    seen(&pool, "wait:second");
    timer.advance_wall(WALL * 6 / 10);
    pool.open_for_tests("second");
    assert_eq!(within_guard(&running, "the end of the guards"), Err(WriteError::HookTimeout { limit: Limit::HookWall, op: OpKind::Write }));
}

/// The end of the call of a `db.as(user)` write ends its guards when it comes before the wall limit for hooks.
#[test]
fn the_end_of_the_call_ends_the_guards_before_the_wall_limit() {
    let (pool, timer) = gated_guard_pool(HookLimits { guard: WALL, transaction: WALL, wall: WALL, ..HookLimits::default() });
    let call = Duration::from_millis(500);
    let running = two_ops_serving(&pool, Some(timer.now() + call));
    seen(&pool, "wait:first");
    timer.advance_wall(call);
    // Both gates open: guards that the end of the call did not stop would end with no time-out.
    pool.open_for_tests("second");
    pool.open_for_tests("first");
    assert_eq!(
        within_guard(&running, "the end of the guards"),
        Err(WriteError::HookTimeout { limit: Limit::GuardBatch, op: OpKind::Write })
    );
}

/// The CPU time of the parse of the changes on a `ParseTimer`: more than the budget of the call.
const PARSE: Duration = Duration::from_millis(50);

/// A held test timer that counts the parses of the changes of a `beforeCommit` hook, and moves itself by
/// `during_parse` at each one.
struct ParseTimer {
    timer: Arc<TestTimer>,
    parses: AtomicUsize,
    during_parse: fn(&TestTimer),
}

impl ParseTimer {
    fn new(timer: &Arc<TestTimer>, during_parse: fn(&TestTimer)) -> Arc<ParseTimer> {
        Arc::new(ParseTimer { timer: timer.clone(), parses: AtomicUsize::new(0), during_parse })
    }

    fn parses(&self) -> usize {
        self.parses.load(Ordering::SeqCst)
    }
}

impl HookTimer for ParseTimer {
    fn now(&self) -> std::time::Instant {
        self.timer.now()
    }

    fn thread_cpu(&self) -> Option<Duration> {
        self.timer.thread_cpu()
    }

    fn held(&self) -> bool {
        self.timer.held()
    }

    fn input_parsed(&self) {
        self.parses.fetch_add(1, Ordering::SeqCst);
        (self.during_parse)(&self.timer);
    }
}

/// A pool of one write runtime for `POOL_PRELUDE` + `body` on `clock`.
fn parse_pool(body: &str, settings: PoolSettings, clock: Arc<ParseTimer>) -> Arc<Pool> {
    Pool::start_with_timer(bundle(&format!("{POOL_PRELUDE}{body}")), Arc::new(pool_schema()), settings, clock).unwrap()
}

/// A `beforeCommit` call of the registration 0 over `count` created notes.
fn before_commit_over(count: usize) -> HookCall {
    let changes = (0..count)
        .map(|at| RecordChange {
            operation: Operation::Create,
            id: RowId::from(test_id(&format!("n{at}"))),
            record: Some(note(&format!("n{at}"), "title")),
            old: None,
        })
        .collect();
    HookCall { input: HookInput::BeforeCommit { changes }, ..before_commit_at(0) }
}

/// G115b: the changes of a `beforeCommit` hook are parsed before the CPU time of the call starts to count.
#[test]
fn the_parse_of_before_commit_changes_does_not_count_in_its_cpu() {
    let timer = TestTimer::held();
    let clock = ParseTimer::new(&timer, |timer| timer.advance(PARSE));
    let body = "hooks.beforeCommit('notes/notes', ({ changes }) => { if (changes.length !== 20000) throw new Error('changes') })\n";
    let pool = parse_pool(body, pool_settings(1), clock.clone());
    let deadline = HookDeadline { cpu: Some(Duration::from_millis(20)), wall: timer.now() + WALL };
    let outcome = lease(&pool).call(before_commit_over(20_000), &mut MemoryTx::default(), deadline);
    assert_eq!(outcome.reply, Ok(HookReply::Done));
    assert_eq!(clock.parses(), 1, "the changes were not parsed before the call");
    assert_eq!(outcome.cpu, Duration::ZERO, "the parse counted in the CPU time of the call");
}

/// The wall end of the call still holds the parse of the changes.
#[test]
fn a_parse_of_before_commit_changes_past_the_wall_end_ends_the_call() {
    let timer = TestTimer::held();
    let clock = ParseTimer::new(&timer, |timer| timer.advance_wall(WALL));
    let pool = parse_pool("hooks.beforeCommit('notes/notes', () => {})\n", pool_settings(1), clock.clone());
    let deadline = HookDeadline { cpu: Some(SHORT), wall: timer.now() + WALL };
    let outcome = lease(&pool).call(before_commit_over(1), &mut MemoryTx::default(), deadline);
    assert_eq!(outcome.reply, Err(HookError::Timeout(TimeoutKind::Wall)));
}

/// The memory limit of the write runtime still holds the parse of the changes, and the runtime that it ends is made
/// again for the next call.
#[test]
fn a_parse_of_before_commit_changes_past_the_memory_limit_ends_the_call() {
    let timer = TestTimer::held();
    let clock = ParseTimer::new(&timer, |_| {});
    let mut settings = pool_settings(1);
    settings.runtime.memory_bytes = 4 * 1024 * 1024;
    let pool = parse_pool("hooks.beforeCommit('notes/notes', () => {})\n", settings, clock.clone());
    let deadline = HookDeadline { cpu: None, wall: timer.now() + WALL };
    let outcome = lease(&pool).call(before_commit_over(50_000), &mut MemoryTx::default(), deadline);
    assert_eq!(outcome.reply, Err(HookError::OutOfMemory));
    let outcome = lease(&pool).call(before_commit_over(1), &mut MemoryTx::default(), deadline);
    assert_eq!(outcome.reply, Ok(HookReply::Done));
    assert_eq!(clock.parses(), 2);
}

/// A call whose wall end is past at its first turn ends there, and its changes are not parsed.
#[test]
fn a_call_past_its_wall_end_parses_no_changes() {
    let timer = TestTimer::held();
    let clock = ParseTimer::new(&timer, |_| {});
    let thread = support::start(
        "import { hooks } from 'ferrobase:server'\nhooks.beforeCommit('notes/notes', () => {})\n",
        ferrobase_js::RuntimeKind::Write,
        clock.clone(),
    );
    let mut driver = support::Driver::new(clock.clone());
    let target = ferrobase_js::CallTarget::Hook { kind: ferrobase_data::HookKind::BeforeCommit, index: 0 };
    let call = driver.call(1, None, target, "{\"changes\":[]}", timer.now());
    assert!(thread.begin(call).is_ok());
    driver.started(1);
    assert_eq!(driver.ended(1), ferrobase_js::CallEnd::Timeout(ferrobase_js::TimeoutOf::Call));
    assert_eq!(clock.parses(), 0);
}

/// The body of a `beforeCommit` hook counts in its CPU budget.
#[test]
fn a_before_commit_hook_that_spins_still_times_out() {
    let pool = system_pool("hooks.beforeCommit('notes/notes', () => { for (;;) {} })\n", pool_settings(1));
    let budget = Duration::from_millis(20);
    // The wall end is the hang guard: only the CPU budget can end the loop in a passing run.
    let outcome = lease(&pool).call(before_commit_over(1), &mut MemoryTx::default(), HookDeadline { cpu: Some(budget), wall: far() });
    assert_eq!(outcome.reply, Err(HookError::Timeout(TimeoutKind::Cpu)));
    assert!(outcome.cpu >= budget, "the call used {:?} of CPU time, less than its budget", outcome.cpu);
}
