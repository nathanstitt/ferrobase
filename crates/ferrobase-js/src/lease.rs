//! A lease: one write runtime, held for the session of one transaction (docs/specs/2026-12-06-js-runtime-3-design.md,
//! sections 8.3 and 8.4). Its hook calls run on the runtime thread of its slot; the lease loops on the events of each
//! call and gives each database request of the hook to the transaction server of the writer.
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

#[cfg(not(feature = "test-support"))]
use ferrobase_data::DbError;

/// The hang guard of a held wait of a lease (tests only, `HookTimer::held`): a failure path, which no passing test
/// reaches. The wait then cuts the call and ends with a failure of its own (`HANG_GUARD_FAILURE`), so the test fails at
/// its assertion and does not hang.
const HELD_HANG_GUARD: Duration = Duration::from_secs(60);

/// The failure of a held wait of a lease that reached `HELD_HANG_GUARD`.
const HANG_GUARD_FAILURE: &str = "the held wait of the lease reached its hang guard (a test failure)";

/// The request of `__test.mark('lease-wall-end')` (feature `test-support`): on a held timer, the lease ends its wait at
/// it as at its wall end on the real clock, while the engine still runs the call. A test reaches the wall end of a lease
/// with it and with no real time.
#[cfg(feature = "test-support")]
const HELD_WALL_END: &str = "mark:lease-wall-end";
use ferrobase_data::{
    HookAuthority, HookCall, HookDeadline, HookError, HookInput, HookKind, HookOutcome, HookReply, HookSession, HookTable, OffboardInput,
    Operation, PackageName, Row, SeatActor, SeatInput, SeatUser, TimeoutKind, TxRequest, TxServer, User, Value as RowValue, WriteSource,
};
use serde_json::{Map, Value, json};

use crate::pool::{Generation, Shared};
use crate::primitives::{
    CallScope, CrossEnqueue, check_enqueue, error_text, hook_request, is_primitive, read_memory, reply_text, secret_in_lease,
};
use crate::queue::Kind;
use crate::side::{refused_in_hook, side_kind};
use crate::trace::{Outcome, record_end};
use crate::{CallEnd, CallEvent, CallStart, CallTarget, EventSink, RuntimeThread, ThreadGone, TimeoutOf, TraceContext};
use ferrobase_data::hook_input::{Part, context_text};

/// One write runtime, held for one transaction: the session of a client batch, or a server session (the write or the
/// transaction of a call on a shared thread). Dropping it frees the runtime, and for a server session one server
/// session of the cap.
///
/// A lease does not keep the pool alive: after the drop of the pool, its calls fail.
pub struct Lease {
    shared: Arc<Shared>,
    slot: usize,
    /// The kind of the session, which its drop gives back to the queue.
    kind: Kind,
    thread: Weak<Mutex<RuntimeThread>>,
    /// The generation of the runtime of the slot: its table, its source map and its build id.
    generation: Arc<Generation>,
    /// The calls of this lease that wait for their end, the outermost first: a call that a hook makes through a write
    /// is nested in the last one.
    active: Vec<u64>,
    /// True when the thread of the slot ended: the slot becomes dead at the drop.
    gone: bool,
    /// For each serve that runs, the outermost first: the CPU time that the serves nested in it charged so far. A serve
    /// charges its own CPU time less that (ruling 2 of the plan of hook limits that count CPU time).
    charges: Vec<Duration>,
}

impl Lease {
    pub(crate) fn new(
        shared: Arc<Shared>,
        slot: usize,
        kind: Kind,
        thread: Weak<Mutex<RuntimeThread>>,
        generation: Arc<Generation>,
    ) -> Lease {
        Lease { shared, slot, kind, thread, generation, active: Vec::new(), gone: false, charges: Vec::new() }
    }

