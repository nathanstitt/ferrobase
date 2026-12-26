//! The progress handler of the writer's connection: it stops a statement that runs past the end of its time (G93).
//! SQLite has one progress handler for each connection, and the ends nest: a request of a hook runs inside a request
//! of an explicit transaction, and a raw statement runs inside a request. [`Ends`] is the stack of the ends that are
//! active on one connection. Each [`Stop`] of [`Ends::push`] pushes its end and installs the handler of it; its drop
//! takes the end off and installs the handler of the end below it, or no handler. An end that is pushed is never later
//! than the end below it (`Ends::push` takes the earlier of the two), so the handler of the top end is the one that
//! stops first. A connection with no stack (a reader, the data step of a migration) gets its one end from
//! [`Stop::alone`]. The stack of an explicit transaction also has its CPU limit ([`TxCpu`], G112), which each handler
//! of the stack checks beside its end.
use std::{
    cell::{Cell, OnceCell},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use rusqlite::Connection;

use crate::{database::HookTimer, session::Limit};

/// Instructions of SQLite between two calls of the progress handler (the number of the facts of Task 1).
pub(crate) const PROGRESS_STEP: i32 = 1000;

/// The handler reads the CPU clock at its first call and then at each Nth one: the thread CPU clock is a system call,
/// which at each call made a long statement about 4% slower. A statement runs past the CPU limit by N steps at most.
const CPU_READ_EVERY: u32 = 16;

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
    /// Set with `fired` when the CPU limit of the transaction stopped the statement, not the end.
    by_cpu: Arc<AtomicBool>,
    cpu: Option<TxCpu>,
    watched: Arc<[Arc<AtomicBool>]>,
}

/// The CPU limit of an explicit transaction (G112): the CPU time of the writer thread since "begun", which is the time
/// that it serves the transaction (it waits for the requests off the CPU), and the CPU time of the JS turns of the call
/// that holds the transaction. Read it on the writer thread only.
#[derive(Clone)]
pub(crate) struct TxCpu {
    /// The CPU clock of the writer thread at "begun"; `None` when the clock cannot be read.
    writer_from: Option<Duration>,
    begun: Instant,
    /// Nanoseconds; the runtime adds each turn of the holding call (`TxHandle::cpu_meter`).
    js: Arc<AtomicU64>,
    limit: Duration,
}

impl TxCpu {
    /// The limit `limit` of a transaction that begins now, on the writer thread.
    pub(crate) fn start(timer: &dyn HookTimer, limit: Duration, js: Arc<AtomicU64>) -> TxCpu {
        TxCpu { writer_from: timer.thread_cpu(), begun: timer.now(), js, limit }
    }

    /// True when the transaction used its CPU limit. With no CPU clock the wall time since "begun" counts (fail
    /// closed).
    pub(crate) fn over(&self, timer: &dyn HookTimer) -> bool {
        let writer = match (self.writer_from, timer.thread_cpu()) {
            (Some(from), Some(now)) => now.saturating_sub(from),
            _ => timer.now().saturating_duration_since(self.begun),
        };
        writer.saturating_add(Duration::from_nanos(self.js.load(Ordering::SeqCst))) >= self.limit
    }
}

/// The stack of the active ends on the writer's connection, from the outermost. One `Writing` owns one stack (a raw
/// write outside a transaction makes its own), and only the writer thread uses it.
#[derive(Default)]
pub(crate) struct Ends {
    stack: Cell<Vec<End>>,
    /// The CPU limit of the explicit transaction of this stack; empty for each other stack.
    cpu: OnceCell<TxCpu>,
}

impl Ends {
    /// Gives the stack the CPU limit of its explicit transaction, before its first end. A stack gets one limit.
    pub(crate) fn count_cpu(&self, cpu: TxCpu) {
        let _ = self.cpu.set(cpu);
    }

    /// True when the explicit transaction of this stack used its CPU limit.
    pub(crate) fn cpu_over(&self, timer: &dyn HookTimer) -> bool {
        self.cpu.get().is_some_and(|cpu| cpu.over(timer))
    }

