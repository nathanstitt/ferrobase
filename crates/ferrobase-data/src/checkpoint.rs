//! The controlled WAL checkpoint (plan 2d-3 ruling 30; spec 19 "WAL checkpoints"): the writer connection runs no
//! checkpoint of its own. A WAL hook writes the frame count of each commit into a cell of the writer thread; after the
//! commit the writer reads it and, from [`PASSIVE_FRAMES`] on, asks a checkpoint task of its own database, which runs
//! `PASSIVE` (or `RESTART` from [`RESTART_FRAMES`]) on its own connection. A commit never waits for a `PASSIVE`.
//!
//! From [`RESTART_FRAMES`] the writer waits before its next command until the task has run the `RESTART` (ruling 91): a
//! `RESTART` must get the write lock, and nonstop commits would leave it no gap, so the WAL would grow with no bound.
//! The writer asks after each command, from the frame count of the last commit of that command, so a command that
//! commits many times can pass [`RESTART_FRAMES`] with no gap. The wait in the writer is at most the busy wait of the
//! checkpoint connection; after it the writer goes on with a warning, and it does not wait again before the WAL has
//! grown by [`RESTART_FRAMES`] more frames. That is not all of the time that the writes stop: a `RESTART` holds the
//! SQLite write lock while it waits for the readers, up to its own busy wait, and while a long reader holds the WAL
//! above [`RESTART_FRAMES`] each ask runs such a `RESTART`, so each commit can wait on the lock for up to that busy
//! wait. A commit whose own busy wait ends first fails.
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rusqlite::Connection;

/// From this frame count of a commit the writer asks the task for a `PASSIVE` checkpoint (the measured design, S4).
pub(crate) const PASSIVE_FRAMES: i32 = 1_000;
/// From this frame count the task runs a `RESTART` checkpoint, which waits for the writer and the readers and then starts
/// the WAL again from its beginning.
pub(crate) const RESTART_FRAMES: i32 = 4_000;
/// The busy wait of the checkpoint connection: the 5 s of the store's other connections, which the spike measured. A
/// `RESTART` waits through a write for the lock; with no wait it does not reset the WAL.
pub(crate) const CHECKPOINT_BUSY_MS: u32 = 5_000;

thread_local! {
    /// The frame count that the WAL hook of the writer connection wrote at the last commit of this thread. Only the
    /// writer thread of a database commits on its writer connection, so this is the state of one database's writer.
    static WAL_FRAMES: Cell<i32> = const { Cell::new(0) };
}

/// One checkpoint of the task (test-support notice): the frames that the writer's commit left, the mode, and the result
/// row of `PRAGMA wal_checkpoint` (busy, log, checkpointed), or `None` when it failed.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckpointEvent {
    /// The frame count of the commit that asked.
    pub asked_frames: i32,
    /// True for a `RESTART`, false for a `PASSIVE`.
    pub restart: bool,
    /// The row of `PRAGMA wal_checkpoint`: busy (0 or 1), the frames of the WAL, the frames checkpointed.
    pub result: Option<(i32, i32, i32)>,
}

/// A callback that gets each checkpoint of the task (test-support).
#[cfg(any(test, feature = "test-support"))]
pub type OnCheckpoint = Box<dyn Fn(&CheckpointEvent) + Send>;

/// How the writer checkpoints (test-support): the controlled checkpoint, or SQLite's own auto-checkpoint as before ruling
/// 30 (no hook and no task; the refuse case of WC1).
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CheckpointMode {
    /// The hook and the task of ruling 30.
    #[default]
    Controlled,
    /// `wal_autocheckpoint` 1,000 on the writer connection, no hook and no task.
    SqliteDefault,
}

/// The test-support settings of the checkpoint task, taken from `Options` at the open. A product build has none.
#[derive(Default)]
pub(crate) struct TaskSettings {
    /// Gets each checkpoint of the task.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) on_checkpoint: Option<OnCheckpoint>,
    /// The task waits for one message before each checkpoint.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) gate: Option<Receiver<()>>,
    /// The busy wait of the checkpoint connection in place of [`CHECKPOINT_BUSY_MS`].
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) busy_timeout_ms: Option<u32>,
    /// Called at the first busy call of each checkpoint.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) on_busy: Option<Box<dyn Fn() + Send>>,
}