    /// The number of the slot of the lease.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn slot_for_tests(&self) -> usize {
        self.slot
    }

    /// Runs `work` on the thread of the slot. `ThreadGone` when the thread ended or the pool dropped it.
    fn on_thread(&mut self, work: impl FnOnce(&RuntimeThread) -> Result<(), ThreadGone>) -> Result<(), ThreadGone> {
        let result = match self.thread.upgrade() {
            Some(thread) => work(&thread.lock().unwrap_or_else(PoisonError::into_inner)),
            None => Err(ThreadGone),
        };
        if result.is_err() {
            self.gone = true;
        }
        result
    }

    /// True when the answers of the call `id` went over its memory limit.
    fn over(&self, id: u64) -> bool {
        self.thread.upgrade().is_some_and(|thread| thread.lock().unwrap_or_else(PoisonError::into_inner).call_over(id))
    }

    /// Serves one request of a hook: its text as a `TxRequest`, on `tx`; the reply as text. What the request may do
    /// comes from `scope`, the kind of the call that made it, not from the text (spec 8.6). `payload` is the bytes beside
    /// the request.
    fn serve(
        &mut self,
        (text, payload): (&str, Option<&[u8]>),
        tx: &mut dyn TxServer,
        scope: &CallScope,
        (package, request_id): (&PackageName, &str),
    ) -> String {
        // A hook holds a write runtime: no side request (fetch, a timer, a body stream) works in it.
        if side_kind(text).is_some() {
            return refused_in_hook();
        }
        let who = (package, &self.generation.access, self.generation.grants.as_ref());
        // A token or a code request needs the key of the pool and the clock, not the transaction of the write.
        if is_primitive(text) {
            let pool = self.shared.pool.get().and_then(Weak::upgrade);
            if let Some(answer) = pool.and_then(|pool| secret_in_lease(scope, text, &pool, who)) {
                return answer;
            }
        }
        let request = if is_primitive(text) {
            // The schema plans an `expand`. The pool is attached to the database before any call.
            let schema = self.shared.pool.get().and_then(Weak::upgrade).and_then(|pool| pool.database()).map(|database| database.schema());
            // A lease holds a write runtime: its memory limit bounds the reads of the hook (owner answer O3).
            hook_request(scope, (text, payload), schema.as_deref(), who, read_memory(self.shared.runtime.memory_bytes))
        } else {
            // A request of `__test` (feature `test-support`): a gate of the test, or a `Sql` request with the text
            // (`wait:<name>`, `mark:<name>`), which the transaction server of a test reads. With no test functions,
            // only the primitive makes requests.
            #[cfg(feature = "test-support")]
            {
                if self.shared.threads.hook_test_request(text, &self.shared.changes) {
                    return "null".to_string();
                }
                Ok(TxRequest::Sql { text: text.to_string(), params: Vec::new(), scope: None })
            }
            #[cfg(not(feature = "test-support"))]
            Err(error_text(&DbError {
                code: "server_error",
                message: "a request of a hook is not a request of the database primitive".to_string(),
                field: None,
                reason: None,
            }))
        };
        let mut cross = None;
        if let Ok(TxRequest::Enqueue(job)) = &request {
            if let Err(refusal) = check_enqueue(&self.generation.registrations, job) {
                return error_text(&refusal);
            }
            cross = CrossEnqueue::of(package, job);
        }
        match request {
            Ok(request) => {
                let reply = tx.serve(request, self);
                if let Some(cross) = cross {
                    cross.log(package, &reply, request_id);
                }
                reply_text(&reply)
            }
            Err(answer) => answer,
        }
    }

    /// `serve`, the charge of the serve (ruling 2 of the plan of hook limits that count CPU time): the CPU time of the
    /// serving thread in it, on the clock of the pool's timer, less what the serves nested in it charged; and the
    /// charges that the serves nested in it sent (the requests of the nested calls). A failed read of the CPU clock
    /// counts the wall time of the serve (fail closed).
    fn serve_charged(
        &mut self,
        request: (&str, Option<&[u8]>),
        tx: &mut dyn TxServer,
        scope: &CallScope,
        of: (&PackageName, &str),
    ) -> (String, Duration, Duration) {
        let timer = self.shared.timer.clone();
        let (wall, cpu) = (timer.now(), timer.thread_cpu());
        self.charges.push(Duration::ZERO);
        let reply = self.serve(request, tx, scope, of);
        let nested = self.charges.pop().unwrap_or_default();
        let total = cpu
            .and_then(|start| timer.thread_cpu().map(|end| end.saturating_sub(start)))
            .unwrap_or_else(|| timer.now().saturating_duration_since(wall));
        let charge = total.saturating_sub(nested);
        if let Some(outer) = self.charges.last_mut() {
            *outer = outer.saturating_add(charge.saturating_add(nested));
        }
        (reply, charge, nested)
    }

    /// Waits for the end of the call `id`, and serves its requests, until `deadline` on the real clock.
    ///
    /// The CPU time of an end is the runtime CPU time that the engine sent (`CallEvent::Used`) and the sum of the
    /// charges that this wait sent for the call and its nested calls. The engine drops the answer of a request of a
    /// call that ended (a `Floating` end: the call settled while a serve ran; an end at a limit during a serve) with its
    /// charge, so its budget does not see that charge; the call has ended then. The sum here still counts it, so the
    /// writer's CPU sums of the transaction miss no serve.
    fn run(
        &mut self,
        id: u64,
        events: &std::sync::mpsc::Receiver<CallEvent>,
        tx: &mut dyn TxServer,
        deadline: Instant,
        (scope, call_package, request_id): (&CallScope, &PackageName, &str),
    ) -> Waited {
        // With a held timer (`HookTimer::held`, tests only) the deadline is on the timer's clock: the engine ends the call
        // there, and the wait ends on the real clock only at the hang guard of the tests, a failure path.
        let held = ferrobase_data::timer_is_held(self.shared.timer.as_ref());
        let (mut used, mut sent) = (None, Duration::ZERO);
        loop {
            let event = if held {
                events.recv_timeout(HELD_HANG_GUARD)
            } else {
                let rest = deadline.saturating_duration_since(Instant::now());
                if rest.is_zero() {
                    return Waited::Deadline;
                }
                events.recv_timeout(rest)
            };
            match event {
                #[cfg(feature = "test-support")]
                Ok(CallEvent::Request { text, .. }) if held && text == HELD_WALL_END => return Waited::Deadline,
                Ok(CallEvent::Started) => {}
                Ok(CallEvent::Request { text, .. }) if is_primitive(&text) && self.over(id) => {
                    // The answers of the call went over its memory limit (the M5 ruling): it ends `OutOfMemory`, and
                    // no more of its requests is served.
                }
                Ok(CallEvent::Request { request, text, bytes, package }) => {
                    let of = (package.as_ref().unwrap_or(call_package), request_id);
                    let (reply, charge, nested) = self.serve_charged((&text, bytes.as_deref()), tx, scope, of);
                    sent = sent.saturating_add(charge).saturating_add(nested);
                    // A thread that ended disconnects the events too: the next wait sees it.
                    let _ = self.on_thread(|thread| thread.answer_with_charge(id, request, reply, charge));
                }
                Ok(CallEvent::Used { cpu }) => used = Some(cpu),
                Ok(CallEvent::Ended(end)) => return Waited::Ended(end, used.map(|ran| ran.saturating_add(sent))),
                Err(RecvTimeoutError::Timeout) if held => return Waited::HangGuard,
                Err(RecvTimeoutError::Timeout) => return Waited::Deadline,
                Err(RecvTimeoutError::Disconnected) => return Waited::Gone,
            }
        }
    }
}

