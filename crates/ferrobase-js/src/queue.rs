//! The queue of the write runtimes (docs/specs/2026-12-06-js-runtime-3-design.md, section 7.5): the slots of the
//! write runtimes, which of them a session holds, and the sessions that wait for one, in arrival order.
//!
//! A session that waits sleeps on an event with the rest of its wait as the limit, not a poll: a client session (whose
//! batch holds a blocking thread already) on a condition variable, a server session on a `Notify` in a future that
//! holds no thread (spec 7.5). Only the session at the head of the line takes a free slot, so the grants come in
//! arrival order.
//!
//! A free slot takes a new session only when its thread is settled (`Settle`, spec 7.4 and 7.5): no call runs on it,
//! and its runtime is loaded. A runtime that is made again after a call loads before its slot takes the next session,
//! so that load is a wait in the line, before the writer and outside each hook limit. The engine thread changes the
//! state, and its wake takes the lock of the queue first. A slot whose new load failed is the last choice: the take
//! loads it again before it gives the lease.
//!
//! Client sessions and server sessions wait in one line. At most `server_cap` server sessions are in the line or hold
//! a slot at one time; a server session beyond the cap waits outside the line, with no position in the arrival order,
//! and it goes to the end of the line when a server session of the line or of a slot ends. Only client sessions count
//! in the queue limit.
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use ferrobase_data::{Busy, HookTimer};

use crate::RuntimeThread;
use crate::pool::Generation;
use crate::runtime::{Settle, SettleWake};

/// The period of the event `runtime_queue_full`, on the pool's timer: a full queue logs at most one event in it, with
/// the count of the writes that it refused since the event before (review 4 of 3a, item 5).
pub const QUEUE_FULL_LOG_PERIOD: Duration = Duration::from_secs(10);

/// The runtime thread of a slot. The queue holds the one strong reference: a lease holds a weak one, so that the drop
/// of the pool ends the thread also while a lease lives.
pub(crate) type Runtime = Arc<Mutex<RuntimeThread>>;

/// A slot that a session took.
pub(crate) enum Grant {
    /// The slot has a thread.
    Live {
        /// The index of the slot.
        slot: usize,
        /// The thread of the slot.
        thread: Weak<Mutex<RuntimeThread>>,
        /// The generation of the slot.
        generation: Arc<Generation>,
        /// True when the last load of the runtime failed (`Settle::LoadFailed`): the session loads it again first,
        /// before it has its lease.
        prepare: bool,
    },
    /// The thread of the slot ended, or its restart failed: the session starts a new thread of the generation first.
    Dead {
        /// The index of the slot.
        slot: usize,
        /// The generation of the slot.
        generation: Arc<Generation>,
    },
}

/// The kind of a session of the write runtimes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The session of a client batch.
    Client,
    /// A server session: the write or the transaction of a call on a shared thread.
    Server,
}

/// A session in the line.
#[derive(Debug, Clone, Copy)]
struct Ticket {
    id: u64,
    kind: Kind,
}

/// One slot of a write runtime.
struct Slot {
    /// The thread; `None` when the slot is dead.
    thread: Option<Runtime>,
    /// True when no session holds the slot. An old slot is never free: it takes no new session.
    free: bool,
    /// The generation of the slot.
    generation: Arc<Generation>,
    /// True for a slot of an old generation: its thread ends when its lease ends, and it is never started again. An old
    /// slot leaves the map when its thread is gone (review 7 of 3a, item 1).
    old: bool,
}

impl Slot {
    /// A free slot `slot` of `generation` with the thread `thread`, whose settle wakes `queue`.
    fn new(thread: RuntimeThread, generation: &Arc<Generation>, queue: &Weak<Queue>, slot: usize) -> Slot {
        thread.on_settle(settle_wake(queue, slot));
        Slot { thread: Some(Arc::new(Mutex::new(thread))), free: true, generation: generation.clone(), old: false }
    }

