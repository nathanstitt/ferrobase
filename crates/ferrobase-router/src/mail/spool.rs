//! The spool of the MX front (plan 9-3, Task 8; ruling 22; checklist 18, 26, 28 and 36).
//!
//! A message of the MX front waits in one file of `<root>/control/spool/` while the router relays it to the orgs of
//! its recipients (a bounded disk spool: 25 MiB in RAM for each connection would reach the memory of the router).
//!
//! - The directory is 0700 of the router's uid (`root.rs` makes it); [`Spool::start`] opens it by descriptors from `/`
//!   with no follow of a link, checks its kind, owner and mode, and removes each entry that a crash left.
//! - Each file is made below that descriptor with `O_CREAT | O_EXCL | O_NOFOLLOW`, mode 0600, and a name of 16 random
//!   lower hex digits. The file is never opened again by its name: each relay reads the bytes through a copy of the
//!   descriptor with positional reads.
//! - The sum of the bytes of the open files is at most the cap (`router.mail.spoolMaxMb`): each write reserves its
//!   bytes first, and a write that does not fit is refused ([`SpoolFile::reserve`]).
//! - The drop of a [`SpoolFile`] removes the file and gives its bytes back to the sum.
//!
//! No function writes a log line with a byte of a file or a name of a sender or a recipient.
use std::{
    ffi::{CString, OsStr},
    fs::File,
    io::{self, Write as _},
    os::{
        fd::{AsFd as _, OwnedFd},
        unix::fs::FileExt as _,
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use nix::{
    fcntl::{OFlag, openat},
    sys::stat::Mode,
};

use crate::fsat::{self, Kind};

/// The spool directory below the root (fact pass of ruling 22: below `control/`, which the router can write in each
/// mode).
pub const SPOOL_DIR: &str = "control/spool";

/// The mode of the spool directory.
const DIR_MODE: u32 = 0o700;

/// The mode of a spool file.
const FILE_MODE: u32 = 0o600;

/// The tries of a create whose random name exists (a collision of 64 random bits, or a planted name).
const CREATE_TRIES: usize = 4;

/// The bytes of one read of [`SpoolReader::read_at`].
pub(crate) const READ_CHUNK: usize = 64 * 1024;

/// What a [`Spool`] shares.
struct Inner {
    dir: OwnedFd,
    path: PathBuf,
    max: u64,
    used: Mutex<u64>,
}

/// The spool of the MX front. A clone shares it.
#[derive(Clone)]
pub struct Spool {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Spool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Spool").field("path", &self.inner.path).field("max", &self.inner.max).finish_non_exhaustive()
    }
}

impl Spool {
    /// The spool of the root `root` with the sum cap `max_bytes`, and the count of entries that the start removed (the
    /// files of a crash; checklist 26). Call it after `Root::check`, which makes the directory.
    ///
    /// # Errors
    /// A link in the path, a directory of another owner or with another mode than 0700, or the error of the system.
    pub fn start(root: &Path, max_bytes: u64) -> io::Result<(Spool, usize)> {
        let path = root.join(SPOOL_DIR);
        let dir = fsat::open_dir_path(&path)?;
        let facts = fsat::facts_of(&dir)?;
        let uid = nix::unistd::geteuid().as_raw();
        if facts.kind != Kind::Dir || facts.uid != uid || facts.mode != DIR_MODE {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} must be a directory of the uid {uid} with the mode {DIR_MODE:04o}", path.display()),
            ));
        }
        let mut removed = 0;
        // A8: the names come in batches; each batch reads the directory again from its start.
        loop {
            let batch = fsat::names_first(&dir, fsat::LIST_BATCH)?;
            if batch.is_empty() {
                break;
            }
            for name in &batch {
                fsat::remove_tree(&dir, fsat::os(name))?;
                removed += 1;
            }
        }
        let inner = Inner { dir, path, max: max_bytes, used: Mutex::new(0) };
        Ok((Spool { inner: Arc::new(inner) }, removed))
    }

    /// The path of the spool directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// The sum of the bytes of the open spool files.
    #[must_use]
    pub fn used(&self) -> u64 {
        *self.used_lock()
    }

    /// The sum cap.
    #[must_use]
    pub fn max(&self) -> u64 {
        self.inner.max
    }

    /// True when no byte fits the sum cap.
    #[must_use]
    pub fn is_full(&self) -> bool {
        *self.used_lock() >= self.inner.max
    }

    fn used_lock(&self) -> std::sync::MutexGuard<'_, u64> {
        self.inner.used.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A new spool file with a random name.
    ///
    /// # Errors
    /// The error of the system; `AlreadyExists` when [`CREATE_TRIES`] random names exist.
    pub(crate) fn create(&self) -> io::Result<SpoolFile> {
        let mut last = io::Error::from(io::ErrorKind::AlreadyExists);
        for _ in 0..CREATE_TRIES {
            let mut random = [0_u8; 8];
            getrandom::fill(&mut random).map_err(|_| io::Error::other("the system gives no random bytes"))?;
            let name: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
            match self.create_at(&name) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => last = error,
                other => return other,
            }
        }
        Err(last)
    }

    /// A new spool file with the name `name` (a test seam of the flags of the create: a name that exists, also as a
    /// link, gives `AlreadyExists`).
    ///
    /// # Errors
    /// The error of the system.
    #[cfg(feature = "test-support")]
    pub fn create_named(&self, name: &str) -> io::Result<SpoolFile> {
        self.create_at(name)
    }

    /// Makes the file `name` in the spool directory: `O_CREAT | O_EXCL | O_NOFOLLOW`, mode 0600 (set again with
    /// `fchmod`, as the umask can take bits).
    fn create_at(&self, name: &str) -> io::Result<SpoolFile> {
        let c_name = fsat::component(OsStr::new(name))?;
        let flags = OFlag::O_RDWR | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
        let fd = openat(self.inner.dir.as_fd(), c_name.as_c_str(), flags, Mode::from_bits_truncate(FILE_MODE)).map_err(fsat::io_error)?;
        // From here the drop removes the file, also when the mode cannot be set.
        let file = SpoolFile { spool: self.clone(), name: Some(c_name), file: Some(Arc::new(File::from(fd))), reserved: 0, written: 0 };
        if let Some(open) = &file.file {
            fsat::chmod_fd(open.as_fd(), FILE_MODE)?;
        }
        Ok(file)
    }
}

