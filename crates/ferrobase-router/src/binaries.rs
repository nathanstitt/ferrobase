//! The binaries of `<root>/bin/` (plan 9-3, rulings 29 and 32; checklist 14): the `ferrobase` binaries of a rollout,
//! each with the name `ferrobase-<64 lower hex of its SHA-256>`.
//!
//! The process that starts a child (the root helper, or the router in `Direct` mode) checks a binary of `bin/` at each
//! spawn, by descriptor: `bin/` is opened from the descriptor of the root with no follow of a link, and must be a
//! directory of the owner (root, or the own uid) that group and others cannot write; the file is opened from `bin/`
//! with `O_NOFOLLOW`, and its `fstat` must give a regular file of the owner, with no group or other write bit, no
//! set-user-id or set-group-id bit, one link, on a mount with no `noexec`. The SHA-256 of the bytes that are read from
//! that descriptor must be the hex of the name. A table `hash → (dev, ino, size, mtime, ctime)` keeps the verdict of
//! the hash of each file, good or bad, so a file that does not change is hashed once; a file with other facts is
//! hashed again. On Linux the child is started from the same open file (`/proc/self/fd/<n>`), so no name is looked up
//! again between the check and the `exec`. macOS (development only) cannot `exec` an open file: there the child is
//! started by the path of the binary, and the owner of `bin/` can swap the file between the check and the `exec`.
//!
//! The trust model on Linux: the check binds the inode, not the bytes, and only the owner of `bin/` (root in `Helper`
//! mode) can change a binary. Two gaps stay, and only that owner can use them. A process that opened the file for writing before
//! a `chown` or `chmod`, and that closes that descriptor between the hash and the `exec`, can change the bytes (a write
//! descriptor that stays open makes the `exec` fail with `ETXTBSY`). And a write of the same size in the same tick of
//! the file system clock keeps the stamp (kernels before 6.13 have coarse timestamps), so the cached verdict stays.
//! To close both, a later version can copy the bytes into a `memfd`, seal it with `F_SEAL_WRITE`, hash that copy and
//! start the child from it.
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

/// The facts of a file that was hashed: when they are the same at the next check, its bytes are not hashed again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

/// The checks of the binaries of `bin/`, with the table of the verdicts of their hashes.
#[derive(Debug, Default)]
pub struct Binaries {
    /// The stamp of each file that was hashed, and true when its bytes were the hash of its name.
    hashed: Mutex<HashMap<BinaryHash, (Stamp, bool)>>,
    /// The count of the hashes of files (a seam of the unit tests).
    #[cfg(test)]
    hashes: std::sync::atomic::AtomicUsize,
    /// When true, each file is on a `noexec` mount (a seam of the unit tests).
    #[cfg(test)]
    all_no_exec: std::sync::atomic::AtomicBool,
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
    /// [`MAX_BINARIES`], in the order of the directory (the read stops at that bound). A name of another form is not
    /// listed.
    ///
    /// # Errors
    ///
    /// `bad_path` when `bin/` is not a directory of the owner that group and others cannot write; `io` for an error of
    /// the system.
    pub fn list(&self, root: &OwnedFd, owner: u32) -> Result<Vec<BinaryHash>, PrivError> {
        let dir = open_bin(root, owner)?;
        let mut names = Vec::new();
        let walked = fsat::for_each_name(&dir, None, |name| -> Result<(), ListError> {
            let Some(hash) = std::str::from_utf8(name.to_bytes()).ok().and_then(BinaryHash::of_file_name) else { return Ok(()) };
            match self.check_in(&dir, &hash, owner) {
                Ok(_file) => names.push(hash),
                // A binary that fails its check is not listed; the list goes on.
                Err(PrivError::Code(Code::BadPath)) => {}
                Err(error) => return Err(ListError::Priv(error)),
            }
            // The read of the directory stops at the bound of the list.
            if names.len() >= MAX_BINARIES {
                return Err(ListError::Full);
            }
            Ok(())
        });
        match walked {
            Ok(()) | Err(ListError::Full) => Ok(names),
            Err(ListError::Priv(error)) => Err(error),
            Err(ListError::Io(error)) => Err(PrivError::io("read the names of bin/", &error)),
        }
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
        // M-4: a set-user-id or set-group-id file would run each child with the ids of its owner.
        let good =
            facts.kind == fsat::Kind::File && facts.uid == owner && facts.mode & 0o022 == 0 && facts.mode & 0o6000 == 0 && facts.nlink == 1;
        if !good || facts.id != before.id || self.no_exec(&file)? {
            self.forget(hash);
            return Err(bad_path());
        }
        // The verdict of an earlier hash of the same file stays while its facts do not change (M-3: a bad file that a
        // list sees again and again is hashed once).
        let known = self.hashed.lock().unwrap_or_else(PoisonError::into_inner).get(hash).copied();
        match known {
            Some((known, true)) if known == stamp => return Ok(file),
            Some((known, false)) if known == stamp => return Err(bad_path()),
            _ => {}
        }
        #[cfg(test)]
        self.hashes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let copy = file.try_clone().map_err(|error| PrivError::io("copy the descriptor of a binary", &error))?;
        let sha256 = match fsat::sha256_exact(copy, stamp.size) {
            Ok(sha256) => sha256,
            // The file changed during the read: no verdict.
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                self.forget(hash);
                return Err(bad_path());
            }
            Err(error) => return Err(PrivError::io("read a binary", &error)),
        };
        let passed = sha256 == hash.bytes();
        self.hashed.lock().unwrap_or_else(PoisonError::into_inner).insert(hash.clone(), (stamp, passed));
        if passed { Ok(file) } else { Err(bad_path()) }
    }

    /// The file of `hash` failed a check of its facts: its next check hashes it again.
    fn forget(&self, hash: &BinaryHash) {
        self.hashed.lock().unwrap_or_else(PoisonError::into_inner).remove(hash);
    }

    /// True when the file `file` is on a mount with `noexec`.
    fn no_exec(&self, file: &OwnedFd) -> Result<bool, PrivError> {
        #[cfg(test)]
        if self.all_no_exec.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(true);
        }
        no_exec(file)
    }
}