    /// The `Settle` state of the thread of the slot; `None` for a dead slot. The lock order is the queue, then the
    /// thread.
    fn settled(&self) -> Option<Settle> {
        self.thread.as_ref().and_then(|thread| thread.lock().unwrap_or_else(PoisonError::into_inner).settled())
    }

    /// True when no session holds the slot and its thread is not settled: a call still runs on it (a lease that ended at
    /// its wall end), or its runtime loads again. Such a slot takes no new session. A state that is not known counts as
    /// not settled (fail closed).
    fn settling(&self) -> bool {
        self.free && !self.old && self.thread.is_some() && !matches!(self.settled(), Some(Settle::Ready | Settle::LoadFailed))
    }
}

/// The wake of the thread of the slot `slot` of `queue` when it settles: it takes the lock of the queue before it wakes
/// the sessions that wait, so a session that reads the state under the lock and then sleeps cannot miss the wake. The
/// weak reference keeps no pool alive. The pool closes the queue (its threads leave it) before the queue drops, so the
/// drop of a last reference on the engine thread drops no thread.
fn settle_wake(queue: &Weak<Queue>, slot: usize) -> SettleWake {
    let queue = queue.clone();
    Box::new(move || {
        if let Some(queue) = queue.upgrade() {
            queue.settled(slot);
        }
    })
}

/// The state of the queue, behind its lock.
struct State {
    /// The slots by their number. A swap adds the slots of the new generation with new numbers; a number is never
    /// used again, so a lease of a slot that left the map names no other slot.
    slots: BTreeMap<usize, Slot>,
    /// The number of the next slot.
    next_slot: usize,
    /// The sessions that wait in the line, in arrival order.
    waiting: VecDeque<Ticket>,
    /// The server sessions that wait for the cap, outside the line, in arrival order.
    capped: VecDeque<u64>,
    /// The server sessions that can be in the line or hold a slot at one time.
    server_cap: usize,
    /// The server sessions in the line or in a slot.
    server_admitted: usize,
    /// The server sessions that hold a slot.
    server_held: usize,
    /// The ticket of the next session that waits.
    next_ticket: u64,
    /// True after the drop of the pool: each wait ends with `Busy`.
    closed: bool,
    /// The recreations of the threads that are gone, and the restarts of dead slots.
    retired: u64,
    /// The log of a full queue.
    full: FullLog,
}

/// The rate of the event `runtime_queue_full`.
#[derive(Default)]
struct FullLog {
    /// The time of the last event, on the pool's timer.
    logged: Option<Instant>,
    /// The refusals since the last event.
    refused: u64,
    /// The events that were logged, for a test.
    events: u64,
}

impl FullLog {
    /// The refusals to log now, at `now`: all of them when the period since the last event ended, or when `stop`;
    /// then the event counts as logged at `now`. `None` when there is nothing to log.
    fn take_due(&mut self, now: Instant, stop: bool) -> Option<u64> {
        let due = self.logged.is_none_or(|logged| now.saturating_duration_since(logged) >= QUEUE_FULL_LOG_PERIOD);
        if self.refused == 0 || !(due || stop) {
            return None;
        }
        self.logged = Some(now);
        Some(std::mem::take(&mut self.refused))
    }
}

/// The `warn` event `runtime_queue_full` with the count of the writes that a full queue refused (spec 12.2, item 5).
fn log_full(limit: usize, refused: u64) {
    tracing::warn!(limit, refused, "runtime_queue_full: the queue of client sessions for a write runtime is full; the writes are refused");
}

