//! A flock(2) that its drop unlocks before the close.
//!
//! A close alone is not sufficient. A flock belongs to the open file description, and a child that another thread
//! spawns (`posix_spawn` or fork) gets a copy of the descriptor until its exec closes it (`FD_CLOEXEC`). If the last
//! close of this process comes in that window, the copy keeps the lock, and the next lock of the file fails. An unlock
//! through any descriptor of the description ends the lock at once, also for the copies. The hazard comes from a spawn,
//! so the guard is in this crate, which every crate can use.
use std::fs::File;
use std::ops::Deref;

/// A file that the caller has locked (`try_lock`, `lock`, `try_lock_shared` or `lock_shared`). The drop unlocks it,
/// then closes it.
///
/// The caller keeps its own lock call and wraps the file right after its `Ok`. An unlock of a file that is not locked
/// does nothing, so a wrap of a file with no lock is harmless.
#[must_use]
#[derive(Debug)]
pub struct FileLock {
    file: File,
}

impl FileLock {
    /// The guard of `file`, which the caller has locked.
    pub fn held(file: File) -> FileLock {
        FileLock { file }
    }
}

impl Deref for FileLock {
    type Target = File;

    fn deref(&self) -> &File {
        &self.file
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // The close follows also on an error; the next lock of the file then refuses, it never shares.
        if let Err(error) = self.file.unlock() {
            tracing::warn!(error = %error, file = ?self.file, "a file lock was not unlocked before its close");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{File, OpenOptions};
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;

    use ferrobase_testlog::ChildWithCopy;

    use super::FileLock;

    fn private_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    fn open(path: &Path) -> File {
        OpenOptions::new().create(true).truncate(false).write(true).open(path).unwrap()
    }

    /// A child that holds a copy of the descriptor does not keep an exclusive lock after the drop of the guard.
    #[test]
    fn a_child_with_a_copy_does_not_keep_an_exclusive_lock() {
        let dir = private_dir();
        let path = dir.path().join("lock");
        let file = open(&path);
        file.try_lock().unwrap();
        let lock = FileLock::held(file);
        let child = ChildWithCopy::start(&lock);
        drop(lock);
        let again = open(&path).try_lock().map_err(|error| error.to_string());
        drop(child);
        assert_eq!(again, Ok(()), "the copy of the descriptor in the child kept the exclusive lock after the drop");
    }

    /// A child that holds a copy of the descriptor does not keep a shared lock after the drop of the guard.
    #[test]
    fn a_child_with_a_copy_does_not_keep_a_shared_lock() {
        let dir = private_dir();
        let path = dir.path().join("lock");
        let file = open(&path);
        file.try_lock_shared().unwrap();
        let lock = FileLock::held(file);
        let child = ChildWithCopy::start(&lock);
        drop(lock);
        let again = open(&path).try_lock().map_err(|error| error.to_string());
        drop(child);
        assert_eq!(again, Ok(()), "the copy of the descriptor in the child kept the shared lock after the drop");
    }
}