/// How the wait for a call ended.
enum Waited {
    /// The end, and the CPU time that the call used (`None` when the engine sent none).
    Ended(CallEnd, Option<Duration>),
    Deadline,
    Gone,
    /// A held wait reached `HELD_HANG_GUARD` (tests only): a failure that no test accepts.
    HangGuard,
}

impl HookSession for Lease {
    fn table(&self) -> &HookTable {
        &self.generation.registrations.hooks
    }

    /// Runs one hook on the runtime of the lease. The wall end is on the real clock (the writer gives `Deadline::real`);
    /// the call gets the same instant on the clock of the pool's timer. With a held timer (`HookTimer::held`) the wall end
    /// is on the timer's clock, and the call gets it as it is.
    ///
    /// The engine ends the call at its CPU budget (`HookError::Timeout(Cpu)`) or at its wall end (`Timeout(Wall)`). The
    /// wait of the lease ends at the wall end too: the call is then cut, and the reply is `Timeout(Wall)`, with no wait
    /// for the JS to stop. The CPU time of the outcome is the runtime CPU time that the engine counted and the charges
    /// that the lease sent (ruling 2, `Lease::run`); when the engine sent none (the call did not end in the engine), it
    /// is the wall time of the call on the clock of the pool's timer (fail closed).
    fn call(&mut self, call: HookCall, tx: &mut dyn TxServer, deadline: HookDeadline) -> HookOutcome {
        let span = self.span_of(&call);
        let started = Instant::now();
        let timer_started = self.shared.timer.now();
        let (reply, outcome, used) = span.in_scope(|| self.call_in_span(call, tx, deadline));
        record_end(&span, started, outcome);
        let cpu = used.unwrap_or_else(|| self.shared.timer.now().saturating_duration_since(timer_started));
        // The value that the limits count. With no count of the engine it is the wall time, and the span says so.
        span.record("cpu_us", u64::try_from(cpu.as_micros()).unwrap_or(u64::MAX));
        if used.is_none() {
            span.record("cpu_measured", false);
        }
        HookOutcome { reply, cpu }
    }
}

impl Lease {
    /// The span of a hook call (spec 12.2, item 2): `debug`, with the fields of the call; `duration_us`, `outcome` and
    /// `reason` are recorded at its end. Its parent is the current span: the `write` of the batch.
    fn span_of(&self, call: &HookCall) -> tracing::Span {
        let user = match &call.input {
            HookInput::Guard { user, .. } => Some(user),
            _ => call.origin.caller.as_ref(),
        };
        let user = user.map(|user| user.id.as_str());
        let (collection, operation) = (&call.collection, call.operation.map(Operation::as_str));
        let (request_id, depth, build_id) = (call.origin.request_id.as_str(), call.origin.depth, self.generation.build_id());
        let package = self.generation.registrations.package_of(call.index).map(PackageName::as_str);
        macro_rules! hook_span {
            ($name:literal, $kind:literal) => {
                tracing::debug_span!(
                    $name,
                    package,
                    kind = $kind,
                    collection = %collection,
                    operation,
                    request_id,
                    user.id = user,
                    depth,
                    build_id,
                    duration_us = tracing::field::Empty,
                    outcome = tracing::field::Empty,
                    reason = tracing::field::Empty,
                    cpu_us = tracing::field::Empty,
                    cpu_measured = tracing::field::Empty,
                )
            };
        }
        match call.kind {
            HookKind::Guard => hook_span!("ferrobase.guard", "guard"),
            HookKind::Before => hook_span!("ferrobase.before", "before"),
            HookKind::BeforeCommit => hook_span!("ferrobase.before_commit", "before_commit"),
            HookKind::Offboard => hook_span!("ferrobase.offboard", "offboard"),
            HookKind::Seat => hook_span!("ferrobase.seat", "seat"),
        }
    }