impl State {
    /// Takes the free slot with the lowest number whose runtime is ready (`Settle::Ready`); else the free dead slot with
    /// the lowest number; else the free slot with the lowest number whose last load failed (`Settle::LoadFailed`). A
    /// slot that settles is never taken (spec 7.5).
    fn grant(&mut self) -> Option<Grant> {
        // The settle state of each slot is read one time only: each read locks the thread of the slot, and the grant
        // must use the same state that it chose by.
        let (mut ready, mut dead, mut failed) = (None, None, None);
        for (slot, entry) in &self.slots {
            if !entry.free || entry.old {
                continue;
            }
            if entry.thread.is_none() {
                dead.get_or_insert(*slot);
                continue;
            }
            match entry.settled() {
                Some(Settle::Ready) => {
                    ready = Some(*slot);
                    break;
                }
                Some(Settle::LoadFailed) => {
                    failed.get_or_insert(*slot);
                }
                _ => {}
            }
        }
        let (slot, prepare) = ready.or(dead).map(|slot| (slot, false)).or(failed.map(|slot| (slot, true)))?;
        let entry = self.slots.get_mut(&slot)?;
        entry.free = false;
        let generation = entry.generation.clone();
        // The grant holds its generation, under the lock of the queue: a swap that comes after it sees the hold. The
        // lease (or the caller of a failed restart) ends it with `Shared::release`.
        crate::pool::Shared::hold(&generation);
        Some(match &entry.thread {
            Some(thread) => Grant::Live { slot, thread: Arc::downgrade(thread), generation, prepare },
            None => Grant::Dead { slot, generation },
        })
    }

    /// Takes the old slot `slot` out of the map when its thread is gone: nothing names it again.
    fn forget_if_done(&mut self, slot: usize) {
        if self.slots.get(&slot).is_some_and(|entry| entry.old && entry.thread.is_none()) {
            self.slots.remove(&slot);
        }
    }

    /// Moves the server sessions that wait for the cap to the end of the line while the cap has room.
    fn admit(&mut self) {
        while self.server_admitted < self.server_cap
            && let Some(id) = self.capped.pop_front()
        {
            self.waiting.push_back(Ticket { id, kind: Kind::Server });
            self.server_admitted += 1;
        }
    }

    /// Takes the session `ticket` out of the line or out of the wait for the cap. A server session that leaves the line
    /// gives its room in the cap to the next one.
    fn leave(&mut self, ticket: u64) {
        let in_line = self.waiting.iter().find(|waiting| waiting.id == ticket).map(|waiting| waiting.kind);
        self.waiting.retain(|waiting| waiting.id != ticket);
        self.capped.retain(|capped| *capped != ticket);
        if in_line == Some(Kind::Server) {
            self.server_admitted = self.server_admitted.saturating_sub(1);
            self.admit();
        }
    }

    /// The client sessions in the line.
    fn clients_waiting(&self) -> usize {
        self.waiting.iter().filter(|waiting| waiting.kind == Kind::Client).count()
    }

    /// The free slots that settle (`Slot::settling`): each one takes a session when it settles.
    fn settling(&self) -> usize {
        self.slots.values().filter(|entry| entry.settling()).count()
    }
}

/// What a test or the log reads of the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct QueueCounts {
    /// The slots that no session holds.
    pub(crate) free: usize,
    /// The client sessions that wait.
    pub(crate) waiting: usize,
    /// The slots that server sessions hold.
    pub(crate) server_held: usize,
    /// The server sessions that wait: in the line, or for the cap.
    pub(crate) server_waiting: usize,
    /// The recreations of the write runtimes, with the restarts of dead slots.
    pub(crate) recreations: u64,
    /// The slots of old generations that still have a thread.
    pub(crate) old: usize,
}

/// What the first step of a take gave.
enum Entered<'q> {
    /// A slot at once.
    Granted(Grant),
    /// A ticket in the line or in the wait for the cap, with the lock and the end of the wait (`None`: no end).
    Waiting { state: MutexGuard<'q, State>, ticket: u64, end: Option<Instant> },
}

/// A ticket of `Queue::take_async` in the line: a drop of the future while it waits takes the ticket out of the line
/// (and gives a server session's room in the cap to the next one).
struct InLine<'q> {
    queue: &'q Queue,
    ticket: u64,
    /// True when `poll` answered: the ticket already left the line.
    left: bool,
}