/// One spool file. Its drop removes the file and gives its bytes back to the sum of the spool.
pub struct SpoolFile {
    spool: Spool,
    /// The name; `None` after [`SpoolFile::remove`].
    name: Option<CString>,
    file: Option<Arc<File>>,
    /// The bytes that this file holds of the sum.
    reserved: u64,
    /// The bytes written.
    written: u64,
}

impl std::fmt::Debug for SpoolFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpoolFile").field("written", &self.written).finish_non_exhaustive()
    }
}

impl SpoolFile {
    /// Takes `bytes` more of the sum of the spool; false when they do not fit the cap (nothing is taken then).
    pub(crate) fn reserve(&mut self, bytes: u64) -> bool {
        let mut used = self.spool.used_lock();
        match used.checked_add(bytes) {
            Some(total) if total <= self.spool.inner.max => {
                *used = total;
                self.reserved = self.reserved.saturating_add(bytes);
                true
            }
            _ => false,
        }
    }

    /// Appends `bytes` (reserved before) on a blocking thread.
    ///
    /// # Errors
    /// The error of the system.
    pub(crate) async fn write(&mut self, bytes: Vec<u8>) -> io::Result<()> {
        let Some(file) = self.file.clone() else { return Err(io::Error::other("the spool file is closed")) };
        let length = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        let written = ferrobase_spawn::spawn_blocking(move || (&*file).write_all(&bytes))
            .await
            .map_err(|_| io::Error::other("the write of a spool file stopped"))?;
        written?;
        self.written = self.written.saturating_add(length);
        Ok(())
    }

    /// The bytes written.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.written
    }

    /// True when no byte was written.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.written == 0
    }

    /// A reader of the bytes written so far, through a copy of the descriptor (the name is not opened again).
    pub(crate) fn reader(&self) -> Option<SpoolReader> {
        self.file.as_ref().map(|file| SpoolReader { file: Arc::clone(file), len: self.written })
    }
}

impl SpoolFile {
    /// Removes the file on a blocking thread and gives its bytes back to the sum. The drop does the same on the
    /// caller's thread, for a connection that ends at another step (an error, a cut, a time limit).
    pub(crate) async fn remove(mut self) {
        let Some(name) = self.name.take() else { return };
        drop(self.file.take());
        let spool = self.spool.clone();
        let removed = ferrobase_spawn::spawn_blocking(move || fsat::unlink_at(spool.inner.dir.as_fd(), fsat::os(&name))).await;
        match removed {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::error!(error = %error, "a spool file cannot be removed; the start of the router removes it"),
            Err(_) => tracing::error!("the remove of a spool file stopped; the start of the router removes it"),
        }
    }
}

impl Drop for SpoolFile {
    fn drop(&mut self) {
        // This blocking unlink runs on the runtime only when a session is dropped before `remove` (a cut or a panic):
        // the normal path removes the file on a blocking thread. One unlink in a directory that the router owns is
        // short, and a file left here would hold its room of the spool until the next start.
        drop(self.file.take());
        if let Some(name) = self.name.take()
            && let Err(error) = fsat::unlink_at(self.spool.inner.dir.as_fd(), fsat::os(&name))
        {
            tracing::error!(error = %error, "a spool file cannot be removed; the start of the router removes it");
        }
        let mut used = self.spool.used_lock();
        *used = used.saturating_sub(self.reserved);
    }
}

/// The bytes of one spool file, for one relay.
#[derive(Clone)]
pub(crate) struct SpoolReader {
    file: Arc<File>,
    len: u64,
}

impl SpoolReader {
    /// The count of bytes.
    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// At most [`READ_CHUNK`] bytes from the offset `at`, on a blocking thread; empty at the end.
    ///
    /// # Errors
    /// The error of the system.
    pub(crate) async fn read_at(&self, at: u64) -> io::Result<Vec<u8>> {
        let left = self.len.saturating_sub(at);
        let count = usize::try_from(left).unwrap_or(usize::MAX).min(READ_CHUNK);
        if count == 0 {
            return Ok(Vec::new());
        }
        let file = Arc::clone(&self.file);
        ferrobase_spawn::spawn_blocking(move || {
            let mut bytes = vec![0_u8; count];
            file.read_exact_at(&mut bytes, at)?;
            Ok(bytes)
        })
        .await
        .map_err(|_| io::Error::other("the read of a spool file stopped"))?
    }
}