    /// The body of `HookSession::call`, in the span of the call: the result and the outcome of the span. A rejection
    /// is a normal answer: a `debug` event (spec 12.2, item 5).
    fn call_in_span(
        &mut self,
        call: HookCall,
        tx: &mut dyn TxServer,
        deadline: HookDeadline,
    ) -> (Result<HookReply, HookError>, Outcome, Option<Duration>) {
        let (result, outcome, used) = self.call_now(call, tx, deadline);
        let outcome = match (&result, outcome) {
            (_, Some(outcome)) => outcome,
            (Ok(_), None) => Outcome::OK,
            (Err(HookError::Rejected { reason, .. }), None) => {
                tracing::debug!(reason = %reason, "rejected_by_hook: the hook rejected the write");
                Outcome::REJECTED
            }
            // A refusal of a rule or of a value that the hook did not catch: a normal answer to the client too.
            (Err(HookError::Denied | HookError::InvalidRow { .. } | HookError::RowTooLarge { .. }), None) => Outcome::REJECTED,
            (Err(HookError::OutOfMemory), None) => Outcome { outcome: "out_of_memory", reason: None },
            (Err(HookError::Timeout(TimeoutKind::Cpu)), None) => Outcome { outcome: "timeout", reason: Some("cpu") },
            (Err(HookError::Timeout(TimeoutKind::Wall)), None) => Outcome { outcome: "timeout", reason: Some("call") },
            (Err(HookError::Failed(_) | HookError::Threw { .. }), None) => Outcome::ERROR,
        };
        (result, outcome, used)
    }

    /// The call, the outcome of its span when the result alone does not give it (a time-out of a turn or a load, a
    /// thread that ended), and its CPU time (`Lease::run`).
    fn call_now(
        &mut self,
        call: HookCall,
        tx: &mut dyn TxServer,
        deadline: HookDeadline,
    ) -> (Result<HookReply, HookError>, Option<Outcome>, Option<Duration>) {
        let input = match input_text(&call) {
            Ok(input) => input,
            Err(error) => return (Err(HookError::Failed(format!("the input of the hook cannot be sent: {error}"))), None, None),
        };
        // A guard reads as the user of its write: the scope carries that user, and each read of the guard takes it. A seat
        // rule has no request at all.
        let scope = match &call.input {
            HookInput::Guard { user, .. } => CallScope::Guard { user: user.clone() },
            HookInput::Seat(_) => CallScope::Seat,
            _ => CallScope::Hook,
        };
        let target = CallTarget::Hook { kind: call.kind, index: call.index };
        let drove = self.drive(target, input, call.origin.clone(), &scope, tx, deadline);
        let record = match &call.input {
            HookInput::Before { record, .. } => Some(record),
            _ => None,
        };
        let result = drove.ended.and_then(|end| result_of(call.kind, call.operation, record, end, &self.generation));
        (result, drove.outcome, drove.used)
    }

