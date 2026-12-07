//! The pool of the harness, for the two models: a runtime has `places` places (model (a): 1; model (b):
//! the calls for each runtime). A call takes the runtime with the fewest calls. The queue serves write
//! sessions first (spec 7.5); a write session waits at most 5 s and the queue holds at most 1,000 of
//! them, else `server_busy`. The first `write_only` runtimes take only write sessions (model (a)'s share).
//! The last `others_first` runtimes, when they become free, serve a waiting call that is not a write session
//! first (`a_fair`: a share of the queue for the other calls, so that they do not starve).
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::oneshot;

use crate::runtime::{Mailbox, RuntimeThread, Settings};

/// The wait of a write session for a runtime (spec 7.5).
pub const QUEUE_WAIT: Duration = Duration::from_secs(5);
/// The largest number of waiting write sessions (spec 7.5).
pub const QUEUE_LIMIT: usize = 1000;

/// The class of a call in the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// A write session (a client write with a hook): served first, with the wait limit.
    Write,
    /// Any other call (a slow call, a job): no wait limit.
    Other,
}

struct State {
    active: Vec<usize>,
    places: usize,
    write_only: usize,
    others_first: usize,
    writes: VecDeque<oneshot::Sender<usize>>,
    others: VecDeque<oneshot::Sender<usize>>,
}

impl State {
    fn pick(&self, class: Class) -> Option<usize> {
        let first = if class == Class::Write { 0 } else { self.write_only };
        (first..self.active.len()).filter(|&i| self.active[i] < self.places).min_by_key(|&i| (self.active[i], i))
    }
}

/// The pool: its runtime threads and its queue.
pub struct Pool {
    state: Arc<Mutex<State>>,
    /// The runtime threads.
    pub runtimes: Vec<RuntimeThread>,
}

/// A place on a runtime, held until it drops.
pub struct Lease {
    state: Arc<Mutex<State>>,
    /// The index of the runtime.
    pub index: usize,
    /// The mailbox of the runtime.
    pub mailbox: Mailbox,
}

impl Drop for Lease {
    fn drop(&mut self) {
        release(&self.state, self.index);
    }
}

fn release(state: &Arc<Mutex<State>>, index: usize) {
    let mut state = state.lock().unwrap();
    state.active[index] -= 1;
    let write_only = index < state.write_only;
    let others_first = index >= state.active.len() - state.others_first;
    loop {
        let waiter = if others_first {
            match state.others.pop_front().or_else(|| state.writes.pop_front()) {
                Some(waiter) => waiter,
                None => return,
            }
        } else {
            match state.writes.pop_front() {
                Some(waiter) => waiter,
                None if write_only => return,
                None => match state.others.pop_front() {
                    Some(waiter) => waiter,
                    None => return,
                },
            }
        };
        // A waiter that gave up (its receiver dropped) is skipped.
        if waiter.send(index).is_ok() {
            state.active[index] += 1;
            return;
        }
    }
}

impl Pool {
    /// A pool of `count` runtime threads with `places` places each; the first `write_only` take only write sessions,
    /// and the last `others_first` serve a waiting call that is not a write session first.
    pub fn start(count: usize, places: usize, write_only: usize, others_first: usize, settings: &Settings) -> Self {
        assert!(write_only + others_first <= count);
        let runtimes = (0..count).map(|i| RuntimeThread::start(i, settings.clone())).collect();
        let state = State { active: vec![0; count], places, write_only, others_first, writes: VecDeque::new(), others: VecDeque::new() };
        Self { state: Arc::new(Mutex::new(state)), runtimes }
    }

    /// A place for a call of `class`, or `None` (`server_busy`) for a write session that waited too long
    /// or found the queue full.
    pub async fn acquire(&self, class: Class) -> Option<Lease> {
        let waiting = {
            let mut state = self.state.lock().unwrap();
            if let Some(index) = state.pick(class) {
                state.active[index] += 1;
                drop(state);
                return Some(self.lease(index));
            }
            let (sender, receiver) = oneshot::channel();
            match class {
                Class::Write => {
                    state.writes.retain(|w| !w.is_closed());
                    if state.writes.len() >= QUEUE_LIMIT {
                        return None;
                    }
                    state.writes.push_back(sender);
                }
                Class::Other => state.others.push_back(sender),
            }
            receiver
        };
        let mut waiting = waiting;
        let index = match class {
            Class::Write => {
                if let Ok(given) = tokio::time::timeout(QUEUE_WAIT, &mut waiting).await {
                    given.ok()?
                } else {
                    // A place given at the same time as the time-out goes back.
                    waiting.close();
                    if let Ok(index) = waiting.try_recv() {
                        release(&self.state, index);
                    }
                    return None;
                }
            }
            Class::Other => waiting.await.ok()?,
        };
        Some(self.lease(index))
    }

