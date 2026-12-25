//! A call that ends at a limit leaves no JS value in its runtime, so the drop of the runtime keeps none aside (G132).
//! A client write, or a retry of one, must not fill the bound of kept runtimes (`MAX_KEPT_RUNTIMES`) and stop the
//! server: only a defect of the engine keeps a runtime (`engine_kept.rs` pins that guard with `__test.leak()`).
//!
//! Each case ends a call by a time limit, a cut, the memory limit or a call that cannot end, at one point of the call:
//! at the start of the turn of an answer (the serve of a request used up the budget, or the deadline passed while the
//! call waited), inside JS, inside the copy of a large input, inside a JSON conversion, or inside a promise job. Then
//! it reads the runtimes kept aside in the `EngineCounts` of the thread or the pool, and runs the next call.
//!
//! Test rules: no sleep and no bound of time except `HANG_GUARD`. A case at the start of an answer turn uses a test
//! timer, which only the test moves. A case of CPU time spent in JS uses `SystemTimer` and a small budget, as
//! `hook_cpu.rs` does: its outcome does not depend on the load of the machine.
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{
    HookCall, HookDeadline, HookError, HookInput, HookKind, HookSession, HookTimer, Operation, RecordChange, Row, RowId, SystemTimer,
    TimeoutKind, Value, test_id,
};
use ferrobase_js::{CallEnd, CallEvent, CallTarget, EngineCounts, Pool, PoolSettings, RuntimeKind, RuntimeThread, TimeoutOf};
use support::{
    Driver, MemoryTx, POOL_PRELUDE, TestTimer, before_create, bundle, done, far, job, note, notes, origin, pool_schema, pool_settings,
    seen, shared, start_counted, within_guard,
};

/// The writes of a client in a row that each end at a limit: more than the bound of kept runtimes.
const WRITES: usize = 20;

/// The records of a large batch.
const BATCH: usize = 500;

/// A CPU budget that a test call uses up.
const SHORT: Duration = Duration::from_millis(30);

/// The deadline of a call on a test timer: the test moves the timer past it.
const DEADLINE: Duration = Duration::from_secs(1);

/// The thread that serves the requests of a hook in a pool test with a moved CPU clock.
const SERVING: &str = "kept-timeouts-serving";

/// The code of the runtime-thread cases. Each function of a call waits at the request `wait:w`; the job `b` is the next
/// call. The registration indexes are in the order of the code.
const CALLS: &str = "import { hooks, jobs, routes } from 'ferrobase:server'
hooks.before('notes/notes', 'create', async ({ record }) => { const copy = { ...record }; await __test.wait('w'); return copy })
hooks.beforeCommit('notes/notes', async ({ changes }) => {
    const copies = changes.map((change) => ({ ...change.record }))
    await __test.wait('w')
    return copies.length
})
hooks.after('notes/notes', 'create', async () => { await __test.wait('w') })
jobs.define('wait', async () => { await __test.wait('w') })
routes.get('/wait', async () => { await __test.wait('w'); return new Response('late') }, { public: true })
jobs.define('b', () => 'b')
jobs.define('floating', () => { __test.wait('w'); return 'floating' })
jobs.define('never', () => new Promise(() => {}))
jobs.define('fill', () => { const all = []; for (;;) all.push({ all }) })
";

const BEFORE: CallTarget = CallTarget::Hook { kind: HookKind::Before, index: 0 };
const BEFORE_COMMIT: CallTarget = CallTarget::Hook { kind: HookKind::BeforeCommit, index: 1 };
const AFTER: CallTarget = CallTarget::After { index: 2 };
const JOB: CallTarget = CallTarget::Job { index: 3 };
const ROUTE: CallTarget = CallTarget::Route { index: 4 };
const NEXT: usize = 5;
const FLOATING: usize = 6;
const NEVER: usize = 7;
const FILL: usize = 8;

/// The input of a route call of `GET /wait`, as `route_call.rs` makes it.
const ROUTE_INPUT: &str = r#"{"request":{"method":"GET","url":"https://app.test/wait","headers":[],"body":null},"params":{},"route":"/wait","user":null,"session":null,"client":null}"#;

