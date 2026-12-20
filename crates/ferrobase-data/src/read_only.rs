//! The read-only mode of one app (plan 9-1, ruling 14). While the mode is on, the writer of the database refuses each
//! write command with `read_only` (`WriteError::ReadOnly`): a write of a user, of server code, of a job and of a Rust
//! package. The log database is another file, so it is still written. A batch that the writer began before the mode
//! commits. The job runner and the scheduler start no new run while the mode is on.
//!
//! The value belongs to one `Database`: two apps of one process have two values.
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::watch;

/// A future that can go to another thread, with the lifetime `'a`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A hook that [`crate::Database::enter_read_only`] runs after the mode is on, before it answers.
pub type EnterHook = Box<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// The read-only mode of one app. A clone shares the mode and the hooks.
#[derive(Clone)]
pub struct ReadOnly {
    inner: Arc<Inner>,
}

struct Inner {
    /// True while the mode is on.
    on: watch::Sender<bool>,
    /// The hooks of `on_enter`, in the order of their registration.
    hooks: Mutex<Vec<Arc<EnterHook>>>,
    /// The hold of the next write command of the writer (`Database::hold_next_write_for_tests`).
    #[cfg(any(test, feature = "test-support"))]
    hold: Mutex<Option<WriteHold>>,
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
                hooks: Mutex::new(Vec::new()),
                #[cfg(any(test, feature = "test-support"))]
                hold: Mutex::new(None),
            }),
        }
    }
}

impl std::fmt::Debug for ReadOnly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadOnly").field("on", &self.is_on()).finish_non_exhaustive()
    }
}

impl ReadOnly {
    /// True while the mode is on.
    #[must_use]
    pub fn is_on(&self) -> bool {
        *self.inner.on.borrow()
    }

    /// A receiver of the mode: it sees each change.
    #[must_use]
    pub fn watch(&self) -> watch::Receiver<bool> {
        self.inner.on.subscribe()
    }

    /// Adds a hook that each enter runs after the mode is on and before the enter answers (for example, the flush of
    /// a document room). A write of the hook gets `read_only`.
    pub fn on_enter(&self, hook: EnterHook) {
        self.inner.hooks.lock().unwrap_or_else(PoisonError::into_inner).push(Arc::new(hook));
    }

    /// Resolves when the mode is off: at once when it is off now.
    pub async fn off(&self) {
        let mut on = self.watch();
        // The sender lives as long as `self`, so the wait cannot fail.
        let _ = on.wait_for(|on| !*on).await;
    }

    /// Sets the mode. Only the writer turns it on (`WriterCommand::EnterReadOnly`), so that the batch in progress ends
    /// first.
    pub(crate) fn set(&self, on: bool) {
        self.inner.on.send_replace(on);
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
