//! The binaries of `<root>/bin/` (plan 9-3, rulings 29 and 32; checklist 14): the `ferrobase` binaries of a rollout,
//! each with the name `ferrobase-<64 lower hex of its SHA-256>`.
//!
//! The process that starts a child (the root helper, or the router in `Direct` mode) checks a binary of `bin/` at each
//! spawn, by descriptor: `bin/` is opened from the descriptor of the root with no follow of a link, and must be a
//! directory of the owner (root, or the own uid) that group and others cannot write; the file is opened from `bin/`
//! with `O_NOFOLLOW`, and its `fstat` must give a regular file of the owner, with no group or other write bit, one
//! link, on a mount with no `noexec`. The SHA-256 of the bytes that are read from that descriptor must be the hex of
//! the name. A table `hash → (dev, ino, size, mtime, ctime)` keeps the files that passed, so each file is hashed once;
//! a file with other facts is hashed again. The child is started from the same open file (`/proc/self/fd/<n>`), so no
//! name is looked up again between the check and the `exec`.
use std::{
    collections::HashMap,
    ffi::OsStr,
    fmt,
    os::fd::OwnedFd,
    sync::{Mutex, PoisonError},
};

use nix::{
    errno::Errno,
    fcntl::{OFlag, openat},
    sys::stat::{FileStat, Mode, fstat},
};
use serde::{Deserialize, Serialize};

use crate::{
    fsat,
    privileged::{Code, PrivError},
};

/// The directory of the binaries below the root.
pub const BIN_DIR: &str = "bin";

/// The prefix of the name of each binary of `bin/`.
pub const BINARY_PREFIX: &str = "ferrobase-";

/// The most binaries that a list gives (ruling 32).
pub const MAX_BINARIES: usize = 64;

/// The name of a binary of `bin/`: the SHA-256 of its bytes in lower hex (64 of `0-9` and `a-f`).
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BinaryHash(String);

impl BinaryHash {
    /// The hash of the text `text`, or `None` when it is not 64 of `0-9` and `a-f`.
    #[must_use]
    pub fn parse(text: &str) -> Option<BinaryHash> {
        crate::store::is_binary_name(text).then(|| BinaryHash(text.to_string()))
    }

    /// The hash of the 32 bytes `bytes`.
    #[must_use]
    pub fn of_bytes(bytes: &[u8; 32]) -> BinaryHash {
        BinaryHash(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
    }

    /// The hash in lower hex.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The 32 bytes of the hash.
    #[must_use]
    pub fn bytes(&self) -> [u8; 32] {
        crate::place::binary_key(&self.0).unwrap_or([0; 32])
    }

    /// The file name in `bin/`: `ferrobase-<hex>`.
    #[must_use]
    pub fn file_name(&self) -> String {
        format!("{BINARY_PREFIX}{}", self.0)
    }

    /// The hash of the file name `name` of `bin/`, or `None` for a name of another form.
    #[must_use]
    pub fn of_file_name(name: &str) -> Option<BinaryHash> {
        name.strip_prefix(BINARY_PREFIX).and_then(BinaryHash::parse)
    }
}

impl fmt::Debug for BinaryHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for BinaryHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for BinaryHash {
    type Error = String;

    fn try_from(text: String) -> Result<BinaryHash, String> {
        BinaryHash::parse(&text).ok_or_else(|| "a binary is 64 of 0-9 and a-f".to_string())
    }
}

impl From<BinaryHash> for String {
    fn from(hash: BinaryHash) -> String {
        hash.0
    }
}

/// The facts of a file that passed its check: when they are the same at the next check, its bytes are not hashed
/// again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

/// The checks of the binaries of `bin/`, with the table of the files that passed.
#[derive(Debug, Default)]
pub struct Binaries {
    passed: Mutex<HashMap<BinaryHash, Stamp>>,
}

impl Binaries {
    /// A table with no file.
    #[must_use]
    pub fn new() -> Binaries {
        Binaries::default()
    }

    /// Checks the binary `hash` of `bin/` of the root `root` for the owner `owner` (checklist 14), and gives the open
    /// file (close-on-exec) that passed: the child must start from it.
    ///
    /// # Errors
    ///
    /// `bad_path` for each failed check (also an absent file); `io` for an error of the system.
    pub fn check(&self, root: &OwnedFd, hash: &BinaryHash, owner: u32) -> Result<OwnedFd, PrivError> {
        let dir = open_bin(root, owner)?;
        self.check_in(&dir, hash, owner)
    }

    /// The binaries of `bin/` of the root `root` that pass [`Binaries::check`] for the owner `owner`: at most
    /// [`MAX_BINARIES`], in the order of the directory. A name of another form is not listed.
    ///
    /// # Errors
    ///
    /// `bad_path` when `bin/` is not a directory of the owner that group and others cannot write; `io` for an error of
    /// the system.
    pub fn list(&self, root: &OwnedFd, owner: u32) -> Result<Vec<BinaryHash>, PrivError> {
        let dir = open_bin(root, owner)?;
        let mut names = Vec::new();
        fsat::for_each_name(&dir, None, |name| -> Result<(), ListError> {
            if names.len() >= MAX_BINARIES {
                return Ok(());
            }
            let Some(hash) = std::str::from_utf8(name.to_bytes()).ok().and_then(BinaryHash::of_file_name) else { return Ok(()) };
            match self.check_in(&dir, &hash, owner) {
                Ok(_file) => names.push(hash),
                // A binary that fails its check is not listed; the list goes on.
                Err(PrivError::Code(Code::BadPath)) => {}
                Err(error) => return Err(ListError::Priv(error)),
            }
            Ok(())
        })
        .map_err(|error| match error {
            ListError::Priv(error) => error,
            ListError::Io(error) => PrivError::io("read the names of bin/", &error),
        })?;
        Ok(names)
    }