/// A record of a large batch: some fields, with text in each.
fn record_json(at: usize) -> serde_json::Value {
    serde_json::json!({
        "id": test_id(&format!("n{at}")),
        "title": format!("title {at} {}", "x".repeat(40)),
        "owner": test_id("alice"),
        "private": false,
        "labels": [format!("label {at}"), "y".repeat(20)],
        "detail": { "count": at, "note": "z".repeat(30) },
    })
}

/// The input of a `beforeCommit` call over `count` created records.
fn batch_input(count: usize) -> String {
    let changes: Vec<serde_json::Value> = (0..count)
        .map(|at| serde_json::json!({ "operation": "create", "id": test_id(&format!("n{at}")), "record": record_json(at), "old": null }))
        .collect();
    serde_json::json!({ "authority": "user", "origin": "client", "changes": changes, "user": null }).to_string()
}

/// The input of a `before` call of the create of one large record.
fn record_input() -> String {
    serde_json::json!({ "authority": "user", "origin": "client", "record": record_json(0), "user": null }).to_string()
}

/// How a test ends a call at the start of the turn of its answer.
#[derive(Clone, Copy, Debug)]
enum End {
    /// The wall clock passes the deadline while the call waits.
    Deadline,
    /// The serve of the request charges the CPU budget of the call.
    Charge,
}

/// The end of the call `id` on `thread`. A call that goes on past its answer (on a shared thread the interrupt may not
/// see the deadline before the call ends) gets `null` for each later request.
fn end_of(thread: &RuntimeThread, driver: &mut Driver, id: u64) -> CallEnd {
    loop {
        match driver.next(id) {
            Some(CallEvent::Used { .. }) => {}
            Some(CallEvent::Ended(end)) => return end,
            Some(CallEvent::Request { request, .. }) => assert!(thread.answer(id, request, "null".to_string()).is_ok()),
            other => panic!("call {id}: expected the end, got {other:?}"),
        }
    }
}

/// What a case saw: the end of the call, the runtimes kept aside, and the end of the next call.
#[derive(Debug, PartialEq)]
struct Outcome {
    end: CallEnd,
    kept: usize,
    next: CallEnd,
}

/// Runs the call 1 of `target` with `input` on a new thread of `kind`, ends it by `how` at the start of the turn of the
/// answer of its request `wait:w`, then runs the job `b`.
fn end_at_an_answer_turn(kind: RuntimeKind, target: CallTarget, input: &str, how: End) -> Outcome {
    let timer = TestTimer::new();
    let counts = EngineCounts::new();
    let thread = start_counted(CALLS, kind, timer.clone(), counts.clone());
    let mut driver = Driver::new(timer.clone());
    let deadline = driver.after(DEADLINE);
    let mut call = driver.call(1, None, target, input, deadline);
    if matches!(how, End::Charge) {
        call.cpu = Some(SHORT);
    }
    assert!(thread.begin(call).is_ok());
    driver.started(1);
    let (request, text) = driver.request(1);
    assert_eq!(text, "wait:w");
    let answered = match how {
        End::Deadline => {
            timer.advance_wall(DEADLINE * 2);
            thread.answer(1, request, "null".to_string())
        }
        End::Charge => thread.answer_with_charge(1, request, "null".to_string(), SHORT),
    };
    assert!(answered.is_ok());
    let end = end_of(&thread, &mut driver, 1);
    driver.begin(&thread, 2, job(NEXT));
    let next = driver.run(2);
    Outcome { end, kept: counts.kept(), next }
}

/// The outcome that each case of an end at an answer turn must give.
fn timed_out(of: TimeoutOf) -> Outcome {
    Outcome { end: CallEnd::Timeout(of), kept: 0, next: done("\"b\"") }
}