impl Drop for InLine<'_> {
    fn drop(&mut self) {
        if !self.left {
            self.queue.state().leave(self.ticket);
            self.queue.wake();
        }
    }
}

/// The slots of the write runtimes and the sessions that wait for one.
pub(crate) struct Queue {
    /// This queue, for the settle wake of each thread that goes into a slot.
    me: Weak<Queue>,
    state: Mutex<State>,
    /// Wakes the sessions of `take`, which block.
    changed: Condvar,
    /// Wakes the sessions of `take_async`, which hold no thread.
    notify: tokio::sync::Notify,
    /// The changes of the pool, for `Pool::wait_for_counts`.
    changes: Arc<Changes>,
    /// Wakes the watchdog of the pool: it logs a count of refusals at the end of its period.
    watch: Arc<tokio::sync::Notify>,
}

/// A count of the changes of the state of the pool, with a condition variable: `Pool::wait_for_counts` reads the
/// count, reads the counts of the pool, and waits only while the count did not move, so no change is lost.
#[derive(Default)]
pub(crate) struct Changes {
    generation: Mutex<u64>,
    changed: Condvar,
}

impl Changes {
    /// Counts one change and wakes each wait.
    pub(crate) fn bump(&self) {
        *self.generation.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.changed.notify_all();
    }

    /// The count of the changes.
    #[cfg(feature = "test-support")]
    pub(crate) fn count(&self) -> u64 {
        *self.generation.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Blocks until `done` gives true, at most `guard`: false when the guard ended the wait. `done` reads the state of
    /// the pool; it runs with no lock of this value.
    pub(crate) fn wait_until(&self, done: impl Fn() -> bool, guard: Duration) -> bool {
        let end = Instant::now().checked_add(guard);
        loop {
            let seen = *self.generation.lock().unwrap_or_else(PoisonError::into_inner);
            if done() {
                return true;
            }
            let mut generation = self.generation.lock().unwrap_or_else(PoisonError::into_inner);
            while *generation == seen {
                let rest = end.map_or(guard, |end| end.saturating_duration_since(Instant::now()));
                if rest.is_zero() {
                    return false;
                }
                generation = self.changed.wait_timeout(generation, rest).unwrap_or_else(PoisonError::into_inner).0;
            }
        }
    }
}

impl Queue {
    /// A queue of the threads `threads`, each free, with at most `server_cap` server sessions in the line or in a slot.
    pub(crate) fn new(
        threads: Vec<RuntimeThread>,
        generation: &Arc<Generation>,
        server_cap: usize,
        changes: Arc<Changes>,
        watch: Arc<tokio::sync::Notify>,
    ) -> Arc<Queue> {
        Arc::new_cyclic(|me| Queue::of(me, threads, generation, server_cap, changes, watch))
    }

    fn of(
        me: &Weak<Queue>,
        threads: Vec<RuntimeThread>,
        generation: &Arc<Generation>,
        server_cap: usize,
        changes: Arc<Changes>,
        watch: Arc<tokio::sync::Notify>,
    ) -> Queue {
        let next_slot = threads.len();
        let slots = threads.into_iter().enumerate().map(|(slot, thread)| (slot, Slot::new(thread, generation, me, slot))).collect();
        Queue {
            me: me.clone(),
            state: Mutex::new(State {
                slots,
                next_slot,
                waiting: VecDeque::new(),
                capped: VecDeque::new(),
                server_cap,
                server_admitted: 0,
                server_held: 0,
                next_ticket: 0,
                closed: false,
                retired: 0,
                full: FullLog::default(),
            }),
            changed: Condvar::new(),
            notify: tokio::sync::Notify::new(),
            changes,
            watch,
        }
    }

