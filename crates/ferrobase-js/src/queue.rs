//! The queue of the write runtimes (docs/specs/2026-12-06-js-runtime-3-design.md, section 7.5): the slots of the
//! write runtimes, which of them a session holds, and the client sessions that wait for one, in arrival order.
//!
//! A session that waits sleeps on a condition variable with the rest of its wait as the limit: an event with a limit,
//! not a poll. Only the session at the head of the queue takes a free slot, so the grants come in arrival order.
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use ferrobase_data::Busy;

use crate::RuntimeThread;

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
    },
    /// The thread of the slot ended, or its restart failed: the session starts a new thread first.
    Dead {
        /// The index of the slot.
        slot: usize,
    },
}

/// The state of the queue, behind its lock.
struct State {
    /// The thread of each slot; `None` when the slot is dead.
    slots: Vec<Option<Runtime>>,
    /// True for each slot that no session holds.
    free: Vec<bool>,
    /// The tickets of the client sessions that wait, in arrival order.
    waiting: VecDeque<u64>,
    /// The ticket of the next session that waits.
    next_ticket: u64,
    /// True after the drop of the pool: each wait ends with `Busy`.
    closed: bool,
    /// The recreations of the threads that are gone, and the restarts of dead slots.
    retired: u64,
}

impl State {
    /// Takes the free slot with the lowest index that has a thread; else the free dead slot with the lowest index.
    fn grant(&mut self) -> Option<Grant> {
        let live = (0..self.slots.len()).find(|&slot| self.free[slot] && self.slots[slot].is_some());
        let slot = live.or_else(|| (0..self.slots.len()).find(|&slot| self.free[slot]))?;
        self.free[slot] = false;
        Some(match &self.slots[slot] {
            Some(thread) => Grant::Live { slot, thread: Arc::downgrade(thread) },
            None => Grant::Dead { slot },
        })
    }

    fn leave(&mut self, ticket: u64) {
        self.waiting.retain(|waiting| *waiting != ticket);
    }
}

/// What a test or the log reads of the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct QueueCounts {
    /// The slots that no session holds.
    pub(crate) free: usize,
    /// The client sessions that wait.
    pub(crate) waiting: usize,
    /// The recreations of the write runtimes, with the restarts of dead slots.
    pub(crate) recreations: u64,
}

/// The slots of the write runtimes and the sessions that wait for one.
pub(crate) struct Queue {
    state: Mutex<State>,
    changed: Condvar,
    /// The changes of the pool, for `Pool::wait_for_counts`.
    changes: Arc<Changes>,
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
    /// A queue of the threads `threads`, each free.
    pub(crate) fn new(threads: Vec<RuntimeThread>, changes: Arc<Changes>) -> Queue {
        let free = vec![true; threads.len()];
        let slots = threads.into_iter().map(|thread| Some(Arc::new(Mutex::new(thread)))).collect();
        Queue {
            state: Mutex::new(State { slots, free, waiting: VecDeque::new(), next_ticket: 0, closed: false, retired: 0 }),
            changed: Condvar::new(),
            changes,
        }
    }

    /// Wakes the sessions that wait and each wait for the counts.
    fn wake(&self) {
        self.changed.notify_all();
        self.changes.bump();
    }

    /// The slot and the thread of each slot that has one, for the watchdog.
    pub(crate) fn threads(&self) -> Vec<(usize, Runtime)> {
        self.state().slots.iter().enumerate().filter_map(|(slot, thread)| thread.clone().map(|thread| (slot, thread))).collect()
    }

    /// Takes the thread `thread` out of the slot `slot` (the watchdog found it stuck): the slot is dead, and its next
    /// lease starts a new thread. The thread is given back for its drop; `None` when it is not in the slot any more.
    pub(crate) fn take_out(&self, slot: usize, thread: &Runtime) -> Option<Runtime> {
        let mut state = self.state();
        let here = state.slots.get(slot).and_then(Option::as_ref).is_some_and(|current| Arc::ptr_eq(current, thread));
        if !here {
            return None;
        }
        let taken = state.slots.get_mut(slot).and_then(Option::take);
        if let Some(taken) = &taken {
            state.retired += taken.lock().unwrap_or_else(PoisonError::into_inner).recreations();
        }
        self.wake();
        taken
    }

