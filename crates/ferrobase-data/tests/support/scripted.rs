//! A `HookSession` with no JS: each hook is a closure. It records each call with its deadline and the time of the call.
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use ferrobase_data::{HookCall, HookDeadline, HookError, HookOutcome, HookReply, HookSession, HookTable, HookTimer, TimeoutKind, TxServer};

use crate::timer::TestTimer;

/// An explicit transaction of full authority (`Database::transaction_for` with `HookAuthority::Full`): that of a job's
/// or a hook's `db.transaction`, the only kind the tests of this crate open.
pub fn full_transaction(
    db: &ferrobase_data::Database,
    origin: ferrobase_data::Origin,
    session: Box<dyn HookSession>,
) -> Result<ferrobase_data::TxHandle, ferrobase_data::WriteError> {
    db.transaction_for(origin, ferrobase_data::HookAuthority::Full, session)
}

/// One hook: it gets the call, the transaction, the session (for a nested write) and the deadline. It is a
/// shared `Fn`, so that a hook that writes its own collection can run again inside itself (the depth test);
/// a hook with state keeps it in an atomic or a mutex.
pub type Script =
    Arc<dyn Fn(&HookCall, &mut dyn TxServer, &mut dyn HookSession, HookDeadline) -> Result<HookReply, HookError> + Send + Sync>;

/// One call that the session got: the call, its deadline, and the time when the call came.
pub type SeenCall = (HookCall, HookDeadline, Instant);

/// The calls of a session, in order. A test keeps a clone after the session moves into the write.
#[derive(Clone, Default)]
pub struct Seen(pub Arc<Mutex<Vec<SeenCall>>>);

impl Seen {
    /// The number of calls so far.
    pub fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    /// The calls so far.
    pub fn calls(&self) -> Vec<SeenCall> {
        self.0.lock().unwrap().clone()
    }
}

/// The session: `scripts[i]` is the hook with the index `i` of `table`. With a `timer`, the CPU time of a call is
/// what the CPU clock of the calling thread (the writer) moved on that timer during the call; with none, it is zero.
pub struct Scripted {
    pub table: HookTable,
    pub scripts: Vec<Script>,
    pub seen: Seen,
    pub timer: Option<Arc<dyn HookTimer>>,
}

impl Scripted {
    /// A boxed session whose calls use no CPU time, and the record of its calls.
    pub fn boxed(table: HookTable, scripts: Vec<Script>) -> (Box<dyn HookSession>, Seen) {
        let seen = Seen::default();
        (Self::with_seen(table, scripts, &seen), seen)
    }

    /// A boxed session whose calls use no CPU time, and that adds its calls to `seen`.
    pub fn with_seen(table: HookTable, scripts: Vec<Script>, seen: &Seen) -> Box<dyn HookSession> {
        Box::new(Scripted { table, scripts, seen: seen.clone(), timer: None })
    }

    /// A boxed session that reports the CPU time of each call on the clock of `timer`, and the record of its calls.
    pub fn timed(table: HookTable, scripts: Vec<Script>, timer: Arc<dyn HookTimer>) -> (Box<dyn HookSession>, Seen) {
        let seen = Seen::default();
        (Box::new(Scripted { table, scripts, seen: seen.clone(), timer: Some(timer) }), seen)
    }

    fn thread_cpu(&self) -> Duration {
        self.timer.as_ref().and_then(|timer| timer.thread_cpu()).unwrap_or_default()
    }
}

impl HookSession for Scripted {
    fn table(&self) -> &HookTable {
        &self.table
    }

    fn call(&mut self, call: HookCall, tx: &mut dyn TxServer, deadline: HookDeadline) -> HookOutcome {
        self.seen.0.lock().unwrap().push((call.clone(), deadline, Instant::now()));
        let started = self.thread_cpu();
        // A clone of the script, so that the script can pass `self` to `tx.serve` for a nested write.
        let script = self.scripts[call.index].clone();
        let reply = script(&call, tx, self, deadline);
        HookOutcome { reply, cpu: self.thread_cpu().saturating_sub(started) }
    }
}

/// The end of `deadline` that a hook that never ends reaches first, from now: its CPU budget when the budget ends no
/// later than its wall end (a hook on the CPU uses CPU time at most as fast as wall time), else its wall end.
pub fn first_end(deadline: HookDeadline) -> TimeoutKind {
    match deadline.cpu.and_then(|cpu| Instant::now().checked_add(cpu)) {
        Some(end) if end <= deadline.wall => TimeoutKind::Cpu,
        _ => TimeoutKind::Wall,
    }
}

/// A hook that never ends. A lease answers such a call with a time-out at its first end; here the writer gets the
/// same answer at once, with no wait: the limit that the time-out names comes from the deadline that the writer
/// chose, and a test reads that deadline through `Seen`.
pub fn never_ends() -> Script {
    Arc::new(|_, _, _, deadline| Err(HookError::Timeout(first_end(deadline))))
}

/// A hook that uses `cpu` of CPU time on the writer thread and `wall` of wall time in all (at least `cpu`) on `timer`,
/// and then leaves the record as it is. As an engine that counts CPU time, it ends with a CPU time-out when it used the
/// CPU budget of its deadline. Its session must be `Scripted::timed` with `timer`, so that the writer gets its CPU time.
pub fn spends(timer: &Arc<TestTimer>, cpu: Duration, wall: Duration) -> Script {
    let timer = timer.clone();
    Arc::new(move |call, _, _, deadline| {
        timer.advance_writer(cpu);
        timer.advance_wall(wall.saturating_sub(cpu));
        if deadline.cpu.is_some_and(|budget| cpu >= budget) {
            return Err(HookError::Timeout(TimeoutKind::Cpu));
        }
        Ok(record_of(call).map_or(HookReply::Done, HookReply::Record))
    })
}

/// A hook that returns at once and leaves the record as it is.
pub fn keeps() -> Script {
    Arc::new(|call, _, _, _| Ok(record_of(call).map_or(HookReply::Done, HookReply::Record)))
}

/// The record of a `before` call (for a delete hook: `None`, because a delete hook answers `Done`).
pub fn record_of(call: &HookCall) -> Option<ferrobase_data::Row> {
    match (&call.input, call.operation) {
        (_, Some(ferrobase_data::Operation::Delete)) => None,
        (ferrobase_data::HookInput::Before { record, .. }, _) => Some(record.clone()),
        _ => None,
    }
}
