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
}

impl Queue {
    /// A queue of the threads `threads`, each free.
    pub(crate) fn new(threads: Vec<RuntimeThread>) -> Queue {
        let free = vec![true; threads.len()];
        let slots = threads.into_iter().map(|thread| Some(Arc::new(Mutex::new(thread)))).collect();
        Queue {
            state: Mutex::new(State { slots, free, waiting: VecDeque::new(), next_ticket: 0, closed: false, retired: 0 }),
            changed: Condvar::new(),
        }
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
        self.changed.notify_all();
        let end = Instant::now().checked_add(wait);
        loop {
            if state.closed {
                state.leave(ticket);
                self.changed.notify_all();
                return Err(Busy);
            }
            if state.waiting.front() == Some(&ticket)
                && let Some(grant) = state.grant()
            {
                state.waiting.pop_front();
                // The next session of the queue can be at the head now.
                self.changed.notify_all();
                return Ok(grant);
            }
            state = match end {
                // A wait too long for an `Instant` is a wait with no end.
                None => self.changed.wait(state).unwrap_or_else(PoisonError::into_inner),
                Some(end) => {
                    let rest = end.saturating_duration_since(Instant::now());
                    if rest.is_zero() {
                        state.leave(ticket);
                        self.changed.notify_all();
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
        self.changed.notify_all();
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
        self.changed.notify_all();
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

    /// Blocks until `done` is true for the counts. It waits on the condition variable of the queue, which each change
    /// of a slot or of the waiting sessions wakes.
    pub(crate) fn wait_for(&self, done: impl Fn(&QueueCounts) -> bool) {
        let mut state = self.state();
        while !done(&QueueCounts::of(&state)) {
            state = self.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Closes the queue: each wait ends with `Busy`, and the threads of the slots are given back for their drop.
    pub(crate) fn close(&self) -> Vec<Runtime> {
        let mut state = self.state();
        state.closed = true;
        let threads = state.slots.iter_mut().filter_map(Option::take).collect();
        self.changed.notify_all();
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
