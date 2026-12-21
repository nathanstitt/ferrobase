//! The read-only mode of one app (plan 9-1, ruling 14). While the mode is on, the writer of the database refuses each
//! write command with `read_only` (`WriteError::ReadOnly`): a write of a user, of server code, of a job and of a Rust
//! package. The log database is another file, so it is still written. A batch that the writer began before the mode
//! commits. The job runner and the scheduler start no new run from the start of an enter until the mode ends.
//!
//! An enter has two steps. First the mode is "entering": the hooks of [`ReadOnly::on_enter`] run, and their writes pass
//! the writer (a hook flushes what it holds in memory, for example a document room). Then the writer turns the mode on
//! after the command before it, and gives the sequence number of the last commit, which includes the writes of the
//! hooks. A write of another caller during the hooks passes too, and is in that number: the window is the time of the
//! hooks. After the enter answers, no write passes.
//!
//! The enter and the leave are not serialized here: the caller (the shard) does one enter or leave at a time. A leave
//! during the hooks of an enter is undone by the end of that enter. The caller gives the limit of the hooks
//! (`Database::enter_read_only_within`); an enter past its limit, or one that fails or is dropped before its command
//! reaches the writer, undoes its hold (`UndoHold`).
//!
//! The value belongs to one `Database`: two apps of one process have two values.
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::watch;

/// The text of a write that the read-only mode refused (`WriteError::ReadOnly`). A crate that turns a write error into
/// text of its own (the auth crate) finds the refusal by this text.
pub const READ_ONLY_MESSAGE: &str = "the app is read-only now; send the write again later";

/// How long a client waits before it sends again a write that got `read_only`, in seconds (`Retry-After: 2`).
pub const READ_ONLY_RETRY_AFTER_SECONDS: u64 = 2;

/// A future that can go to another thread, with the lifetime `'a`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A hook that [`crate::Database::enter_read_only`] runs before the mode is on, while the enter waits: its writes pass.
pub type EnterHook = Box<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// The read-only mode of one app. A clone shares the mode and the hooks.
#[derive(Clone)]
pub struct ReadOnly {
    inner: Arc<Inner>,
}

struct Inner {
    /// True while the mode is on: the writer refuses each write.
    on: watch::Sender<bool>,
    /// True from the start of an enter until the leave: no job run and no scheduled fire starts.
    held: watch::Sender<bool>,
    /// The count of the enters since the open.
    entries: AtomicU64,
    /// The hooks of `on_enter`, in the order of their registration.
    hooks: Mutex<Vec<Arc<EnterHook>>>,
    /// The hold of the next write command of the writer (`Database::hold_next_write_for_tests`).
    #[cfg(any(test, feature = "test-support"))]
    hold: Mutex<Option<WriteHold>>,
}

/// What an enter of the read-only mode does when its hooks do not end before its limit
/// (`Database::enter_read_only_within`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PastLimit {
    /// The enter fails with `HooksLimit`, and the mode stays as it was (a request of the supervisor).
    Fail,
    /// The hooks that still run are dropped (their flush is lost) and the mode turns on (the close of an org: ruling 13
    /// needs the mode on during the drain).
    TurnOn,
}

/// The hold of an enter until its command reaches the writer: its drop releases the hold, unless the app was held
/// before the enter (the mode stays as it was) or [`UndoHold::keep`] was called.
pub(crate) struct UndoHold<'a> {
    read_only: &'a ReadOnly,
    undo: bool,
}

impl<'a> UndoHold<'a> {
    /// The first step of an enter (`ReadOnly::hold`), undone at the drop.
    pub(crate) fn hold(read_only: &'a ReadOnly) -> UndoHold<'a> {
        let was_held = read_only.is_held();
        read_only.hold();
        UndoHold { read_only, undo: !was_held }
    }

    /// The command of the enter reached the writer: the hold stays.
    pub(crate) fn keep(mut self) {
        self.undo = false;
    }
}

impl Drop for UndoHold<'_> {
    fn drop(&mut self) {
        if self.undo {
            self.read_only.release();
            tracing::info!("the enter of the read-only mode did not end; the app takes writes again");
        }
    }
}