#[test]
fn a_before_hook_that_ends_at_the_start_of_an_answer_turn_keeps_no_runtime() {
    let input = record_input();
    assert_eq!(end_at_an_answer_turn(RuntimeKind::Write, BEFORE, &input, End::Deadline), timed_out(TimeoutOf::Call));
    assert_eq!(end_at_an_answer_turn(RuntimeKind::Write, BEFORE, &input, End::Charge), timed_out(TimeoutOf::Cpu));
}

#[test]
fn a_before_commit_hook_over_a_large_batch_that_ends_at_the_start_of_an_answer_turn_keeps_no_runtime() {
    let input = batch_input(BATCH);
    assert_eq!(end_at_an_answer_turn(RuntimeKind::Write, BEFORE_COMMIT, &input, End::Deadline), timed_out(TimeoutOf::Call));
    assert_eq!(end_at_an_answer_turn(RuntimeKind::Write, BEFORE_COMMIT, &input, End::Charge), timed_out(TimeoutOf::Cpu));
}

/// An `after` hook, a job and a route run on a write runtime when a server session serves them.
#[test]
fn an_after_hook_a_job_and_a_route_on_a_write_runtime_that_end_at_the_start_of_an_answer_turn_keep_no_runtime() {
    for (target, input) in [(AFTER, "{}"), (JOB, "{}"), (ROUTE, ROUTE_INPUT)] {
        assert_eq!(end_at_an_answer_turn(RuntimeKind::Write, target, input, End::Deadline), timed_out(TimeoutOf::Call), "{target:?}");
        assert_eq!(end_at_an_answer_turn(RuntimeKind::Write, target, input, End::Charge), timed_out(TimeoutOf::Cpu), "{target:?}");
    }
}

/// On a shared thread the interrupt ends the call in the turn of the answer, or the call ends before the handler sees
/// the deadline; either way its runtime is dropped and none is kept.
#[test]
fn an_after_hook_a_job_and_a_route_on_a_shared_thread_that_end_at_an_answer_turn_keep_no_runtime() {
    for (target, input) in [(AFTER, "{}"), (JOB, "{}"), (ROUTE, ROUTE_INPUT)] {
        let outcome = end_at_an_answer_turn(shared(), target, input, End::Deadline);
        assert_eq!((outcome.kept, &outcome.next), (0, &done("\"b\"")), "{target:?}: {outcome:?}");
    }
}

/// Begins the call 1 of `target` on a new write thread, and gives the thread, the driver and the request `wait:w`.
fn waiting_call(target: CallTarget, input: &str, counts: &Arc<EngineCounts>) -> (RuntimeThread, Driver, u64) {
    let timer = TestTimer::new();
    let thread = start_counted(CALLS, RuntimeKind::Write, timer.clone(), counts.clone());
    let mut driver = Driver::new(timer);
    let deadline = driver.far();
    driver.begin_with(&thread, 1, None, target, input, deadline);
    driver.started(1);
    let (request, text) = driver.request(1);
    assert_eq!(text, "wait:w");
    (thread, driver, request)
}

/// A cut (the wall end of a lease, or a caller that went away) ends a call that waits for an answer.
#[test]
fn a_cut_of_a_call_that_waits_for_an_answer_keeps_no_runtime() {
    let counts = EngineCounts::new();
    let (thread, mut driver, _) = waiting_call(BEFORE_COMMIT, &batch_input(BATCH), &counts);
    assert!(thread.cut(1).is_ok());
    assert_eq!(driver.ended(1), CallEnd::Timeout(TimeoutOf::Call));
    driver.begin(&thread, 2, job(NEXT));
    assert_eq!(driver.run(2), done("\"b\""));
    assert_eq!(counts.kept(), 0);
}

/// The answer of a cut call comes late: it is dropped, and the runtime made again keeps no value of it.
#[test]
fn a_late_answer_of_a_cut_call_keeps_no_runtime() {
    let counts = EngineCounts::new();
    let (thread, mut driver, request) = waiting_call(BEFORE, &record_input(), &counts);
    assert!(thread.cut(1).is_ok());
    assert_eq!(driver.ended(1), CallEnd::Timeout(TimeoutOf::Call));
    assert!(thread.answer(1, request, "null".to_string()).is_ok());
    driver.begin(&thread, 2, job(NEXT));
    assert_eq!(driver.run(2), done("\"b\""));
    assert_eq!(counts.kept(), 0);
}