    /// The check of the binary `hash` of the open `bin/` directory `dir`.
    fn check_in(&self, dir: &OwnedFd, hash: &BinaryHash, owner: u32) -> Result<OwnedFd, PrivError> {
        let name = hash.file_name();
        let name = OsStr::new(&name);
        // The entry is checked before the open, so that no link, directory or device is opened.
        let before = match fsat::facts_at(dir, name) {
            Ok(Some(facts)) => facts,
            Ok(None) => return Err(bad_path()),
            Err(error) => return Err(PrivError::io("read the facts of a binary", &error)),
        };
        if before.kind != fsat::Kind::File {
            return Err(bad_path());
        }
        let component = fsat::component(name).map_err(|error| PrivError::io("name a binary", &error))?;
        let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK;
        let file = match openat(dir, component.as_c_str(), flags, Mode::empty()) {
            Ok(file) => file,
            Err(Errno::ENOENT | Errno::ELOOP | Errno::ENOTDIR | Errno::ENXIO) => return Err(bad_path()),
            Err(errno) => return Err(PrivError::io("open a binary", &fsat::io_error(errno))),
        };
        let stat = fstat(&file).map_err(|errno| PrivError::io("read the facts of a binary", &fsat::io_error(errno)))?;
        let facts = fsat::facts_of(&file).map_err(|error| PrivError::io("read the facts of a binary", &error))?;
        let stamp = Stamp::of(&stat, &facts);
        let good = facts.kind == fsat::Kind::File && facts.uid == owner && facts.mode & 0o022 == 0 && facts.nlink == 1;
        if !good || facts.id != before.id || no_exec(&file)? {
            self.forget(hash);
            return Err(bad_path());
        }
        if self.passed.lock().unwrap_or_else(PoisonError::into_inner).get(hash) == Some(&stamp) {
            return Ok(file);
        }
        let copy = file.try_clone().map_err(|error| PrivError::io("copy the descriptor of a binary", &error))?;
        let sha256 = match fsat::sha256_exact(copy, stamp.size) {
            Ok(sha256) => sha256,
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                self.forget(hash);
                return Err(bad_path());
            }
            Err(error) => return Err(PrivError::io("read a binary", &error)),
        };
        if sha256 != hash.bytes() {
            self.forget(hash);
            return Err(bad_path());
        }
        self.passed.lock().unwrap_or_else(PoisonError::into_inner).insert(hash.clone(), stamp);
        Ok(file)
    }

    /// The file of `hash` failed: its next check hashes it again.
    fn forget(&self, hash: &BinaryHash) {
        self.passed.lock().unwrap_or_else(PoisonError::into_inner).remove(hash);
    }
}

/// The error of the read of the names of `bin/`.
enum ListError {
    /// A check failed with an error of the system.
    Priv(PrivError),
    /// The read of the names failed.
    Io(std::io::Error),
}

impl From<std::io::Error> for ListError {
    fn from(error: std::io::Error) -> ListError {
        ListError::Io(error)
    }
}

impl Stamp {
    /// The stamp of the `fstat` `stat` of a file with the facts `facts`.
    fn of(stat: &FileStat, facts: &fsat::Facts) -> Stamp {
        Stamp {
            dev: facts.id.0,
            ino: facts.id.1,
            size: facts.size,
            mtime: (wide_i64(stat.st_mtime), wide_i64(stat.st_mtime_nsec)),
            ctime: (wide_i64(stat.st_ctime), wide_i64(stat.st_ctime_nsec)),
        }
    }
}

/// A time field of `stat` that is narrower or equal on each system (`time_t`, `c_long`).
fn wide_i64<T: Into<i64>>(value: T) -> i64 {
    value.into()
}

/// The refusal of a binary or of `bin/`.
fn bad_path() -> PrivError {
    PrivError::Code(Code::BadPath)
}

/// Opens `bin/` of the root `root` with no follow of a link: it must be a directory of `owner` that group and others
/// cannot write.
fn open_bin(root: &OwnedFd, owner: u32) -> Result<OwnedFd, PrivError> {
    let refused = [Errno::ENOENT, Errno::ELOOP, Errno::ENOTDIR].map(|errno| errno as i32);
    let dir = match fsat::open_dir(root, OsStr::new(BIN_DIR)) {
        Ok(dir) => dir,
        Err(error) if error.raw_os_error().is_some_and(|code| refused.contains(&code)) => return Err(bad_path()),
        Err(error) => return Err(PrivError::io("open bin/", &error)),
    };
    let facts = fsat::facts_of(&dir).map_err(|error| PrivError::io("read the facts of bin/", &error))?;
    if facts.kind != fsat::Kind::Dir || facts.uid != owner || facts.mode & 0o022 != 0 {
        return Err(bad_path());
    }
    Ok(dir)
}

/// True when the file `file` is on a mount with `noexec`.
fn no_exec(file: &OwnedFd) -> Result<bool, PrivError> {
    #[cfg(target_os = "linux")]
    {
        let flags =
            nix::sys::statvfs::fstatvfs(file).map_err(|errno| PrivError::io("read the mount of a binary", &fsat::io_error(errno)))?.flags();
        Ok(flags.contains(nix::sys::statvfs::FsFlags::ST_NOEXEC))
    }
    #[cfg(not(target_os = "linux"))]
    {
        // The helper runs on Linux only; a test on another system has no `noexec` mount.
        let _ = file;
        Ok(false)
    }
}
