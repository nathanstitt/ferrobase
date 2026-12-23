//! The progress handler of the writer's connection: it stops a statement that runs past the end of its time (G93).
//! SQLite has one progress handler for each connection, and the ends nest: a request of a hook runs inside a request
//! of an explicit transaction, and a raw statement runs inside a request. [`Ends`] is the stack of the ends that are
//! active on one connection. Each [`Stop`] of [`Ends::push`] pushes its end and installs the handler of it; its drop
//! takes the end off and installs the handler of the end below it, or no handler. An end that is pushed is never later
//! than the end below it (`Ends::push` takes the earlier of the two), so the handler of the top end is the one that
//! stops first. A connection with no stack (a reader, the data step of a migration) gets its one end from
//! [`Stop::alone`].
use std::{
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use rusqlite::Connection;

use crate::{database::HookTimer, session::Limit};

/// Instructions of SQLite between two calls of the progress handler (the number of the facts of Task 1).
pub(crate) const PROGRESS_STEP: i32 = 1000;

/// One active end: the time on the clock of `timer` and its limit, the flag that the handler sets when it stops a
/// statement at that time, and the stop flags (`watched`) that also stop a statement when one is set (a cancel or a
/// stop round of a read).
#[derive(Clone)]
struct End {
    at: Instant,
    /// `None` for the end of [`Stop::alone`], which is on no stack.
    limit: Option<Limit>,
    timer: Arc<dyn HookTimer>,
    fired: Arc<AtomicBool>,
    watched: Arc<[Arc<AtomicBool>]>,
}

/// The stack of the active ends on the writer's connection, from the outermost. One `Writing` owns one stack (a raw
/// write outside a transaction makes its own), and only the writer thread uses it.
#[derive(Default)]
pub(crate) struct Ends(Cell<Vec<End>>);

impl Ends {
    /// Pushes the end `at` (its limit `limit`) on the clock of `timer` and installs its handler on `conn`. The handler
    /// stops each statement that runs at or after the end, until the returned [`Stop`] is dropped. When the end below
    /// is earlier, the stop takes that end and its limit: an inner end never holds the writer past an outer one.
    pub(crate) fn push<'e>(&'e self, conn: &'e Connection, (at, limit): (Instant, Limit), timer: &Arc<dyn HookTimer>) -> Stop<'e> {
        let mut stack = self.0.take();
        let (at, limit) = match stack.last() {
            Some(below) if below.at < at => (below.at, below.limit.unwrap_or(limit)),
            _ => (at, limit),
        };
        let limit = Some(limit);
        let end = End { at, limit, timer: timer.clone(), fired: Arc::new(AtomicBool::new(false)), watched: Arc::from([]) };
        install(conn, Some(&end));
        let fired = end.fired.clone();
        stack.push(end);
        self.0.set(stack);
        Stop { ends: Some(self), conn, fired, limit }
    }
}

/// An end on the stack of a connection, or the one end of a connection with no stack. Its drop installs the handler of
/// the end below it, or removes the handler.
pub(crate) struct Stop<'e> {
    ends: Option<&'e Ends>,
    conn: &'e Connection,
    fired: Arc<AtomicBool>,
    limit: Option<Limit>,
}

impl<'e> Stop<'e> {
    /// The one end of a connection that has no stack of ends: a reader, or the data step of a migration (no request of
    /// server code is active on the writer then). The handler also stops a statement while a flag of `watched` is set;
    /// a stop by a flag does not set [`Stop::fired`], because the owner of the flag reads it. Its drop removes the
    /// handler. The writer's raw statements of server code take the stack (`raw_on_writer` needs `&Ends`).
    pub(crate) fn alone(conn: &'e Connection, at: Instant, timer: &Arc<dyn HookTimer>, watched: Vec<Arc<AtomicBool>>) -> Stop<'e> {
        let end = End { at, limit: None, timer: timer.clone(), fired: Arc::new(AtomicBool::new(false)), watched: watched.into() };
        install(conn, Some(&end));
        Stop { ends: None, conn, fired: end.fired, limit: None }
    }

    /// True when the handler of this end stopped a statement at the end.
    pub(crate) fn fired(&self) -> bool {
        self.fired.load(Ordering::SeqCst)
    }

    /// The limit of the end that this stop holds on a stack: the limit of the end below it when that end is earlier.
    /// `None` for a stop of [`Stop::alone`].
    pub(crate) fn limit(&self) -> Option<Limit> {
        self.limit
    }
}

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        let below = self.ends.and_then(|ends| {
            let mut stack = ends.0.take();
            // The end of this stop, found by its flag: a drop out of order cannot take another end off.
            stack.retain(|end| !Arc::ptr_eq(&end.fired, &self.fired));
            let top = stack.last().cloned();
            ends.0.set(stack);
            top
        });
        install(self.conn, below.as_ref());
    }
}

/// Installs the handler of `end` on `conn`, or removes the handler. The handler owns `Arc`s only.
fn install(conn: &Connection, end: Option<&End>) {
    match end {
        Some(end) => {
            let End { at, timer, fired, watched, .. } = end.clone();
            conn.progress_handler(
                PROGRESS_STEP,
                Some(move || {
                    if watched.iter().any(|flag| flag.load(Ordering::SeqCst)) {
                        return true;
                    }
                    let past = timer.now() >= at;
                    if past {
                        fired.store(true, Ordering::SeqCst);
                    }
                    past
                }),
            );
        }
        None => conn.progress_handler(PROGRESS_STEP, None::<fn() -> bool>),
    }
}