    /// One top-level call of `target` with the context `input` (JSON text), served by `tx` on the calling thread until its
    /// end, its CPU budget `deadline.cpu` (the engine ends it there) or its wall end `deadline.wall`. That end is on the
    /// real clock; with a held timer (`HookTimer::held`) it is on the timer's clock. It is the body of
    /// `HookSession::call` for each kind of target. A zero CPU budget or a past wall end refuses the call before it
    /// starts. The end of the lease's wait at the wall end is `Timeout(Wall)`.
    fn drive(
        &mut self,
        target: CallTarget,
        input: String,
        origin: ferrobase_data::Origin,
        scope: &CallScope,
        tx: &mut dyn TxServer,
        HookDeadline { cpu, wall: deadline }: HookDeadline,
    ) -> Drove {
        let held = ferrobase_data::timer_is_held(self.shared.timer.as_ref());
        let now = if held { self.shared.timer.now() } else { Instant::now() };
        if let Some(kind) = past_at_start(cpu, deadline, now) {
            return Drove::refused(HookError::Timeout(kind), None);
        }
        // The package of the call is the package of the registration of its target (ruling 5 of plan 4a-2): a request of a
        // global (the shared natives) has no package of its own, and is served for this one.
        let Some(package) = self.generation.package_of(target) else {
            return Drove::refused(HookError::Failed("the registration of the call has no package".to_string()), None);
        };
        let call_deadline = if held { deadline } else { self.shared.timer.now() + deadline.saturating_duration_since(Instant::now()) };
        let id = self.shared.call_id();
        let (sender, events) = std::sync::mpsc::channel();
        let request_id = origin.request_id.clone();
        let start = CallStart {
            id,
            parent: self.active.last().copied(),
            target,
            input,
            origin,
            deadline: call_deadline,
            // A hook call of a write runtime: its deadline is the end of its run.
            run_limit: None,
            // A nested call gets the deadline of its outer call; the engine reads only the budget of the outermost call.
            cpu,
            events: EventSink::Std(sender),
            trace: TraceContext::capture(),
            // A hook holds a write runtime: it has no timers.
            clock: None,
            // `Date` of the hook still follows a clock that drives it.
            date_clock: self.shared.pool.get().and_then(Weak::upgrade).and_then(|pool| pool.call_clock()),
            permits: None,
            turn_limit: None,
            memory_bytes: None,
            // A write runtime starts its calls in arrival order.
            ahead: false,
        };
        let thread_ended = Some(Outcome { outcome: "recreated", reason: Some("thread_ended") });
        if self.on_thread(|thread| thread.begin(start)).is_err() {
            return Drove::refused(HookError::Failed("the runtime thread of the session ended".to_string()), thread_ended);
        }
        self.active.push(id);
        let charges = self.charges.len();
        // A panic of the transaction server (the writer catches it: it fails only its batch) must not leave the call
        // waiting in the engine with its runtime: the engine reads no deadline of a call that waits. So an unwind
        // cuts the call, and the lease forgets it, before the panic goes on.
        let waited =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.run(id, &events, tx, deadline, (scope, &package, &request_id))));
        self.active.pop();
        let waited = match waited {
            Ok(waited) => waited,
            Err(panic) => {
                // The serves that the unwind left do not charge.
                self.charges.truncate(charges);
                let _ = self.on_thread(|thread| thread.cut(id));
                std::panic::resume_unwind(panic);
            }
        };
        match waited {
            Waited::Ended(end, used) => {
                let outcome = match end_of(&end) {
                    CallEnd::Recreated(reason) => {
                        self.gone = true;
                        Some(Outcome { outcome: "recreated", reason: Some(reason) })
                    }
                    CallEnd::Timeout(of) => Some(Outcome { outcome: "timeout", reason: Some(timeout_reason(*of)) }),
                    _ => None,
                };
                Drove { ended: Ok(end), outcome, used }
            }
            Waited::Deadline => {
                let _ = self.on_thread(|thread| thread.cut(id));
                Drove::refused(HookError::Timeout(TimeoutKind::Wall), None)
            }
            Waited::HangGuard => {
                let _ = self.on_thread(|thread| thread.cut(id));
                Drove::refused(HookError::Failed(HANG_GUARD_FAILURE.to_string()), None)
            }
            Waited::Gone => {
                self.gone = true;
                Drove::refused(HookError::Failed("the runtime thread of the session ended".to_string()), thread_ended)
            }
        }
    }
}

/// What `Lease::drive` gives: the end of the call, the outcome of its span when the result alone does not give it, and
/// the CPU time of the call (`Lease::run`; `None` when the engine sent none).
struct Drove {
    ended: Result<CallEnd, HookError>,
    outcome: Option<Outcome>,
    used: Option<Duration>,
}

impl Drove {
    /// A call that did not end in the engine.
    fn refused(error: HookError, outcome: Option<Outcome>) -> Drove {
        Drove { ended: Err(error), outcome, used: None }
    }
}

/// The end of a call that is past at its start, at `now`: a past wall end `deadline`, else a zero CPU budget `cpu`. A
/// call past the two ends names the wall end, as at a turn edge (`engine::past_end`), so the two places give one reason.
fn past_at_start(cpu: Option<Duration>, deadline: Instant, now: Instant) -> Option<TimeoutKind> {
    if now >= deadline {
        return Some(TimeoutKind::Wall);
    }
    cpu.is_some_and(|cpu| cpu.is_zero()).then_some(TimeoutKind::Cpu)
}

impl Lease {
    /// One top-level call of `target` with the context `input`, served by `tx` on the calling thread until its end or
    /// `deadline` (the body of `HookSession::call`, for a target that is not a hook): the data step of a migration. The
    /// requests of the call are those of a data step (`CallScope::DataStep`). The `deadline` is as for `call`: on the
    /// real clock, or on the clock of a held timer (see [`Lease::deadline_after`]). The result is the JSON text that the
    /// function returned.
    ///
    /// # Errors
    ///
    /// `HookError::Threw` (with the stack mapped through the source map) or `HookError::Failed` for a throw,
    /// `HookError::Timeout` (of the kind `Wall`) at the deadline, `HookError::OutOfMemory`, and `HookError::Failed` for the
    /// other ends.
    pub fn call_target(
        &mut self,
        target: CallTarget,
        input: String,
        tx: &mut dyn TxServer,
        deadline: Instant,
    ) -> Result<String, HookError> {
        let origin = ferrobase_data::Origin::new("migration".to_string(), None);
        let started = Instant::now();
        let package = self.generation.package_of(target).map(|package| package.as_str().to_string());
        let span = tracing::debug_span!("ferrobase.migration_step", package, build_id = self.generation.build_id());
        let deadline = HookDeadline { cpu: None, wall: deadline };
        let Drove { ended, outcome, .. } = span.in_scope(|| self.drive(target, input, origin, &CallScope::DataStep, tx, deadline));
        let outcome = match (&ended, outcome) {
            (_, Some(outcome)) => outcome,
            (Ok(_), None) => Outcome::OK,
            (Err(HookError::Timeout(_)), None) => Outcome { outcome: "timeout", reason: Some("call") },
            (Err(HookError::OutOfMemory), None) => Outcome { outcome: "out_of_memory", reason: None },
            (Err(_), None) => Outcome::ERROR,
        };
        record_end(&span, started, outcome);
        ended.and_then(|end| match end_of(&end) {
            CallEnd::Done { result, .. } => Ok(result.clone()),
            _ => result_of(HookKind::BeforeCommit, None, None, end, &self.generation).map(|_| String::new()),
        })
    }