/// The WAL hook of the writer connection: it writes the frame count of the commit into [`WAL_FRAMES`] and runs no
/// checkpoint.
fn wal_frames_hook(_wal: &rusqlite::hooks::Wal, frames: std::ffi::c_int) -> rusqlite::Result<()> {
    WAL_FRAMES.with(|cell| cell.set(frames));
    Ok(())
}

/// Turns SQLite's auto-checkpoint off on the writer connection and puts [`wal_frames_hook`] on it. The read-back comes
/// before the hook: SQLite reads 0 while any WAL hook is on. Gives the value read back, which is 0.
///
/// # Errors
///
/// SQLite's error, or `wal_autocheckpoint` that does not read 0 (as `SQLITE_MISUSE`).
pub(crate) fn take_control(conn: &Connection) -> rusqlite::Result<i32> {
    conn.execute_batch("PRAGMA wal_autocheckpoint = 0")?;
    let read: i32 = conn.query_row("PRAGMA wal_autocheckpoint", [], |row| row.get(0))?;
    if read != 0 {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_MISUSE),
            Some(format!("wal_autocheckpoint reads {read} after it was set to 0")),
        ));
    }
    conn.wal_hook(Some(wal_frames_hook));
    Ok(read)
}

/// The value of `wal_autocheckpoint` that SQLite's own mode sets (test-support, `CheckpointMode::SqliteDefault`).
pub(crate) fn read_autocheckpoint(conn: &Connection) -> rusqlite::Result<i32> {
    conn.query_row("PRAGMA wal_autocheckpoint", [], |row| row.get(0))
}

/// The `RESTART`s that the writer waits for (ruling 91): the number of the last one that it asked, the number of the last
/// one that the task ran, and whether that one started the WAL again.
#[derive(Default)]
struct RestartCount {
    asked: u64,
    ran: u64,
    restarted: bool,
}

/// [`RestartCount`] under its lock, with the signal of each `RESTART` that the task ran. The lock is a leaf: no other
/// lock is taken while it is held.
#[derive(Default)]
struct Restarts {
    count: Mutex<RestartCount>,
    ran: Condvar,
}

impl Restarts {
    fn lock(&self) -> std::sync::MutexGuard<'_, RestartCount> {
        // Counters with no invariant that a panic can break half way.
        self.count.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A new ask of the writer; gives its number.
    fn ask(&self) -> u64 {
        let mut count = self.lock();
        count.asked += 1;
        count.asked
    }

    /// The number of the last ask that no `RESTART` has answered, if any.
    fn unanswered(&self) -> Option<u64> {
        let count = self.lock();
        (count.asked > count.ran).then_some(count.asked)
    }

    /// The task ran a `RESTART` for the asks up to `asked`; `restarted` when it started the WAL again.
    fn answer(&self, asked: u64, restarted: bool) {
        let mut count = self.lock();
        if asked > count.ran {
            count.ran = asked;
            count.restarted = restarted;
        }
        drop(count);
        self.ran.notify_all();
    }

