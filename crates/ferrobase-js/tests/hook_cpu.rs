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
use std::sync::mpsc::Receiver;
use std::time::Duration;

use ferrobase_data::{
    HookCall, HookDeadline, HookError, HookLimits, HookOutcome, HookReply, HookSession, HookTimer, Limit, Op, Operation, ServerCode,
    SystemTimer, TimeoutKind, WriteError,
};
use ferrobase_js::{EngineCounts, Lease, Pool, PoolSettings};
use support::{
    MemoryTx, Nest, POOL_PRELUDE, TestTimer, alice, before_at, before_create, bundle, far, note, notes, on_thread, pool_schema,
    pool_settings, pool_timed, seen, within_guard,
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
        guards.guard(&mut session, &alice(), "hook-cpu-test", &[Op::Insert { collection: notes(), row: note("n", "x") }], &[None])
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
    assert_eq!(result, Err(WriteError::HookTimeout { limit: Limit::Guard }));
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
    assert_eq!(within_guard(&running, "the end of the guards"), Err(WriteError::HookTimeout { limit: Limit::HookWall }));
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
                let _ = sender.send(guards.guard(&mut session, &alice(), "hook-cpu-test", &[op], &[None]));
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
    assert_eq!(within_guard(&running, "the end of the guards"), Err(WriteError::HookTimeout { limit: Limit::Guard }));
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
    assert_eq!(pool.guard(&mut session, &alice(), "hook-cpu-test", &[op], &[None]), Ok(()));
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
                None => guards.guard(&mut session, &alice(), "hook-cpu-test", &ops, &[None, None]),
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
    assert_eq!(within_guard(&running, "the end of the guards"), Err(WriteError::HookTimeout { limit: Limit::GuardBatch }));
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
    assert_eq!(within_guard(&running, "the end of the guards"), Err(WriteError::HookTimeout { limit: Limit::HookWall }));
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
    assert_eq!(within_guard(&running, "the end of the guards"), Err(WriteError::HookTimeout { limit: Limit::GuardBatch }));
}