/// The stop of a thread while a call waits for an answer drops its runtime through the rule of the drop. The drop of
/// the thread waits for its end; a thread that did not end in the grace is abandoned, and then the stop did not run.
#[test]
fn the_stop_of_a_thread_while_a_call_waits_for_an_answer_keeps_no_runtime() {
    let counts = EngineCounts::new();
    let (thread, _driver, _) = waiting_call(BEFORE_COMMIT, &batch_input(BATCH), &counts);
    drop(thread);
    assert_eq!((counts.abandoned(), counts.kept()), (0, 0), "(abandoned, kept)");
}

/// A call that leaves a request open (`Floating`), a call that can never end (`NeverEnds`) and a call that fills its
/// memory (`OutOfMemory`) each make the write runtime again.
#[test]
fn the_other_ends_that_make_a_write_runtime_again_keep_no_runtime() {
    let timer = TestTimer::new();
    let counts = EngineCounts::new();
    let thread = start_counted(CALLS, RuntimeKind::Write, timer.clone(), counts.clone());
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(FLOATING));
    assert!(matches!(driver.run(1), CallEnd::Floating(_)));
    driver.begin(&thread, 2, job(NEVER));
    assert_eq!(driver.run(2), CallEnd::NeverEnds);
    driver.begin(&thread, 3, job(FILL));
    assert_eq!(driver.run(3), CallEnd::OutOfMemory);
    driver.begin(&thread, 4, job(NEXT));
    assert_eq!(driver.run(4), done("\"b\""));
    assert_eq!(thread.recreations(), 3);
    assert_eq!(counts.kept(), 0);
}

/// A call of a shared thread whose answers go over its memory limit ends `OutOfMemory` at the turn of the answer.
#[test]
fn an_answer_over_the_memory_limit_of_a_shared_call_keeps_no_runtime() {
    let timer = TestTimer::new();
    let counts = EngineCounts::new();
    let thread = start_counted(CALLS, shared(), timer.clone(), counts.clone());
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, JOB);
    driver.started(1);
    let (request, _) = driver.request(1);
    // Twice the memory of a call of the thread.
    let large = format!("\"{}\"", "a".repeat(32 * 1024 * 1024));
    assert!(thread.answer(1, request, large).is_ok());
    assert_eq!(driver.ended(1), CallEnd::OutOfMemory);
    driver.begin(&thread, 2, job(NEXT));
    assert_eq!(driver.run(2), done("\"b\""));
    assert_eq!(counts.kept(), 0);
}

/// A pool on the real clocks of `SystemTimer` that counts its kept runtimes in `counts`.
fn system_pool(body: &str, counts: &Arc<EngineCounts>) -> Arc<Pool> {
    let timer: Arc<dyn HookTimer> = Arc::new(SystemTimer);
    let settings = PoolSettings { counts: counts.clone(), ..pool_settings(1) };
    match Pool::start_with_timer(bundle(&format!("{POOL_PRELUDE}{body}")), Arc::new(pool_schema()), settings, timer) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    }
}

/// A row of the pool schema with the fields of a large batch.
fn row(at: usize) -> Row {
    let mut row = note(&format!("n{at}"), &format!("title {at} {}", "x".repeat(40)));
    row.insert("labels".to_string(), Value::Json(serde_json::json!([format!("label {at}"), "y".repeat(20)])));
    row.insert("detail".to_string(), Value::Json(serde_json::json!({ "count": at, "note": "z".repeat(30) })));
    row
}

/// A `beforeCommit` call of the registration 0 over `count` created records.
fn before_commit_over(count: usize) -> HookCall {
    let changes = (0..count)
        .map(|at| RecordChange {
            operation: Operation::Create,
            id: RowId::from(test_id(&format!("n{at}"))),
            record: Some(row(at)),
            old: None,
        })
        .collect();
    HookCall {
        kind: HookKind::BeforeCommit,
        index: 0,
        collection: notes(),
        operation: None,
        input: HookInput::BeforeCommit { changes },
        origin: origin(),
        authority: ferrobase_data::HookAuthority::User,
    }
}

