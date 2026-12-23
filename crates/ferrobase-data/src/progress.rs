//! The progress handler of the writer's connection: it stops a statement that runs past the end of its time (G93).
//! SQLite has one progress handler for each connection, and the ends nest: a request of a hook runs inside a request
//! of an explicit transaction, and a raw statement runs inside a request. [`Ends`] is the stack of the ends that are
//! active on one connection. Each [`Stop`] pushes its end and installs the handler of it; its drop takes the end off
//! and installs the handler of the end below it, or no handler. An inner end is never later than the end below it, so
//! the handler of the top end is the one that stops first.
use std::{
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use rusqlite::Connection;

use crate::database::HookTimer;

/// Instructions of SQLite between two calls of the progress handler (the number of the facts of Task 1).
pub(crate) const PROGRESS_STEP: i32 = 1000;

/// One active end: the time on the clock of `timer`, the flag that the handler sets when it stops a statement at that
/// time, and the stop flags (`watched`) that also stop a statement when one is set (a cancel or a stop round of a read).
#[derive(Clone)]
struct End {
    at: Instant,
    timer: Arc<dyn HookTimer>,
    fired: Arc<AtomicBool>,
    watched: Arc<[Arc<AtomicBool>]>,
}

/// The stack of the active ends on the writer's connection, from the outermost. One `Writing` owns one stack, and only
/// the writer thread uses it.
#[derive(Default)]
pub(crate) struct Ends(Cell<Vec<End>>);

impl Ends {
    /// Pushes the end `at` on the clock of `timer` and installs its handler on `conn`. The handler stops each statement
    /// that runs at or after `at`, until the returned [`Stop`] is dropped.
    pub(crate) fn push<'e>(&'e self, conn: &'e Connection, at: Instant, timer: &Arc<dyn HookTimer>) -> Stop<'e> {
        Stop::push(Some(self), conn, at, timer)
    }
}

/// An end on the stack of a connection, or the one end of a connection with no stack (a reader, a migration step, a
/// raw write outside a transaction). Its drop installs the handler of the end below it, or removes the handler.
pub(crate) struct Stop<'e> {
    ends: Option<&'e Ends>,
    conn: &'e Connection,
    fired: Arc<AtomicBool>,
}

impl<'e> Stop<'e> {
    /// Installs the handler of the end `at` on `conn`; with `ends`, the end goes on that stack first.
    pub(crate) fn push(ends: Option<&'e Ends>, conn: &'e Connection, at: Instant, timer: &Arc<dyn HookTimer>) -> Stop<'e> {
        Stop::push_watched(ends, conn, (at, timer), Vec::new())
    }

    /// As [`Stop::push`]; the handler also stops a statement while a flag of `watched` is set. A stop by a flag does
    /// not set [`Stop::fired`]: the owner of the flag reads it.
    pub(crate) fn push_watched(
        ends: Option<&'e Ends>,
        conn: &'e Connection,
        (at, timer): (Instant, &Arc<dyn HookTimer>),
        watched: Vec<Arc<AtomicBool>>,
    ) -> Stop<'e> {
        let end = End { at, timer: timer.clone(), fired: Arc::new(AtomicBool::new(false)), watched: watched.into() };
        install(conn, Some(&end));
        let fired = end.fired.clone();
        if let Some(ends) = ends {
            let mut stack = ends.0.take();
            stack.push(end);
            ends.0.set(stack);
        }
        Stop { ends, conn, fired }
    }

    /// True when the handler of this end stopped a statement.
    pub(crate) fn fired(&self) -> bool {
        self.fired.load(Ordering::SeqCst)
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
            let End { at, timer, fired, watched } = end.clone();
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