    /// The state. Each change of the state is complete before a panic can come, so a poisoned lock is still whole.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a slot for a client session. A session that finds no free slot, or other sessions before it, waits at most
    /// `wait` (wall time) behind them. `Busy` at once when `limit` sessions wait already, and when the pool is closed;
    /// `Busy` after the wait.
    pub(crate) fn take(&self, limit: usize, wait: Duration) -> Result<Grant, Busy> {
        let mut state = self.state();
        if state.closed {
            return Err(Busy);
        }
        if state.waiting.is_empty()
            && let Some(grant) = state.grant()
        {
            return Ok(grant);
        }
        if state.waiting.len() >= limit {
            return Err(Busy);
        }
        let ticket = state.next_ticket;
        state.next_ticket += 1;
        state.waiting.push_back(ticket);
        self.wake();
        let end = Instant::now().checked_add(wait);
        loop {
            if state.closed {
                state.leave(ticket);
                self.wake();
                return Err(Busy);
            }
            if state.waiting.front() == Some(&ticket)
                && let Some(grant) = state.grant()
            {
                state.waiting.pop_front();
                // The next session of the queue can be at the head now.
                self.wake();
                return Ok(grant);
            }
            state = match end {
                // A wait too long for an `Instant` is a wait with no end.
                None => self.changed.wait(state).unwrap_or_else(PoisonError::into_inner),
                Some(end) => {
                    let rest = end.saturating_duration_since(Instant::now());
                    if rest.is_zero() {
                        state.leave(ticket);
                        self.wake();
                        return Err(Busy);
                    }
                    self.changed.wait_timeout(state, rest).unwrap_or_else(PoisonError::into_inner).0
                }
            };
        }
    }

    /// Frees the slot `slot`. When `gone`, its thread ended: the slot becomes dead, and the thread is given back for its
    /// drop, which the caller makes after the lock.
    pub(crate) fn give_back(&self, slot: usize, gone: bool) -> Option<Runtime> {
        let mut state = self.state();
        let thread = if gone { state.slots.get_mut(slot).and_then(Option::take) } else { None };
        if let Some(thread) = &thread {
            let recreations = thread.lock().unwrap_or_else(PoisonError::into_inner).recreations();
            state.retired += recreations;
        }
        if let Some(free) = state.free.get_mut(slot) {
            *free = true;
        }
        self.wake();
        thread
    }

    /// Puts the new thread `thread` of the dead slot `slot`, which the caller holds, and counts the restart. After the
    /// drop of the pool the thread is given back for its drop.
    pub(crate) fn install(&self, slot: usize, thread: RuntimeThread) -> Result<Weak<Mutex<RuntimeThread>>, RuntimeThread> {
        let mut state = self.state();
        if state.closed {
            return Err(thread);
        }
        let thread = Arc::new(Mutex::new(thread));
        let weak = Arc::downgrade(&thread);
        if let Some(place) = state.slots.get_mut(slot) {
            *place = Some(thread);
        }
        state.retired += 1;
        self.wake();
        Ok(weak)
    }

    /// The thread of the slot `slot`, when it has one.
    #[cfg(feature = "test-support")]
    pub(crate) fn thread(&self, slot: usize) -> Option<Runtime> {
        self.state().slots.get(slot).cloned().flatten()
    }

    /// The counts now. The recreations are read from each thread.
    pub(crate) fn counts(&self) -> QueueCounts {
        QueueCounts::of(&self.state())
    }

    /// Closes the queue: each wait ends with `Busy`, and the threads of the slots are given back for their drop.
    pub(crate) fn close(&self) -> Vec<Runtime> {
        let mut state = self.state();
        state.closed = true;
        let threads = state.slots.iter_mut().filter_map(Option::take).collect();
        self.wake();
        threads
    }
}

impl QueueCounts {
    fn of(state: &State) -> QueueCounts {
        let live: u64 =
            state.slots.iter().flatten().map(|thread| thread.lock().unwrap_or_else(PoisonError::into_inner).recreations()).sum();
        QueueCounts {
            free: state.free.iter().filter(|free| **free).count(),
            waiting: state.waiting.len(),
            recreations: state.retired + live,
        }
    }
}