/// The reply of `call` on `pool` with the CPU budget `cpu`.
fn reply_of(pool: &Arc<Pool>, call: HookCall, cpu: Duration) -> Result<ferrobase_data::HookReply, HookError> {
    let mut lease = pool.lease().unwrap_or_else(|_| panic!("the pool gave no lease"));
    lease.call(call, &mut MemoryTx::default(), HookDeadline { cpu: Some(cpu), wall: far() }).reply
}

/// Sends `WRITES` calls in a row that each end at their CPU budget, then one call that ends in it: no runtime is kept.
#[track_caller]
fn assert_timeouts_keep_no_runtime(body: &str, call: impl Fn() -> HookCall, cpu: Duration, next: HookCall) {
    let counts = EngineCounts::new();
    let pool = system_pool(body, &counts);
    for write in 0..WRITES {
        assert_eq!(reply_of(&pool, call(), cpu), Err(HookError::Timeout(TimeoutKind::Cpu)), "write {write}");
    }
    assert!(reply_of(&pool, next, Duration::from_secs(5)).is_ok(), "the pool serves the next call");
    assert_eq!(pool.counts().write_recreations, u64::try_from(WRITES).unwrap());
    assert_eq!(counts.kept(), 0, "runtimes kept aside");
}

/// The hook ends inside a db call: each `db.get` is a request, and the budget ends at the start of the turn of an
/// answer, or in JS between two requests.
#[test]
fn a_before_commit_hook_that_reads_in_a_loop_over_a_large_batch_keeps_no_runtime() {
    let body = "hooks.beforeCommit('notes/notes', async ({ changes, db }) => {
    if (changes.length === 1) return
    for (;;) await db.get('notes/notes', changes[0].id)
})\n";
    assert_timeouts_keep_no_runtime(body, || before_commit_over(BATCH), Duration::from_millis(3), before_commit_over(1));
}

/// The hook ends while it converts its batch to JSON text (`JSON.stringify` of each change). QuickJS polls the
/// interrupt handler by a count of JS steps, not inside the native conversion: the end comes at the first poll after
/// the budget. One `stringify` of the whole batch for each step of the loop would poll only after some seconds.
#[test]
fn a_before_commit_hook_that_ends_inside_a_json_conversion_of_its_batch_keeps_no_runtime() {
    let body = "hooks.beforeCommit('notes/notes', ({ changes }) => {
    if (changes.length === 1) return
    for (;;) for (const change of changes) JSON.stringify(change)
})\n";
    assert_timeouts_keep_no_runtime(body, || before_commit_over(BATCH), Duration::from_millis(3), before_commit_over(1));
}

/// The hook ends inside the conversion of a batch to a request: each `db.batch` sends the batch as JSON text.
#[test]
fn a_before_commit_hook_that_writes_its_batch_in_a_loop_keeps_no_runtime() {
    let body = "hooks.beforeCommit('notes/notes', async ({ changes, db }) => {
    if (changes.length === 1) return
    for (let round = 0; ; round++) {
        try {
            await db.batch(changes.map((change) => ({ create: 'notes/notes', record: { title: `r${round}`, owner: change.record.owner } })))
        } catch {
            // A refused batch is no part of the case: the loop goes on until the budget ends it.
        }
    }
})\n";
    assert_timeouts_keep_no_runtime(body, || before_commit_over(BATCH), Duration::from_millis(3), before_commit_over(1));
}

/// The hook ends inside a promise job: each step of the loop is a job of the queue.
#[test]
fn a_before_commit_hook_that_ends_inside_a_promise_job_keeps_no_runtime() {
    let body = "hooks.beforeCommit('notes/notes', async ({ changes }) => {
    if (changes.length === 1) return
    for (;;) await null
})\n";
    assert_timeouts_keep_no_runtime(body, || before_commit_over(BATCH), Duration::from_millis(3), before_commit_over(1));
}