/// The error of the read of the names of `bin/`.
enum ListError {
    /// A check failed with an error of the system.
    Priv(PrivError),
    /// The read of the names failed.
    Io(std::io::Error),
    /// The list has [`MAX_BINARIES`] names: the read stops.
    Full,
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

#[cfg(test)]
mod tests {
    use std::{os::unix::fs::PermissionsExt as _, path::Path, sync::atomic::Ordering};

    use super::{Binaries, BinaryHash};
    use crate::privileged::{Code, PrivError};

    /// A root with `bin/` (mode 0755), and the open root.
    fn root_with_bin() -> (tempfile::TempDir, std::os::fd::OwnedFd) {
        let root = crate::private_temp::private_tempdir("binaries-").unwrap();
        std::fs::create_dir(root.path().join("bin")).unwrap();
        std::fs::set_permissions(root.path().join("bin"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let fd = crate::fsat::open_dir_path(root.path()).unwrap();
        (root, fd)
    }

    /// Writes `body` into `bin/` of `root` with the name of `hash` (or of its own hash) and the mode 0755.
    fn put(root: &Path, body: &str, hash: Option<&BinaryHash>) -> BinaryHash {
        let stage = root.join("stage");
        std::fs::write(&stage, body).unwrap();
        let hash = hash.cloned().unwrap_or_else(|| BinaryHash::parse(&crate::privileged::sha256_file(&stage).unwrap()).unwrap());
        let path = root.join("bin").join(hash.file_name());
        std::fs::rename(&stage, &path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        hash
    }

    /// The own uid: the owner of the files of the test.
    fn own() -> u32 {
        nix::unistd::geteuid().as_raw()
    }

    /// M-3: a file whose bytes are not the hash of its name is hashed once while it does not change; a change hashes
    /// it again. The twin: a good file is listed, and is hashed once too.
    #[test]
    fn an_unchanged_bad_file_is_hashed_once() {
        let (root, fd) = root_with_bin();
        let wrong = BinaryHash::parse(&"ab".repeat(32)).unwrap();
        put(root.path(), "echo bad", Some(&wrong));
        let good = put(root.path(), "echo good", None);
        let binaries = Binaries::new();
        for _ in 0..3 {
            assert_eq!(binaries.list(&fd, own()).unwrap(), vec![good.clone()], "only the good file is listed");
        }
        assert_eq!(binaries.hashes.load(Ordering::Relaxed), 2, "each file was hashed once");
        put(root.path(), "echo other bad bytes", Some(&wrong));
        assert_eq!(binaries.list(&fd, own()).unwrap(), vec![good], "the changed file is still bad");
        assert_eq!(binaries.hashes.load(Ordering::Relaxed), 3, "the changed file was hashed again");
    }

    /// M-9: a file on a `noexec` mount is `bad_path`; the twin on a mount with no `noexec` passes.
    #[test]
    fn a_file_on_a_noexec_mount_is_refused() {
        let (root, fd) = root_with_bin();
        let good = put(root.path(), "echo good", None);
        let binaries = Binaries::new();
        binaries.all_no_exec.store(true, Ordering::Relaxed);
        assert!(matches!(binaries.check(&fd, &good, own()), Err(PrivError::Code(Code::BadPath))), "a noexec mount");
        binaries.all_no_exec.store(false, Ordering::Relaxed);
        assert!(binaries.check(&fd, &good, own()).is_ok(), "the twin: no noexec");
    }
}