    /// Waits until a `RESTART` answered the ask `asked`, at most `bound`. Gives whether it started the WAL again, or
    /// `None` at the bound.
    fn wait(&self, asked: u64, bound: Duration) -> Option<bool> {
        let deadline = Instant::now() + bound;
        let mut count = self.lock();
        loop {
            if count.ran >= asked {
                return Some(count.restarted);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            count = match self.ran.wait_timeout(count, left) {
                Ok((count, _)) => count,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }
}

/// The writer's side: after each commit of the writer connection it takes the frame count of the hook and asks the
/// task when the count is at least [`PASSIVE_FRAMES`].
pub(crate) struct Asker {
    asks: SyncSender<()>,
    /// The frame count of the last ask, which the task reads when it runs: an ask that waits in the channel can be older
    /// than the WAL.
    frames: Arc<AtomicI32>,
    restarts: Arc<Restarts>,
    /// The bound of the wait behind a `RESTART`; zero: no wait (test-support).
    wait: Duration,
    /// The frame count from which the writer waits behind a `RESTART`: [`RESTART_FRAMES`], or, after a wait that did not
    /// start the WAL again, [`RESTART_FRAMES`] more than the frames of that wait.
    wait_from: Cell<i32>,
    /// The WAL file, for the warning.
    wal: PathBuf,
}

impl Asker {
    /// Takes the frame count of the last commit of this thread and asks the task when it is at least
    /// [`PASSIVE_FRAMES`]. The send never waits: a full channel means that an ask is there already, and the task reads the
    /// new count. From [`Asker::wait_from`] frames the writer then waits for the `RESTART`, at most [`Asker::wait`].
    pub(crate) fn after_commit(&self) {
        let frames = WAL_FRAMES.with(Cell::take);
        // 0: the command committed nothing, which says nothing of the WAL. A commit below 4,000 frames means that the
        // WAL started again.
        if frames > 0 && frames < RESTART_FRAMES {
            self.wait_from.set(RESTART_FRAMES);
        }
        if frames < PASSIVE_FRAMES {
            return;
        }
        self.frames.store(frames, Ordering::SeqCst);
        // The ask is counted after the frames are stored: the task reads the count first, so a counted ask comes with
        // its frames.
        let asked = (frames >= self.wait_from.get() && !self.wait.is_zero()).then(|| self.restarts.ask());
        match self.asks.try_send(()) {
            Ok(()) | Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(_)) => {
                tracing::warn!(event = "wal_checkpoint_failed", frames, "the checkpoint task has ended; no checkpoint runs");
                return;
            }
        }
        let Some(asked) = asked else { return };
        let started = Instant::now();
        match self.restarts.wait(asked, self.wait) {
            Some(true) => self.wait_from.set(RESTART_FRAMES),
            answer => {
                tracing::warn!(
                    event = "wal_restart_wait_ended",
                    frames,
                    waited_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    bound_reached = answer.is_none(),
                    wal = %self.wal.display(),
                    "the writer waited behind a WAL RESTART that did not start the WAL again; the writes go on"
                );
                self.wait_from.set(frames.saturating_add(RESTART_FRAMES));
            }
        }
    }
}

/// The task's side of the asks: the channel, the frame count of the last ask, and the `RESTART`s that the writer waits
/// for.
pub(crate) struct Asks {
    asks: Receiver<()>,
    frames: Arc<AtomicI32>,
    restarts: Arc<Restarts>,
}

impl Asks {
    /// Waits for the next ask; `None` when the writer's [`Asker`] is gone.
    fn next(&self) -> Option<()> {
        self.asks.recv().ok()
    }

    /// The frame count of the last ask, which it takes: an ask that comes after the checkpoint brings its own count, so
    /// a late ask after a `RESTART` does not run a second `RESTART` on the new, small WAL.
    fn take_frames(&self) -> i32 {
        self.frames.swap(0, Ordering::SeqCst)
    }

    /// Drops the asks that are in the channel now.
    fn drain(&self) {
        while !matches!(self.asks.try_recv(), Err(TryRecvError::Empty | TryRecvError::Disconnected)) {}
    }
}

/// The checkpoint task of one database: its thread, which owns its own connection.
pub(crate) struct CheckpointTask {
    thread: Option<JoinHandle<()>>,
}

impl CheckpointTask {
    /// The channel of the asks: the writer's [`Asker`] and the task's [`Asks`] for [`CheckpointTask::start`]. `wait` is
    /// the bound of the writer's wait behind a `RESTART`, and `wal` the WAL file of the database.
    pub(crate) fn channel(wait: Duration, wal: PathBuf) -> (Asker, Asks) {
        let (asks, receiver) = std::sync::mpsc::sync_channel(1);
        let frames = Arc::new(AtomicI32::new(0));
        let restarts = Arc::new(Restarts::default());
        let asker = Asker { asks, frames: frames.clone(), restarts: restarts.clone(), wait, wait_from: Cell::new(RESTART_FRAMES), wal };
        (asker, Asks { asks: receiver, frames, restarts })
    }

    /// Starts the task on the database file `path` with its own connection.
    ///
    /// # Errors
    ///
    /// The connection cannot be opened or set, or the thread cannot start.
    pub(crate) fn start(path: &Path, asks: Asks, settings: TaskSettings) -> Result<CheckpointTask, crate::OpenError> {
        let setup = |source| crate::OpenError::Setup { path: path.to_path_buf(), source };
        let conn = crate::connection::open(path).map_err(setup)?;
        #[cfg(any(test, feature = "test-support"))]
        let busy_ms = settings.busy_timeout_ms.unwrap_or(CHECKPOINT_BUSY_MS);
        #[cfg(not(any(test, feature = "test-support")))]
        let busy_ms = CHECKPOINT_BUSY_MS;
        conn.busy_timeout(Duration::from_millis(u64::from(busy_ms))).map_err(setup)?;
        #[cfg(any(test, feature = "test-support"))]
        let work = {
            let TaskSettings { on_checkpoint, gate, on_busy, .. } = settings;
            let busy = on_busy.map(|hook| busy::State { hook, timeout_ms: busy_ms, waited_ms: 0 });
            move || run(&conn, &asks, on_checkpoint.as_deref(), gate.as_ref(), busy)
        };
        #[cfg(not(any(test, feature = "test-support")))]
        let work = {
            let TaskSettings {} = settings;
            move || run(&conn, &asks)
        };
        let thread = ferrobase_spawn::thread("ferrobase-checkpoint").spawn(work).map_err(crate::OpenError::Spawn)?;
        Ok(CheckpointTask { thread: Some(thread) })
    }

    /// Joins the thread. The caller dropped the writer's [`Asker`] first, so the task's wait ends.
    pub(crate) fn join(&mut self) {
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::error!(event = "wal_checkpoint_failed", "the checkpoint task panicked");
        }
    }
}

/// The loop of the task: it waits only on its channel. For each ask it runs one checkpoint for the frame count of the last
/// ask, then drops the asks that came while it ran: the next commit asks again when the WAL still has the frames.
#[cfg(any(test, feature = "test-support"))]
fn run(
    conn: &Connection,
    asks: &Asks,
    on_checkpoint: Option<&(dyn Fn(&CheckpointEvent) + Send)>,
    gate: Option<&Receiver<()>>,
    busy: Option<busy::State>,
) {
    if let Some(state) = busy {
        busy::install(conn, state);
    }
    while asks.next().is_some() {
        loop {
            // A closed gate does not hold the task.
            if let Some(gate) = gate {
                let _ = gate.recv();
            }
            busy::start_checkpoint();
            let (asked_frames, restart, result) = answer_asks(conn, asks);
            if let Some(notice) = on_checkpoint {
                notice(&CheckpointEvent { asked_frames, restart, result });
            }
            asks.drain();
            // An ask that the drain dropped while the writer waits for its `RESTART`: no commit comes to ask again.
            if asks.restarts.unanswered().is_none() {
                break;
            }
        }
    }
}

/// The loop of the task: it waits only on its channel. For each ask it runs one checkpoint for the frame count of the last
/// ask, then drops the asks that came while it ran: the next commit asks again when the WAL still has the frames.
#[cfg(not(any(test, feature = "test-support")))]
fn run(conn: &Connection, asks: &Asks) {
    while asks.next().is_some() {
        loop {
            answer_asks(conn, asks);
            asks.drain();
            // An ask that the drain dropped while the writer waits for its `RESTART`: no commit comes to ask again.
            if asks.restarts.unanswered().is_none() {
                break;
            }
        }
    }
}

/// One checkpoint for the asks so far: a `RESTART` when the frames of the last ask are at least [`RESTART_FRAMES`] or the
/// writer waits for one. The ask count is read before the frames: the writer stores the frames before it counts the ask.
/// Gives the frames, the mode (true: `RESTART`) and the result of [`checkpoint`].
fn answer_asks(conn: &Connection, asks: &Asks) -> (i32, bool, Option<(i32, i32, i32)>) {
    let waiting = asks.restarts.unanswered();
    let frames = asks.take_frames();
    let (restart, result) = checkpoint(conn, frames, waiting.is_some());
    if restart && let Some(asked) = waiting {
        asks.restarts.answer(asked, result.is_some_and(|(busy, _, _)| busy == 0));
    }
    (frames, restart, result)
}

/// One checkpoint: `RESTART` from [`RESTART_FRAMES`] or when `wanted`, else `PASSIVE` (two constant texts). A failure is
/// logged. Gives the mode (true: `RESTART`) and the result row of `PRAGMA wal_checkpoint` (busy, log, checkpointed), or
/// `None` when it failed.
fn checkpoint(conn: &Connection, frames: i32, wanted: bool) -> (bool, Option<(i32, i32, i32)>) {
    let restart = wanted || frames >= RESTART_FRAMES;
    let sql = if restart { "PRAGMA wal_checkpoint(RESTART)" } else { "PRAGMA wal_checkpoint(PASSIVE)" };
    let result = conn.query_row(sql, [], |row| Ok((row.get::<_, i32>(0)?, row.get::<_, i32>(1)?, row.get::<_, i32>(2)?)));
    let result = match result {
        Ok(row) => Some(row),
        Err(error) => {
            tracing::warn!(event = "wal_checkpoint_failed", frames, restart, error = %error, "a WAL checkpoint failed; the task goes on");
            None
        }
    };
    if let Some((busy, log, checkpointed)) = result {
        tracing::debug!(frames, restart, busy, log, checkpointed, "a WAL checkpoint ran");
    }
    (restart, result)
}

/// The test-support busy handler of the checkpoint connection: the busy handler of rusqlite 0.37 is a bare `fn`, so its
/// state is a thread local of the checkpoint thread.
#[cfg(any(test, feature = "test-support"))]
mod busy {
    use std::cell::RefCell;
    use std::time::Duration;