    /// Pushes the end `at` (its limit `limit`) on the clock of `timer` and installs its handler on `conn`. The handler
    /// stops each statement that runs at or after the end, until the returned [`Stop`] is dropped. When the end below
    /// is earlier, the stop takes that end and its limit: an inner end never holds the writer past an outer one.
    pub(crate) fn push<'e>(&'e self, conn: &'e Connection, (at, limit): (Instant, Limit), timer: &Arc<dyn HookTimer>) -> Stop<'e> {
        let mut stack = self.stack.take();
        let (at, limit) = match stack.last() {
            Some(below) if below.at < at => (below.at, below.limit.unwrap_or(limit)),
            _ => (at, limit),
        };
        let limit = Some(limit);
        let (fired, by_cpu) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let cpu = self.cpu.get().cloned();
        let end = End { at, limit, timer: timer.clone(), fired: fired.clone(), by_cpu: by_cpu.clone(), cpu, watched: Arc::from([]) };
        install(conn, Some(&end));
        stack.push(end);
        self.stack.set(stack);
        Stop { ends: Some(self), conn, fired, by_cpu, limit }
    }
}

/// An end on the stack of a connection, or the one end of a connection with no stack. Its drop installs the handler of
/// the end below it, or removes the handler.
pub(crate) struct Stop<'e> {
    ends: Option<&'e Ends>,
    conn: &'e Connection,
    fired: Arc<AtomicBool>,
    by_cpu: Arc<AtomicBool>,
    limit: Option<Limit>,
}

impl<'e> Stop<'e> {
    /// The one end of a connection that has no stack of ends: a reader, or the data step of a migration (no request of
    /// server code is active on the writer then). The handler also stops a statement while a flag of `watched` is set;
    /// a stop by a flag does not set [`Stop::fired`], because the owner of the flag reads it. Its drop removes the
    /// handler. The writer's raw statements of server code take the stack (`raw_on_writer` needs `&Ends`).
    pub(crate) fn alone(conn: &'e Connection, at: Instant, timer: &Arc<dyn HookTimer>, watched: Vec<Arc<AtomicBool>>) -> Stop<'e> {
        let (fired, by_cpu) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let end =
            End { at, limit: None, timer: timer.clone(), fired: fired.clone(), by_cpu: by_cpu.clone(), cpu: None, watched: watched.into() };
        install(conn, Some(&end));
        Stop { ends: None, conn, fired, by_cpu, limit: None }
    }

    /// True when the handler of this end stopped a statement at the end.
    pub(crate) fn fired(&self) -> bool {
        self.fired.load(Ordering::SeqCst)
    }

    /// The limit of the end that this stop holds on a stack: the limit of the end below it when that end is earlier.
    /// `db_transaction` when the CPU limit of the transaction stopped a statement. `None` for a stop of [`Stop::alone`].
    pub(crate) fn limit(&self) -> Option<Limit> {
        if self.by_cpu.load(Ordering::SeqCst) { Some(Limit::DbTransaction) } else { self.limit }
    }
}

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        let below = self.ends.and_then(|ends| {
            let mut stack = ends.stack.take();
            // The end of this stop, found by its flag: a drop out of order cannot take another end off.
            stack.retain(|end| !Arc::ptr_eq(&end.fired, &self.fired));
            let top = stack.last().cloned();
            ends.stack.set(stack);
            top
        });
        install(self.conn, below.as_ref());
    }
}

/// Installs the handler of `end` on `conn`, or removes the handler. The handler owns `Arc`s only.
fn install(conn: &Connection, end: Option<&End>) {
    match end {
        Some(end) => {
            let End { at, timer, fired, by_cpu, cpu, watched, .. } = end.clone();
            let mut calls = 0_u32;
            conn.progress_handler(
                PROGRESS_STEP,
                Some(move || {
                    if watched.iter().any(|flag| flag.load(Ordering::SeqCst)) {
                        return true;
                    }
                    let read_cpu = calls.is_multiple_of(CPU_READ_EVERY);
                    calls = calls.wrapping_add(1);
                    let past = timer.now() >= at;
                    // Also read at the end: when both limits are over, the CPU limit names the stop (as `past_end`).
                    if (read_cpu || past) && cpu.as_ref().is_some_and(|cpu| cpu.over(timer.as_ref())) {
                        by_cpu.store(true, Ordering::SeqCst);
                        fired.store(true, Ordering::SeqCst);
                        return true;
                    }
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