    fn lease(&self, index: usize) -> Lease {
        Lease { state: self.state.clone(), index, mailbox: self.runtimes[index].mailbox.clone() }
    }
}

/// What the tests of subject 5 share: a writer, the counters and the probe.
#[cfg(test)]
pub mod test_support {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    use tokio::sync::oneshot;

    use crate::runtime::{CallRequest, Job, Mailbox, Outcome, Settings};
    use crate::writer::{self, Command, Counters, Op, WriteOutcome};

    /// A writer on a new database, and the settings of the runtimes.
    pub struct Bed {
        /// The directory of the database.
        pub dir: tempfile::TempDir,
        /// The writer.
        pub writer: mpsc::Sender<Command>,
        /// The counters.
        pub counters: Arc<Counters>,
        /// The tags that `__probe` sent.
        pub probe: tokio::sync::mpsc::UnboundedReceiver<u64>,
        /// The settings of the runtimes.
        pub settings: Settings,
    }

    static NEXT_CALL: AtomicU64 = AtomicU64::new(1);

    /// A new call id.
    pub fn next_call() -> u64 {
        NEXT_CALL.fetch_add(1, Ordering::SeqCst)
    }

    impl Bed {
        /// Model (a) with `concurrent` false; model (b) with it true, and `context_per_call` for candidate (i).
        pub fn new(concurrent: bool, context_per_call: bool) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let counters = Arc::new(Counters::default());
            let writer = writer::start(dir.path(), counters.clone());
            let (probe_sender, probe) = tokio::sync::mpsc::unbounded_channel();
            let settings = Settings {
                concurrent,
                context_per_call,
                memory: 32 * 1024 * 1024,
                slow: Duration::from_millis(10),
                counters: counters.clone(),
                writer: writer.clone(),
                probe: Some(probe_sender),
                slow_waiting: Arc::new(AtomicUsize::new(0)),
                slow_changed: Arc::default(),
                gates: Arc::new(Mutex::new(HashMap::new())),
            };
            Self { dir, writer, counters, probe, settings }
        }

        /// A gate for the hook call of the write of `id`.
        pub fn hook_gate(&self, id: &str) -> oneshot::Sender<()> {
            let (open, gate) = oneshot::channel();
            self.settings.gates.lock().unwrap().insert(id.to_string(), gate);
            open
        }

        /// The three counters of what a call did after its cut: database requests, log events, enqueues.
        pub fn after_cut(&self) -> (usize, usize, usize) {
            (
                self.counters.db_after_cut.load(Ordering::SeqCst),
                self.counters.log_after_cut.load(Ordering::SeqCst),
                self.counters.enqueue_after_cut.load(Ordering::SeqCst),
            )
        }

        /// Sends a write of one row with `hook` to the writer, with the session `mailbox`.
        pub fn write(&self, mailbox: &Mailbox, id: &str, hook: &'static str, limit: Duration) -> (u64, oneshot::Receiver<WriteOutcome>) {
            let call = next_call();
            let (reply, outcome) = oneshot::channel();
            let ops = vec![Op { call, id: id.to_string() }];
            self.writer.send(Command::Write { ops, session: Some((mailbox.clone(), hook)), limit, reply }).unwrap();
            (call, outcome)
        }

        /// The writer answers a command that comes after the ones before it.
        pub async fn ping(&self) {
            let (reply, answer) = oneshot::channel();
            self.writer.send(Command::Ping { reply }).unwrap();
            answer.await.unwrap();
        }
    }

    /// Sends a call to a runtime; the receiver gives its outcome (`Recreated` when the runtime dropped it).
    pub fn call(
        mailbox: &Mailbox,
        kind: &'static str,
        id: &str,
        limit: Duration,
        gate: Option<oneshot::Receiver<()>>,
    ) -> (u64, oneshot::Receiver<Outcome>) {
        let call = next_call();
        let (done, outcome) = oneshot::channel();
        let request = CallRequest { call, kind, id: id.to_string(), limit, gate, done };
        assert!(mailbox.send(Job::Call(request)).is_ok());
        (call, outcome)
    }

    /// The outcome of a call.
    pub async fn outcome(receiver: oneshot::Receiver<Outcome>) -> Outcome {
        receiver.await.unwrap_or(Outcome::Recreated)
    }
}