/// A note whose `data` is a JSON array of `{}` of about `bytes` bytes: many small objects, as a client can send in a
/// `json` field.
fn large_json_note(bytes: usize) -> Row {
    let mut row = note("n", "large");
    row.insert("data".to_string(), Value::Json(serde_json::Value::Array(vec![serde_json::json!({}); bytes / 3])));
    row
}

/// An empty `before` hook ends inside the copy of a large record into the hook (the JSON text of the input, its parse
/// and the freeze of the context): the case of a member, or a guest, that writes about 1 MiB of `{}` in a `json`
/// field, again and again (a client resends a write that ended in `hook_timeout`).
#[test]
fn an_empty_before_hook_that_ends_inside_the_copy_of_a_large_record_keeps_no_runtime() {
    let body = "hooks.before('notes/notes', 'create', () => {})\n";
    let cpu = Duration::from_millis(1);
    assert_timeouts_keep_no_runtime(body, || before_create(large_json_note(1024 * 1024)), cpu, before_create(note("n", "small")));
}

/// The hook of each write awaits a db call and then a serve that uses up its CPU budget: the CPU time of the serve is
/// charged to the call, and the turn of the answer starts past the budget. `WRITES` such writes in a row keep no
/// runtime, and the pool serves the next call.
#[test]
fn twenty_before_commit_calls_over_a_large_batch_that_end_at_the_start_of_an_answer_turn_keep_no_runtime() {
    let counts = EngineCounts::new();
    let timer = TestTimer::held();
    let clock: Arc<dyn HookTimer> = timer.clone();
    let settings = PoolSettings { counts: counts.clone(), ..pool_settings(1) };
    // The gate of a write is the title of its first record: each write has its own, because an open gate stays open.
    let body = "hooks.beforeCommit('notes/notes', async ({ changes, db }) => {
    const copies = changes.map((change) => ({ ...change.record }))
    await db.get('notes/notes', changes[0].id)
    if (copies.length > 1) await __test.wait(copies[0].title)
})\n";
    let pool = match Pool::start_with_timer(bundle(&format!("{POOL_PRELUDE}{body}")), Arc::new(pool_schema()), settings, clock) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    for write in 0..WRITES {
        let gate = format!("write {write}");
        pool.gate_hooks_for_tests(&gate);
        let mut call = before_commit_over(BATCH);
        if let HookInput::BeforeCommit { changes } = &mut call.input
            && let Some(record) = changes.first_mut().and_then(|change| change.record.as_mut())
        {
            record.insert("title".to_string(), Value::Text(gate.clone()));
        }
        let mut lease = pool.lease().unwrap_or_else(|_| panic!("the pool gave no lease"));
        let deadline = HookDeadline { cpu: Some(SHORT), wall: timer.now() + Duration::from_secs(3600) };
        let (sender, running) = std::sync::mpsc::channel();
        ferrobase_log::thread(SERVING)
            .spawn(move || {
                let reply = lease.call(call, &mut MemoryTx::default(), deadline).reply;
                drop(lease);
                let _ = sender.send(reply);
            })
            .unwrap();
        // The gate holds the serve on the serving thread: its CPU clock moves by the budget.
        seen(&pool, &format!("wait:{gate}"));
        timer.advance_cpu_of(SERVING, SHORT);
        pool.open_for_tests(&gate);
        assert_eq!(within_guard(&running, "the end of the call"), Err(HookError::Timeout(TimeoutKind::Cpu)), "write {write}");
    }
    let mut lease = pool.lease().unwrap_or_else(|_| panic!("the pool gave no lease"));
    let next = lease.call(before_commit_over(1), &mut MemoryTx::default(), HookDeadline { cpu: Some(SHORT), wall: far() }).reply;
    drop(lease);
    assert!(next.is_ok(), "the pool serves the next call: {next:?}");
    assert_eq!(pool.counts().write_recreations, u64::try_from(WRITES).unwrap());
    assert_eq!(counts.kept(), 0, "runtimes kept aside");
}
