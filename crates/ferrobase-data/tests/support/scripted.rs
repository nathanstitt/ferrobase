//! A `HookSession` with no JS: each hook is a closure. It records each call with its deadline and the time of the call.
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

use ferrobase_data::{HookCall, HookError, HookReply, HookSession, HookTable, TxServer};

/// One hook: it gets the call, the transaction, the session (for a nested write) and the deadline. It is a
/// shared `Fn`, so that a hook that writes its own collection can run again inside itself (the depth test);
/// a hook with state keeps it in an atomic or a mutex.
pub type Script = Arc<dyn Fn(&HookCall, &mut dyn TxServer, &mut dyn HookSession, Instant) -> Result<HookReply, HookError> + Send + Sync>;

/// One call that the session got: the call, its deadline, and the time when the call came.
pub type SeenCall = (HookCall, Instant, Instant);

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

/// The session: `scripts[i]` is the hook with the index `i` of `table`.
pub struct Scripted {
    pub table: HookTable,
    pub scripts: Vec<Script>,
    pub seen: Seen,
}

impl Scripted {
    /// A boxed session and the record of its calls.
    pub fn boxed(table: HookTable, scripts: Vec<Script>) -> (Box<dyn HookSession>, Seen) {
        let seen = Seen::default();
        (Self::with_seen(table, scripts, &seen), seen)
    }

    /// A boxed session that adds its calls to `seen`.
    pub fn with_seen(table: HookTable, scripts: Vec<Script>, seen: &Seen) -> Box<dyn HookSession> {
        Box::new(Scripted { table, scripts, seen: seen.clone() })
    }
}

impl HookSession for Scripted {
    fn table(&self) -> &HookTable {
        &self.table
    }

    fn call(&mut self, call: HookCall, tx: &mut dyn TxServer, deadline: Instant) -> Result<HookReply, HookError> {
        self.seen.0.lock().unwrap().push((call.clone(), deadline, Instant::now()));
        // A clone of the script, so that the script can pass `self` to `tx.serve` for a nested write.
        let script = self.scripts[call.index].clone();
        script(&call, tx, self, deadline)
    }
}

/// A hook that never ends. A lease answers such a call with a time-out at its deadline; here the writer gets the
/// same answer at once, with no wait: the limit that the time-out names comes from the deadline that the writer
/// chose, and a test reads that deadline through `Seen`.
pub fn never_ends() -> Script {
    Arc::new(|_, _, _, _| Err(HookError::Timeout))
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