    /// The timer of the pool: the clock of the deadline of `deadline_after`, for the work that a call serves on its own.
    #[must_use]
    pub fn timer(&self) -> Arc<dyn ferrobase_data::HookTimer> {
        self.shared.timer.clone()
    }

    /// The deadline of a call of `limit` from now, as `call` and `call_target` take it: on the real clock, or on the
    /// clock of the timer of the pool when that timer is held (tests only).
    #[must_use]
    pub fn deadline_after(&self, limit: Duration) -> Instant {
        if ferrobase_data::timer_is_held(self.shared.timer.as_ref()) { self.shared.timer.now() + limit } else { Instant::now() + limit }
    }
}

/// The end inside a `Floating` end.
fn end_of(end: &CallEnd) -> &CallEnd {
    match end {
        CallEnd::Floating(inner) => end_of(inner),
        other => other,
    }
}

/// The `reason` of a time-out in the span of a call.
pub(crate) fn timeout_reason(of: TimeoutOf) -> &'static str {
    match of {
        TimeoutOf::Call => "call",
        TimeoutOf::Cpu => "cpu",
        TimeoutOf::Turn => "turn",
        TimeoutOf::Load => "load",
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        // The thread of an old slot, or of a slot whose thread ended, leaves the queue here. Its drop joins it: it goes
        // to a helper thread, as for a place (`Place::drop`), never on the thread that ends the lease (the writer, for a
        // client batch; review 7 of 3a, item 3).
        if let Some(thread) = self.shared.queue.give_back(self.slot, self.kind, self.gone) {
            crate::shared::drop_later(&self.shared, thread);
        }
        self.shared.release(&self.generation);
    }
}

/// The message of `NoRuntime::call`.
const NO_RUNTIME: &str = "a session with no runtime got a hook call";

/// The session of a transaction that no hook can need (spec section 8.5): the table of the pool, and no runtime.
pub(crate) struct NoRuntime {
    /// The table with no guard, no `before` hook and no `beforeCommit` hook.
    pub(crate) table: HookTable,
}

impl HookSession for NoRuntime {
    fn table(&self) -> &HookTable {
        &self.table
    }

    /// Never reached: the session is made only for a table with no guard, no `before` hook and no `beforeCommit` hook
    /// (`Pool::no_hooks_session` asserts it), so the writer has no hook to call.
    fn call(&mut self, _call: HookCall, _tx: &mut dyn TxServer, _deadline: HookDeadline) -> HookOutcome {
        HookOutcome { reply: Err(HookError::Failed(NO_RUNTIME.to_string())), cpu: Duration::ZERO }
    }
}

/// The result of a hook call that ended with `end` (spec sections 9.1 and 9.2). The stack of a throw is mapped through
/// the source map of `shared`'s bundle (spec 12.3). The end of the CPU budget is `Timeout(Cpu)`; each other time-out (the
/// wall end of the call or of a parent, a cut, a load) is `Timeout(Wall)`. `given` is the record of the input of a
/// `before` hook.
fn result_of(
    kind: HookKind,
    operation: Option<Operation>,
    given: Option<&Row>,
    end: CallEnd,
    generation: &Generation,
) -> Result<HookReply, HookError> {
    match end {
        CallEnd::Done { result, record } => match kind {
            HookKind::Guard if result != "null" => Err(HookError::Failed("a guard returned a value; it can only reject".to_string())),
            HookKind::Before if result != "null" => {
                Err(HookError::Failed("a before hook must change record in place and return nothing".to_string()))
            }
            HookKind::Before if matches!(operation, Some(Operation::Create | Operation::Update)) => given
                .zip(record)
                .and_then(|(given, patch)| patched_row(given, &patch))
                .map(HookReply::Record)
                .ok_or_else(|| HookError::Failed("the record of a create or update hook is not a JSON object".to_string())),
            HookKind::Offboard => offboard_reply(&result),
            HookKind::Guard | HookKind::Before | HookKind::BeforeCommit | HookKind::Seat => Ok(HookReply::Done),
        },
        CallEnd::Thrown { code, reason, field, message, stack } => match (code.as_deref(), reason) {
            (Some("rejected"), Some(reason)) => Err(HookError::Rejected { reason, message, field }),
            (Some("rule_denied"), _) => Err(HookError::Denied),
            (Some("invalid_row"), _) => Err(HookError::InvalidRow { field, message }),
            (Some("row_too_large"), _) => Err(HookError::RowTooLarge { field }),
            _ if stack.is_empty() => Err(HookError::Failed(message)),
            _ => Err(HookError::Threw { message, stack: generation.map_stack(&stack) }),
        },
        CallEnd::OutOfMemory => Err(HookError::OutOfMemory),
        CallEnd::Timeout(TimeoutOf::Cpu) => Err(HookError::Timeout(TimeoutKind::Cpu)),
        CallEnd::Timeout(TimeoutOf::Call | TimeoutOf::Turn | TimeoutOf::Load) => Err(HookError::Timeout(TimeoutKind::Wall)),
        CallEnd::NeverEnds => Err(HookError::Failed("the call awaits a promise that nothing resolves".to_string())),
        CallEnd::Floating(inner) => result_of(kind, operation, given, *inner, generation),
        CallEnd::LoadFailed(reason) => Err(HookError::Failed(format!("the load of the runtime failed: {reason}"))),
        CallEnd::Recreated(reason) => Err(HookError::Failed(format!("the runtime thread of the session ended: {reason}"))),
    }
}