/// A hold of one write command of the kind `kind` on the writer thread: the writer tells `held`, then waits for `release`.
#[cfg(any(test, feature = "test-support"))]
struct WriteHold {
    kind: &'static str,
    held: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<()>,
}

impl Default for ReadOnly {
    fn default() -> Self {
        ReadOnly {
            inner: Arc::new(Inner {
                on: watch::Sender::new(false),
                held: watch::Sender::new(false),
                entries: AtomicU64::new(0),
                hooks: Mutex::new(Vec::new()),
                #[cfg(any(test, feature = "test-support"))]
                hold: Mutex::new(None),
            }),
        }
    }
}

impl std::fmt::Debug for ReadOnly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadOnly").field("on", &self.is_on()).field("held", &self.is_held()).finish_non_exhaustive()
    }
}

impl ReadOnly {
    /// True while the mode is on: the writer refuses each write.
    #[must_use]
    pub fn is_on(&self) -> bool {
        *self.inner.on.borrow()
    }

    /// True from the start of an enter (its hooks run) until the leave.
    #[must_use]
    pub fn is_held(&self) -> bool {
        *self.inner.held.borrow()
    }

    /// The count of the enters since the open. A run that sees another count at its end met the mode.
    #[must_use]
    pub fn entries(&self) -> u64 {
        self.inner.entries.load(Ordering::SeqCst)
    }

    /// A receiver of the mode (`is_on`): it sees each change.
    #[must_use]
    pub fn watch(&self) -> watch::Receiver<bool> {
        self.inner.on.subscribe()
    }

    /// Adds a hook that each enter runs before the mode is on and before the enter answers (for example, the flush of a
    /// document room). The writes of the hook pass the writer, and the number that the enter gives includes them.
    pub fn on_enter(&self, hook: EnterHook) {
        self.inner.hooks.lock().unwrap_or_else(PoisonError::into_inner).push(Arc::new(hook));
    }

    /// Resolves when no enter holds the app and the mode is off: at once when it is so now.
    pub async fn off(&self) {
        let mut held = self.inner.held.subscribe();
        // The sender lives as long as `self`, so the wait cannot fail.
        let _ = held.wait_for(|held| !*held).await;
    }

    /// The first step of an enter: no new run starts, and the count of the enters goes up.
    pub(crate) fn hold(&self) {
        self.inner.entries.fetch_add(1, Ordering::SeqCst);
        self.inner.held.send_replace(true);
    }

    /// Turns the mode on. Only the writer calls it (`WriterCommand::EnterReadOnly`), so that the batch in progress ends
    /// first.
    pub(crate) fn turn_on(&self) {
        self.inner.on.send_replace(true);
    }

    /// The leave: the mode is off, and the runs start again.
    pub(crate) fn release(&self) {
        self.inner.on.send_replace(false);
        self.inner.held.send_replace(false);
    }

    /// Runs each hook of `on_enter`, one after the other.
    pub(crate) async fn run_hooks(&self) {
        let hooks = self.inner.hooks.lock().unwrap_or_else(PoisonError::into_inner).clone();
        for hook in hooks {
            hook().await;
        }
    }

    /// Arms the hold of the next write command; see `Database::hold_next_write_for_tests`.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn arm_hold(&self, kind: &'static str) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        let (held, on_held) = tokio::sync::oneshot::channel();
        let (release, on_release) = tokio::sync::oneshot::channel();
        *self.inner.hold.lock().unwrap_or_else(PoisonError::into_inner) = Some(WriteHold { kind, held, release: on_release });
        (on_held, release)
    }

    /// On the writer thread, before a write command of the kind `kind` runs: when a hold of that kind is armed, tells the
    /// test and waits for its release (or its drop). The hold is for one command.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn hold_if_armed(&self, kind: &'static str) {
        let hold = {
            let mut armed = self.inner.hold.lock().unwrap_or_else(PoisonError::into_inner);
            if armed.as_ref().is_some_and(|hold| hold.kind == kind) { armed.take() } else { None }
        };
        if let Some(WriteHold { held, release, .. }) = hold {
            let _ = held.send(());
            let _ = release.blocking_recv();
        }
    }
}