    /// Logs the count of refusals that waits when its period ended at `now`, or at once with `stop` (the stop of the
    /// pool). The time at which the count that waits is due, for the next wake of the watchdog; `None` when no count
    /// waits.
    pub(crate) fn log_full_when_due(&self, limit: usize, now: Instant, stop: bool) -> Option<Instant> {
        let mut state = self.state();
        let logged = state.full.take_due(now, stop);
        let next = (state.full.refused > 0).then(|| state.full.logged.and_then(|at| at.checked_add(QUEUE_FULL_LOG_PERIOD))).flatten();
        drop(state);
        if let Some(refused) = logged {
            self.log_full(limit, refused);
        }
        next
    }

    /// Writes the event `runtime_queue_full`, then counts it: a test that waits for the count
    /// (`wait_for_queue_full_logs_for_tests`) then reads the event too. A count taken with the refusals, before the
    /// event is written, let the wait end before the event was there.
    fn log_full(&self, limit: usize, refused: u64) {
        log_full(limit, refused);
        self.state().full.events += 1;
        self.changes.bump();
    }

    /// The `runtime_queue_full` events that were logged.
    #[cfg(feature = "test-support")]
    pub(crate) fn full_events(&self) -> u64 {
        self.state().full.events
    }

    /// Wakes the sessions that wait and each wait for the counts.
    fn wake(&self) {
        self.changed.notify_all();
        self.notify.notify_waiters();
        self.changes.bump();
    }

    /// The thread of the slot `slot` settled (`Control::settle`, on the engine thread): when no session holds the slot
    /// (a lease that ended at its wall end, or the new load after a call), the sessions that wait read the slots again.
    /// The lock comes before the wake, so no wake is lost. A slot that a session holds needs no wake: its give back
    /// wakes, and the state is stored before that. The engine thread holds no other lock here.
    fn settled(&self, slot: usize) {
        let state = self.state();
        if state.slots.get(&slot).is_some_and(|entry| entry.free) {
            self.wake();
        }
    }

    /// Wakes the sessions that wait, so that each reads the held timer again (`HookTimer::held`).
    #[cfg(feature = "test-support")]
    pub(crate) fn wake_for_tests(&self) {
        let _state = self.state();
        self.wake();
    }

    /// The slot and the thread of each slot that has one, for the watchdog.
    pub(crate) fn threads(&self) -> Vec<(usize, Runtime)> {
        self.state().slots.iter().filter_map(|(slot, entry)| entry.thread.clone().map(|thread| (*slot, thread))).collect()
    }

    /// Takes the thread `thread` out of the slot `slot` (the watchdog found it stuck): the slot is dead, and its next
    /// lease starts a new thread. The thread is given back for its drop; `None` when it is not in the slot any more.
    pub(crate) fn take_out(&self, slot: usize, thread: &Runtime) -> Option<Runtime> {
        let mut state = self.state();
        let here = state.slots.get(&slot).and_then(|entry| entry.thread.as_ref()).is_some_and(|current| Arc::ptr_eq(current, thread));
        if !here {
            return None;
        }
        let taken = state.slots.get_mut(&slot).and_then(|entry| entry.thread.take());
        if let Some(taken) = &taken {
            state.retired += taken.lock().unwrap_or_else(PoisonError::into_inner).recreations();
        }
        // An old slot is always held by a lease: it leaves the map at the end of that lease (`give_back`).
        self.wake();
        taken
    }