/// The reply of an offboard hook that returned the JSON text `result` (ruling C2): nothing, or a flat object whose each value
/// is a whole number of 0 or more. The data layer checks the keys and the limits of the counts.
fn offboard_reply(result: &str) -> Result<HookReply, HookError> {
    if result == "null" {
        return Ok(HookReply::Done);
    }
    let bad = || HookError::Failed("an offboard hook returns nothing or a flat object of whole counts of 0 or more".to_string());
    let fields: Map<String, Value> = ferrobase_json::from_str(result).map_err(|_| bad())?;
    let counts = fields.into_iter().map(|(key, value)| value.as_u64().map(|count| (key, count)).ok_or_else(bad));
    Ok(HookReply::Counts(counts.collect::<Result<_, _>>()?))
}

/// The answer of a create or update `before` hook (`recordPatch` of `server_module.js`).
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Patch {
    set: Map<String, Value>,
    removed: Vec<String>,
}

/// The row `given` to a hook with the answer `patch` of the hook; `None` when `patch` is not such an answer. Each value
/// that the hook set is read as `Value::from_json` reads it; the write path then checks it against its field. A field
/// that the hook did not set stays as it was, so a stored json value stays its text.
fn patched_row(given: &Row, patch: &str) -> Option<Row> {
    let Patch { set, removed } = ferrobase_json::from_str(patch).ok()?;
    let mut row = given.clone();
    for name in &removed {
        row.remove(name);
    }
    row.extend(set.into_iter().map(|(name, value)| (name, RowValue::from_json(value))));
    Some(row)
}

/// A user as server code sees it (`ctx.user`): the id, the role, and the session values (`session.kind`,
/// `session.mfa`; 1c spec section 22a), with the package and the reason of a session of kind `package` (null for each
/// other kind; the package-sessions design, R4). Never a credential, a token or a secret of the session.
pub(crate) fn user_value(user: &User) -> Value {
    let session = &user.session;
    json!({
        "id": user.id.as_str(),
        "role": user.role,
        "session": { "kind": session.kind.as_str(), "mfa": session.mfa, "package": session.package, "reason": session.reason },
    })
}

/// The context object of a hook call as JSON text (spec sections 9.1 to 9.3; `client/src/server.d.ts`). `db` is added
/// in the runtime. `user` is the caller of the write (null only for a write that no user caused), `authority` says
/// how the write ran, and `origin` where it came from (the source of the origin of the call).
fn input_text(call: &HookCall) -> Result<String, serde_json::Error> {
    if let HookInput::Seat(input) = &call.input {
        return seat_text(input);
    }
    let caller = || call.origin.caller.as_ref().map_or(Value::Null, user_value);
    let mut context = vec![
        ("authority", Part::Value(Value::String(authority_text(call.authority)?.to_string()))),
        ("origin", Part::Value(Value::String(source_text(call.origin.source)?.to_string()))),
    ];
    match &call.input {
        HookInput::Guard { user, values, old } => {
            context.push(("user", Part::Value(user_value(user))));
            if let Some(values) = values {
                context.push(("values", Part::Row(Some(values))));
            }
            if call.operation != Some(Operation::Create) {
                context.push(("old", Part::Row(old.as_ref())));
            }
        }
        HookInput::Before { record, old } => {
            context.push(("record", Part::Row(Some(record))));
            if call.operation == Some(Operation::Update) {
                context.push(("old", Part::Row(old.as_ref())));
            }
            context.push(("user", Part::Value(caller())));
        }
        HookInput::BeforeCommit { changes } => {
            context.push(("changes", Part::Changes(changes)));
            context.push(("user", Part::Value(caller())));
        }
        HookInput::Offboard { input, .. } => return offboard_text(input),
        HookInput::Seat(_) => {}
    }
    context_text(&context)
}