    use rusqlite::Connection;

    /// The sleeps of the busy wait, as `sqlite3_busy_timeout` makes them (ms); the last one repeats.
    const DELAYS_MS: [u32; 12] = [1, 2, 5, 10, 15, 20, 25, 25, 25, 50, 50, 100];

    /// The state of the busy handler.
    pub(super) struct State {
        /// Called at the first busy call of each checkpoint.
        pub(super) hook: Box<dyn Fn() + Send>,
        /// The busy wait of the checkpoint connection.
        pub(super) timeout_ms: u32,
        /// The time slept in the current wait.
        pub(super) waited_ms: u32,
    }

    thread_local! {
        /// The state of the busy handler of the checkpoint connection of this thread (test-support).
        static BUSY_HOOK: RefCell<Option<(State, bool)>> = const { RefCell::new(None) };
    }

    /// Puts the handler on `conn` in place of the busy timeout.
    pub(super) fn install(conn: &Connection, state: State) {
        BUSY_HOOK.with(|cell| *cell.borrow_mut() = Some((state, false)));
        if let Err(error) = conn.busy_handler(Some(handler)) {
            tracing::warn!(error = %error, "the busy handler of the checkpoint connection was not set");
        }
    }

    /// A new checkpoint: its first busy call calls the hook again.
    pub(super) fn start_checkpoint() {
        BUSY_HOOK.with(|cell| {
            if let Some((_, called)) = cell.borrow_mut().as_mut() {
                *called = false;
            }
        });
    }

    /// The handler: calls the hook at the first call of the checkpoint, then sleeps and retries up to the timeout.
    fn handler(count: i32) -> bool {
        let sleep = BUSY_HOOK.with(|cell| {
            let mut cell = cell.borrow_mut();
            let (state, called) = cell.as_mut()?;
            if !*called {
                *called = true;
                (state.hook)();
            }
            if count == 0 {
                state.waited_ms = 0;
            }
            let index = usize::try_from(count).unwrap_or(0).min(DELAYS_MS.len() - 1);
            let rest = state.timeout_ms.saturating_sub(state.waited_ms);
            let delay = DELAYS_MS[index].min(rest);
            if delay == 0 {
                return None;
            }
            state.waited_ms = state.waited_ms.saturating_add(delay);
            Some(delay)
        });
        match sleep {
            Some(delay) => {
                std::thread::sleep(Duration::from_millis(u64::from(delay)));
                true
            }
            None => false,
        }
    }
}