    /// The state. Each change of the state is complete before a panic can come, so a poisoned lock is still whole.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a slot for a session of `kind`. A session that finds no free slot, or other sessions before it in the
    /// line, waits at most `wait` (wall time) behind them; a server session beyond the cap waits for the cap first,
    /// within the same `wait`. `Busy` at once when the pool is closed, and for a client session when `limit` client
    /// sessions wait already; `Busy` after the wait. With a held timer (`HookTimer::held`) the wait is on the clock of
    /// `timer`, and no wait ends by real time: a waiting session reads the timer at each wake (`wake_for_tests`).
    ///
    /// The caller blocks on a condition variable while it waits: for a client batch, whose sync task holds a blocking
    /// thread for its whole batch. A server session waits with [`Queue::take_async`], which holds no thread.
    pub(crate) fn take(&self, kind: Kind, limit: usize, wait: Duration, timer: &dyn HookTimer) -> Result<Grant, Busy> {
        let (mut state, ticket, end) = match self.enter(self.state(), kind, limit, wait, timer)? {
            Entered::Granted(grant) => return Ok(grant),
            Entered::Waiting { state, ticket, end } => (state, ticket, end),
        };
        let held = ferrobase_data::timer_is_held(timer);
        loop {
            if let Some(answer) = self.poll(&mut state, ticket, kind, end, timer) {
                return answer;
            }
            state = match end {
                // A wait too long for an `Instant` is a wait with no end; a wait on the held timer ends at a wake.
                None => self.changed.wait(state).unwrap_or_else(PoisonError::into_inner),
                Some(_) if held => self.changed.wait(state).unwrap_or_else(PoisonError::into_inner),
                Some(end) => {
                    let rest = end.saturating_duration_since(Instant::now());
                    self.changed.wait_timeout(state, rest).unwrap_or_else(PoisonError::into_inner).0
                }
            };
        }
    }

    /// [`Queue::take`] for a server session, as a future: a session that waits holds no thread (spec 7.5). It waits on
    /// a `Notify` that each change of the queue wakes, and on the clock of tokio for the end of `wait`. A drop of the
    /// future while it waits takes its session out of the line.
    pub(crate) async fn take_async(&self, kind: Kind, limit: usize, wait: Duration, timer: &dyn HookTimer) -> Result<Grant, Busy> {
        let (ticket, end) = match self.enter(self.state(), kind, limit, wait, timer)? {
            Entered::Granted(grant) => return Ok(grant),
            Entered::Waiting { ticket, end, .. } => (ticket, end),
        };
        let mut line = InLine { queue: self, ticket, left: false };
        let held = ferrobase_data::timer_is_held(timer);
        loop {
            let notified = self.notify.notified();
            let mut notified = std::pin::pin!(notified);
            // Enabled before the state is read: a wake between the read and the await is not lost.
            notified.as_mut().enable();
            let answer = self.poll(&mut self.state(), ticket, kind, end, timer);
            if let Some(answer) = answer {
                line.left = true;
                return answer;
            }
            match end {
                Some(end) if !held => {
                    let at = tokio::time::Instant::from_std(end);
                    tokio::select! {
                        () = notified => {}
                        () = tokio::time::sleep_until(at) => {}
                    }
                }
                _ => notified.await,
            }
        }
    }

