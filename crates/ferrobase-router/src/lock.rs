//! The lock of the root (plan 9-2, ruling 3 and checklist 7): an exclusive flock(2) of `<root>/control/lock`, which the
//! router holds from before the reap of leftover shards and the bind of the admin socket to its end. A second router on
//! the same root does not start.
//!
//! A close alone does not end the lock in time: a flock belongs to the open file description, and a child that another
//! thread starts gets a copy of the descriptor until its exec closes it (std opens each file close-on-exec). So the drop
//! unlocks before the close, as `DataDirLock` of the core does.
use std::{fs::File, io, os::unix::fs::OpenOptionsExt as _, path::PathBuf};

use crate::root::Root;

/// The name of the lock file below the root.
pub const LOCK_FILE: &str = "control/lock";

/// An error of the lock of the root.
#[derive(Debug, thiserror::Error)]
pub enum LockError {
    /// Another process holds the lock: another router runs on this root.
    #[error("another router runs on this root (it holds the lock {0})")]
    Held(PathBuf),
    /// The lock file cannot be opened or locked.
    #[error("cannot lock {path}: {source}")]
    Io {
        /// The lock file.
        path: PathBuf,
        /// The error of the system.
        source: io::Error,
    },
}

/// The held lock of a root. The drop unlocks it, then closes the file.
#[derive(Debug)]
pub struct RootLock {
    file: File,
}

impl RootLock {
    /// Takes the exclusive lock of `<root>/control/lock` (made with mode 0600 when absent), with no wait.
    ///
    /// # Errors
    ///
    /// [`LockError::Held`] when another process holds it; [`LockError::Io`] for an error of the system.
    pub fn take(root: &Root) -> Result<RootLock, LockError> {
        let path = root.path().join(LOCK_FILE);
        let io_error = |source| LockError::Io { path: path.clone(), source };
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW)
            .open(&path)
            .map_err(io_error)?;
        match file.try_lock() {
            Ok(()) => Ok(RootLock { file }),
            Err(std::fs::TryLockError::WouldBlock) => Err(LockError::Held(path)),
            Err(std::fs::TryLockError::Error(error)) => Err(io_error(error)),
        }
    }
}

impl Drop for RootLock {
    fn drop(&mut self) {
        if let Err(error) = self.file.unlock() {
            tracing::warn!(error = %error, "the lock of the root was not unlocked before its close");
        }
    }
}