/// The context of an offboard hook as JSON text (`client/src/server.d.ts`, `OffboardContext`): the leaver as the row was
/// before the delete (its email goes to package server code, which is trusted), the new owner, the actor, the options and
/// the marks. The runtime adds `db` and freezes `options`.
fn offboard_text(input: &OffboardInput) -> Result<String, serde_json::Error> {
    let user = &input.user;
    let to = input.to.as_ref().map_or(Value::Null, |to| json!({ "id": to.id.as_str(), "name": to.name, "role": to.role }));
    let context = json!({
        "user": { "id": user.id.as_str(), "name": user.name, "email": user.email, "username": user.username, "role": user.role },
        "to": to,
        "actor": input.actor.as_ref().map_or(Value::Null, user_value),
        "options": input.options,
        "dryRun": input.dry_run,
        "self": input.self_delete,
    });
    serde_json::to_string(&context)
}

/// The `authority` of a hook context: `user` or `full`. An authority that this runtime does not know fails the call, and
/// the write is refused (fail closed): a hook never gets a wrong claim of how its write ran.
pub(crate) fn authority_text(authority: HookAuthority) -> Result<&'static str, serde_json::Error> {
    match authority {
        HookAuthority::User => Ok("user"),
        HookAuthority::Full => Ok("full"),
        _ => Err(serde::ser::Error::custom("the authority of the hook call has a kind that the runtime does not know")),
    }
}

/// The `origin` of a hook context: `client`, `server`, `hook` or `offboard` (only an `after` hook of a user delete). A
/// source that this runtime does not know fails the call, and the write is refused (fail closed): a hook never gets a
/// wrong claim of where its write came from.
pub(crate) fn source_text(source: WriteSource) -> Result<&'static str, serde_json::Error> {
    match source {
        WriteSource::Client => Ok("client"),
        WriteSource::Server => Ok("server"),
        WriteSource::Hook => Ok("hook"),
        WriteSource::Offboard => Ok("offboard"),
        _ => Err(serde::ser::Error::custom("the origin of the hook call has a source that the runtime does not know")),
    }
}

/// The context of a seat rule as JSON text (`client/src/server.d.ts`, `SeatContext`): `kind`, `user`, `old`, `actor` and
/// `seats`. The runtime adds no `db`: a stub that throws `unavailable_here`.
fn seat_text(input: &SeatInput) -> Result<String, serde_json::Error> {
    let actor = match &input.actor {
        SeatActor::User(id) => json!({ "kind": "user", "id": id.as_str() }),
        SeatActor::Package(name) => json!({ "kind": "package", "name": name.as_str() }),
        SeatActor::Cli => json!({ "kind": "cli" }),
        SeatActor::System => json!({ "kind": "system" }),
        // A new actor kind that this runtime does not know: the call fails, and the write is refused (fail closed).
        _ => return Err(serde::ser::Error::custom("the actor of the seat call has a kind that the runtime does not know")),
    };
    let seats = &input.seats;
    let context = json!({
        "kind": input.kind.as_str(),
        "user": seat_user(&input.user),
        "old": input.old.as_ref().map_or(Value::Null, seat_user),
        "actor": actor,
        "seats": { "live": seats.live, "superusers": seats.superusers, "byRole": seats.by_role },
    });
    serde_json::to_string(&context)
}

/// A user of a seat context: the fields that a seat rule reads. Never a credential or a token.
fn seat_user(user: &SeatUser) -> Value {
    json!({
        "id": user.id,
        "role": user.role,
        "superuser": user.superuser,
        "disabled": user.disabled,
        "email": user.email,
        "username": user.username,
        "name": user.name,
    })
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use ferrobase_data::TimeoutKind;

    use super::past_at_start;
    use crate::call::TimeoutOf;
    use crate::engine::past_end;

    /// The reason of an end at the start of a call on a write runtime is the reason at a turn edge (`past_end`): a call
    /// past its CPU budget and its wall end names the wall end (the call limit), a call past one end names that end.
    /// Mutation: the CPU check first → a call past both ends names the CPU limit at its start and the call limit at a
    /// turn edge.
    #[test]
    fn a_call_past_both_ends_at_its_start_names_the_wall_end_as_at_a_turn_edge() {
        let now = Instant::now();
        let hour = Duration::from_secs(3600);
        let later = now + hour;
        let wall_of = |of: Option<TimeoutOf>| {
            of.map(|of| match of {
                TimeoutOf::Call => TimeoutKind::Wall,
                TimeoutOf::Cpu => TimeoutKind::Cpu,
                other => panic!("no end at a turn edge is {other:?}"),
            })
        };
        let cases = [
            (Some(Duration::ZERO), now, Some(TimeoutKind::Wall)),
            (Some(Duration::ZERO), later, Some(TimeoutKind::Cpu)),
            (Some(hour), now, Some(TimeoutKind::Wall)),
            (None, now, Some(TimeoutKind::Wall)),
            (Some(hour), later, None),
            (None, later, None),
        ];
        for (cpu, deadline, want) in cases {
            assert_eq!(past_at_start(cpu, deadline, now), want, "{cpu:?} {deadline:?}");
            assert_eq!(wall_of(past_end(cpu, deadline, now)), want, "the turn edge: {cpu:?} {deadline:?}");
        }
    }
}