    /// The first step of a take, under the lock: a grant at once, a refusal, or a ticket in the line (or in the wait for
    /// the cap) with the end of its wait.
    fn enter<'q>(
        &'q self,
        mut state: MutexGuard<'q, State>,
        kind: Kind,
        limit: usize,
        wait: Duration,
        timer: &dyn HookTimer,
    ) -> Result<Entered<'q>, Busy> {
        // A pool with no server session (one write runtime; review 7 of 3a, item 6) has none to wait for.
        if state.closed || (kind == Kind::Server && state.server_cap == 0) {
            return Err(Busy);
        }
        let admitted = match kind {
            Kind::Client => true,
            Kind::Server => state.capped.is_empty() && state.server_admitted < state.server_cap,
        };
        if admitted
            && state.waiting.is_empty()
            && let Some(grant) = state.grant()
        {
            if kind == Kind::Server {
                state.server_admitted += 1;
                state.server_held += 1;
            }
            self.wake();
            return Ok(Entered::Granted(grant));
        }
        // A free slot that settles is room that comes soon, not a full queue: a client may wait for it beyond the
        // limit, which counts the clients that wait for slots that sessions hold.
        if kind == Kind::Client && state.clients_waiting() >= limit.saturating_add(state.settling()) {
            // A full queue is a `warn` event (spec 12.2, item 5), at most one in each `QUEUE_FULL_LOG_PERIOD` with the
            // count of the refusals since the event before; the client gets `server_busy`. A count that waits is logged
            // by the watchdog at the end of its period (`log_full_when_due`), or at the stop of the pool (review 5 of
            // 3a, item 7).
            state.full.refused += 1;
            let logged = state.full.take_due(timer.now(), false);
            let first_pending = logged.is_none() && state.full.refused == 1;
            drop(state);
            if let Some(refused) = logged {
                self.log_full(limit, refused);
            } else if first_pending {
                // The watchdog learns the end of the period of this count.
                self.watch.notify_one();
            }
            return Err(Busy);
        }
        let ticket = state.next_ticket;
        state.next_ticket += 1;
        if admitted {
            state.waiting.push_back(Ticket { id: ticket, kind });
            if kind == Kind::Server {
                state.server_admitted += 1;
            }
        } else {
            state.capped.push_back(ticket);
        }
        self.wake();
        let held = ferrobase_data::timer_is_held(timer);
        let end = if held { timer.now() } else { Instant::now() }.checked_add(wait);
        Ok(Entered::Waiting { state, ticket, end })
    }

    /// One look of the session `ticket` at the queue, under the lock: its grant when it is at the head and a slot is
    /// free; `Busy` when the pool closed or its wait `end` passed (it leaves the line); `None` while it waits. With a
    /// held timer the end is on the clock of `timer`.
    fn poll(&self, state: &mut State, ticket: u64, kind: Kind, end: Option<Instant>, timer: &dyn HookTimer) -> Option<Result<Grant, Busy>> {
        if state.closed {
            state.leave(ticket);
            self.wake();
            return Some(Err(Busy));
        }
        if state.waiting.front().is_some_and(|front| front.id == ticket)
            && let Some(grant) = state.grant()
        {
            state.waiting.pop_front();
            if kind == Kind::Server {
                state.server_held += 1;
            }
            // The next session of the queue can be at the head now.
            self.wake();
            return Some(Ok(grant));
        }
        // A wait too long for an `Instant` is a wait with no end.
        let now = if ferrobase_data::timer_is_held(timer) { timer.now() } else { Instant::now() };
        if end.is_some_and(|end| now >= end) {
            state.leave(ticket);
            self.wake();
            return Some(Err(Busy));
        }
        None
    }

    /// Frees the slot `slot`, which a session of `kind` held; a server session gives its room in the cap to the next
    /// one. When `gone`, its thread ended: the slot becomes dead, and the thread is given back for its drop, which the
    /// caller makes after the lock.
    pub(crate) fn give_back(&self, slot: usize, kind: Kind, gone: bool) -> Option<Runtime> {
        let mut state = self.state();
        if kind == Kind::Server {
            state.server_held = state.server_held.saturating_sub(1);
            state.server_admitted = state.server_admitted.saturating_sub(1);
            state.admit();
        }
        // The thread of an old slot ends with its lease (spec 7.6): it is never given to a session again.
        let old = state.slots.get(&slot).is_some_and(|entry| entry.old);
        let thread = if gone || old { state.slots.get_mut(&slot).and_then(|entry| entry.thread.take()) } else { None };
        if let Some(thread) = &thread {
            let recreations = thread.lock().unwrap_or_else(PoisonError::into_inner).recreations();
            state.retired += recreations;
        }
        if let Some(entry) = state.slots.get_mut(&slot) {
            entry.free = !old;
        }
        state.forget_if_done(slot);
        self.wake();
        thread
    }

    /// The swap of a generation (spec 7.6): each slot of now is old, and the threads `threads` of `generation` are new
    /// free slots after them. The thread of an old slot that no session holds is given back for its drop, which the
    /// caller makes after the lock; a held one ends with its lease. The sessions that wait take the new slots.
    pub(crate) fn retire_and_add(&self, threads: Vec<RuntimeThread>, generation: &Arc<Generation>) -> Vec<Runtime> {
        let mut state = self.state();
        let mut ended = Vec::new();
        let mut retired = 0;
        let mut done = Vec::new();
        for (slot, entry) in &mut state.slots {
            if entry.old {
                continue;
            }
            entry.old = true;
            if entry.free {
                entry.free = false;
                if let Some(thread) = entry.thread.take() {
                    retired += thread.lock().unwrap_or_else(PoisonError::into_inner).recreations();
                    ended.push(thread);
                }
                done.push(*slot);
            }
        }
        state.retired += retired;
        // The old slots that no lease holds have no thread now: nothing names them again (review 7 of 3a, item 1). A
        // held one leaves at the end of its lease (`give_back`).
        for slot in done {
            state.slots.remove(&slot);
        }
        for thread in threads {
            let slot = state.next_slot;
            state.next_slot += 1;
            state.slots.insert(slot, Slot::new(thread, generation, &self.me, slot));
        }
        self.wake();
        ended
    }

    /// Puts the new thread `thread` of the dead slot `slot`, which the caller holds, and counts the restart. After the
    /// drop of the pool the thread is given back for its drop.
    pub(crate) fn install(&self, slot: usize, thread: RuntimeThread) -> Result<Weak<Mutex<RuntimeThread>>, RuntimeThread> {
        let mut state = self.state();
        if state.closed {
            return Err(thread);
        }
        thread.on_settle(settle_wake(&self.me, slot));
        let thread = Arc::new(Mutex::new(thread));
        let weak = Arc::downgrade(&thread);
        if let Some(entry) = state.slots.get_mut(&slot) {
            entry.thread = Some(thread);
        }
        state.retired += 1;
        self.wake();
        Ok(weak)
    }

    /// The slots that the queue keeps.
    #[cfg(feature = "test-support")]
    pub(crate) fn slots_for_tests(&self) -> usize {
        self.state().slots.len()
    }

    /// The slots that have a thread now.
    #[cfg(feature = "test-support")]
    pub(crate) fn threads_for_tests(&self) -> usize {
        self.state().slots.values().filter(|entry| entry.thread.is_some()).count()
    }

    /// The thread of the slot `slot`, when it has one.
    #[cfg(feature = "test-support")]
    pub(crate) fn thread(&self, slot: usize) -> Option<Runtime> {
        self.state().slots.get(&slot).and_then(|entry| entry.thread.clone())
    }

    /// The slots that no session holds and whose runtime is not settled.
    #[cfg(feature = "test-support")]
    pub(crate) fn settling_for_tests(&self) -> usize {
        self.state().settling()
    }

    /// True when no session holds a slot, no slot settles (a new load runs) and no old slot is left: no write of the
    /// pool runs.
    pub(crate) fn all_free(&self) -> bool {
        let state = self.state();
        state.clients_waiting() == 0 && state.slots.values().all(|entry| entry.free && !entry.old && !entry.settling())
    }

    /// The counts now. The recreations are read from each thread.
    pub(crate) fn counts(&self) -> QueueCounts {
        QueueCounts::of(&self.state())
    }

    /// Closes the queue: each wait ends with `Busy`, and the threads of the slots are given back for their drop.
    pub(crate) fn close(&self) -> Vec<Runtime> {
        let mut state = self.state();
        state.closed = true;
        let threads = state.slots.values_mut().filter_map(|entry| entry.thread.take()).collect();
        self.wake();
        threads
    }
}

impl QueueCounts {
    fn of(state: &State) -> QueueCounts {
        let live: u64 = state
            .slots
            .values()
            .filter_map(|entry| entry.thread.as_ref())
            .map(|thread| thread.lock().unwrap_or_else(PoisonError::into_inner).recreations())
            .sum();
        QueueCounts {
            free: state.slots.values().filter(|entry| entry.free).count(),
            waiting: state.clients_waiting(),
            server_held: state.server_held,
            server_waiting: state.waiting.len() - state.clients_waiting() + state.capped.len(),
            recreations: state.retired + live,
            old: state.slots.values().filter(|entry| entry.old && entry.thread.is_some()).count(),
        }
    }
}
