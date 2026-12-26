//! File steps by descriptors, with no follow of a link (plan 9-2, rulings 27, 28 and 38): the walk of a change of owner,
//! the seal and the delete of a build, the cgroup writer and the reap open each component from the descriptor of its
//! parent. Each function is a safe function of `nix` (no `unsafe`).
use std::{
    ffi::{CString, OsStr},
    fs::File,
    io::{self, Read as _, Write as _},
    os::{
        fd::{AsFd, OwnedFd},
        unix::ffi::OsStrExt as _,
    },
    sync::atomic::{AtomicUsize, Ordering},
};

use nix::{
    dir::Dir,
    errno::Errno,
    fcntl::{AtFlags, OFlag, openat},
    sys::stat::{FileStat, Mode, SFlag, fchmod, fstat, fstatat, mkdirat},
    unistd::{Gid, Uid, UnlinkatFlags, fchown, fchownat, unlinkat},
};

/// The kind of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// A directory.
    Dir,
    /// A regular file.
    File,
    /// A symbolic link.
    Link,
    /// A Unix socket.
    Socket,
    /// A FIFO or a device.
    Special,
}

/// The facts of a file that the walks check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts {
    /// The kind.
    pub kind: Kind,
    /// The owner.
    pub uid: u32,
    /// The group.
    pub gid: u32,
    /// The mode bits (`0o7777`).
    pub mode: u32,
    /// The count of hard links.
    pub nlink: u64,
    /// The device and the inode: the identity of the file.
    pub id: (u64, u64),
    /// The size in bytes (`st_size`; 0 when it is below 0).
    pub size: u64,
}

/// A value of a field of `stat` that is narrower or equal on each system (`mode_t`, `nlink_t`).
fn wide_u32<T: Into<u32>>(value: T) -> u32 {
    value.into()
}

/// A value of a field of `stat` that is narrower or equal on each system.
fn wide_u64<T: Into<u64>>(value: T) -> u64 {
    value.into()
}

/// The identity of a file: its device and inode as two `u64` (`dev_t` is signed on macOS).
fn identity(stat: &FileStat) -> (u64, u64) {
    let dev = u64::try_from(i128::from(stat.st_dev)).unwrap_or(u64::MAX);
    (dev, wide_u64(stat.st_ino))
}

/// The facts of a `stat`.
fn facts(stat: &FileStat) -> Facts {
    let format = stat.st_mode & SFlag::S_IFMT.bits();
    let kind = if format == SFlag::S_IFDIR.bits() {
        Kind::Dir
    } else if format == SFlag::S_IFREG.bits() {
        Kind::File
    } else if format == SFlag::S_IFLNK.bits() {
        Kind::Link
    } else if format == SFlag::S_IFSOCK.bits() {
        Kind::Socket
    } else {
        Kind::Special
    };
    Facts {
        kind,
        uid: stat.st_uid,
        gid: stat.st_gid,
        mode: wide_u32(stat.st_mode) & 0o7777,
        nlink: wide_u64(stat.st_nlink),
        id: identity(stat),
        size: u64::try_from(stat.st_size).unwrap_or(0),
    }
}

/// An error of a step: the `errno`, as an `io::Error`.
#[must_use]
pub fn io_error(errno: Errno) -> io::Error {
    io::Error::from(errno)
}

/// The name `name` as a C string, or `InvalidInput` for a name with a NUL or a `/`, or `.` or `..`.
///
/// # Errors
///
/// `InvalidInput`.
pub fn component(name: &OsStr) -> io::Result<CString> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes == b"." || bytes == b".." || bytes.contains(&b'/') {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a name of one component was expected"));
    }
    CString::new(bytes).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a name with a NUL"))
}

/// Opens the directory `name` of `parent` with `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`: a link fails with `ELOOP` (or
/// `ENOTDIR`).
///
/// # Errors
///
/// The error of the system.
pub fn open_dir(parent: impl AsFd, name: &OsStr) -> io::Result<OwnedFd> {
    let name = component(name)?;
    openat(parent, name.as_c_str(), OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC, Mode::empty())
        .map_err(io_error)
}

/// The flags of the open of a directory above the last component of a path in [`open_dir_path`]: on Linux `O_PATH`,
/// so that a directory that the process can only search (`/srv` of 0711) can be passed; else `O_RDONLY`.
#[cfg(target_os = "linux")]
const ABOVE_FLAGS: OFlag = OFlag::O_PATH.union(OFlag::O_DIRECTORY).union(OFlag::O_NOFOLLOW).union(OFlag::O_CLOEXEC);

/// The flags of the open of a directory above the last component of a path on another system.
#[cfg(not(target_os = "linux"))]
const ABOVE_FLAGS: OFlag = OFlag::O_RDONLY.union(OFlag::O_DIRECTORY).union(OFlag::O_NOFOLLOW).union(OFlag::O_CLOEXEC);

/// The flags of the open of the last component of a path in [`open_dir_path`]: a descriptor that reads and changes.
const LAST_FLAGS: OFlag = OFlag::O_RDONLY.union(OFlag::O_DIRECTORY).union(OFlag::O_NOFOLLOW).union(OFlag::O_CLOEXEC);

/// The error of a path with the symbolic link `link` in it: the error names the link.
fn link_in_path(link: &std::path::Path, path: &std::path::Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("{} is a symbolic link; the path {} must have no symbolic link in it", link.display(), path.display()),
    )
}

/// The error of a component `part` of `path` that is not a directory at its open (a link or a file put in its place
/// during the walk, or a file from the start): the error names the component.
fn changed_in_walk(part: &std::path::Path, path: &std::path::Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "{} is not a directory or changed during the walk of {}; a path of directories with no link is needed",
            part.display(),
            path.display()
        ),
    )
}

/// Opens the directory `path` by descriptors: from `/`, each component is opened from the descriptor of its parent
/// with `openat(O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)`, so no component is followed as a link. A component that is a
/// symbolic link gives an error that names it; a component that changes during the walk gives an error that names it
/// too; a relative path and `..` are refused. The caller keeps the descriptor and does not resolve the path again.
///
/// A known limit: on a system other than Linux the helper binds `helper/helper.sock` by the path of the root (there is
/// no `/proc/self/fd` to bind through the descriptor of `helper/`), so that one step resolves the path again.
///
/// # Errors
///
/// `InvalidInput` for a link in the path, a component that changed, a relative path or a `..`; the error of the system.
pub fn open_dir_path(path: &std::path::Path) -> io::Result<OwnedFd> {
    open_path(path, None)
}

/// [`open_dir_path`], which first makes the last component with the mode `mode` when it does not exist (its parent
/// must exist).
///
/// # Errors
///
/// As [`open_dir_path`].
pub fn open_dir_path_made(path: &std::path::Path, mode: u32) -> io::Result<OwnedFd> {
    open_path(path, Some(mode))
}

/// [`open_dir_path`], with the mode of the last component to make when it does not exist.
fn open_path(path: &std::path::Path, make: Option<u32>) -> io::Result<OwnedFd> {
    use std::path::Component;
    let mut parts = Vec::new();
    for part in path.components() {
        match part {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(name) => parts.push(name),
            Component::ParentDir | Component::Prefix(_) => {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("the path {} has a `..`", path.display())));
            }
        }
    }
    // Fix round 1, M5: each walk starts at `/`, never at the current directory.
    if !path.is_absolute() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("the path {} is not absolute", path.display())));
    }
    let start_flags = if parts.is_empty() { LAST_FLAGS } else { ABOVE_FLAGS };
    let mut current = nix::fcntl::open("/", start_flags.difference(OFlag::O_NOFOLLOW), Mode::empty()).map_err(io_error)?;
    let mut walked = std::path::PathBuf::from("/");
    for (index, name) in parts.iter().enumerate() {
        walked.push(name);
        let last = index + 1 == parts.len();
        if let (true, Some(mode)) = (last, make)
            && facts_at(&current, name)?.is_none()
        {
            match mkdir_at(&current, name, mode) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        if facts_at(&current, name)?.is_some_and(|found| found.kind == Kind::Link) {
            return Err(link_in_path(&walked, path));
        }
        let c_name = component(name)?;
        let flags = if last { LAST_FLAGS } else { ABOVE_FLAGS };
        // A link that took the place of the directory after the check above is not followed: ELOOP, ENOTDIR (Linux,
        // O_DIRECTORY with O_NOFOLLOW on a link), or (O_PATH) a descriptor of the link, which the kind check refuses.
        // Each of them names the component (fix round 1, M4).
        let next = openat(&current, c_name.as_c_str(), flags, Mode::empty()).map_err(|errno| match errno {
            Errno::ELOOP => link_in_path(&walked, path),
            Errno::ENOTDIR => changed_in_walk(&walked, path),
            other => io_error(other),
        })?;
        match facts_of(&next)?.kind {
            Kind::Dir => current = next,
            Kind::Link => return Err(link_in_path(&walked, path)),
            _ => return Err(changed_in_walk(&walked, path)),
        }
    }
    Ok(current)
}

/// The facts of the open file `fd`.
///
/// # Errors
///
/// The error of the system.
pub fn facts_of(fd: impl AsFd) -> io::Result<Facts> {
    fstat(fd).map(|stat| facts(&stat)).map_err(io_error)
}

/// The facts of the entry `name` of `dir`, with no follow of a link; `None` when it does not exist.
///
/// # Errors
///
/// The error of the system.
pub fn facts_at(dir: impl AsFd, name: &OsStr) -> io::Result<Option<Facts>> {
    let name = component(name)?;
    match fstatat(dir, name.as_c_str(), AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(facts(&stat))),
        Err(Errno::ENOENT) => Ok(None),
        Err(errno) => Err(io_error(errno)),
    }
}

/// The most names that one read of a directory gives (ruling 36, A8): each directory read of the router and of the
/// helper reads its names in batches of at most this count, so a directory with very many entries takes no more memory
/// than one batch for each open level of a walk.
pub const LIST_BATCH: usize = 1024;

/// The counts of the directory reads of a step (a test seam of A8, ruling 36): the largest count of names that one read
/// gave, and the sum of the names of all reads. A test owns the value and gives it to the step under test; production
/// gives none. It is no process-wide state.
#[derive(Debug, Default)]
pub struct ReadStats {
    largest: AtomicUsize,
    names: AtomicUsize,
}

impl ReadStats {
    /// Records one read of `count` names.
    fn add(&self, count: usize) {
        self.largest.fetch_max(count, Ordering::Relaxed);
        self.names.fetch_add(count, Ordering::Relaxed);
    }

    /// The largest count of names that one read gave.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn max_read_seen(&self) -> usize {
        self.largest.load(Ordering::Relaxed)
    }

    /// The sum of the names of all reads.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn names_seen(&self) -> usize {
        self.names.load(Ordering::Relaxed)
    }
}

/// Runs `each` on each name of the directory `dir` (not `.` and `..`), read in [`Batches`] of at most [`LIST_BATCH`]
/// names; the first error of `each` stops the read.
///
/// # Errors
///
/// The error of the system, or the first error of `each`.
pub fn for_each_name<E: From<io::Error>>(
    dir: &OwnedFd,
    stats: Option<&ReadStats>,
    mut each: impl FnMut(CString) -> Result<(), E>,
) -> Result<(), E> {
    let mut batches = Batches::open(dir, stats)?;
    loop {
        let batch = batches.next_batch()?;
        if batch.is_empty() {
            return Ok(());
        }
        for name in batch {
            each(name)?;
        }
    }
}

/// Records one read of `count` names in `stats`, when there is one.
fn record(stats: Option<&ReadStats>, count: usize) {
    if let Some(stats) = stats {
        stats.add(count);
    }
}

/// The names of one directory in batches of at most [`LIST_BATCH`] (ruling 36): one stream of the directory stays open,
/// so each batch gives the names after those of the batch before it (a read again from the start, as
/// [`names_first`] does, would give the first names each time). A name that a process adds or removes during the
/// reads may come or not (POSIX `readdir`); each other name comes once.
pub struct Batches<'s> {
    entries: nix::dir::OwningIter,
    stats: Option<&'s ReadStats>,
}

impl std::fmt::Debug for Batches<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Batches").finish_non_exhaustive()
    }
}

impl<'s> Batches<'s> {
    /// The batches of the open directory `dir`. The stream is a new open of `.` of `dir`: a duplicate of `dir` would
    /// share the offset of `dir`, so another read of `dir` would move this stream (and this stream would move it).
    ///
    /// # Errors
    ///
    /// The error of the system.
    pub fn open(dir: &OwnedFd, stats: Option<&'s ReadStats>) -> io::Result<Batches<'s>> {
        let own = openat(dir, c".", OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC, Mode::empty()).map_err(io_error)?;
        Ok(Batches { entries: Dir::from_fd(own).map_err(io_error)?.into_iter(), stats })
    }

    /// The next batch: at most [`LIST_BATCH`] names (not `.` and `..`); an empty batch at the end.
    ///
    /// # Errors
    ///
    /// The error of the system.
    pub fn next_batch(&mut self) -> io::Result<Vec<CString>> {
        self.next_at_most(LIST_BATCH)
    }

    /// The next batch of at most `most` names (and never more than [`LIST_BATCH`]); an empty batch at the end.
    ///
    /// # Errors
    ///
    /// The error of the system.
    pub fn next_at_most(&mut self, most: usize) -> io::Result<Vec<CString>> {
        let most = most.min(LIST_BATCH);
        let mut out = Vec::new();
        // The count is checked before the next entry is read, so the stream keeps each entry after the batch.
        while out.len() < most {
            let Some(entry) = self.entries.next() else { break };
            let entry = entry.map_err(io_error)?;
            let name = entry.file_name();
            if name.to_bytes() != b"." && name.to_bytes() != b".." {
                out.push(name.to_owned());
            }
        }
        record(self.stats, out.len());
        Ok(out)
    }
}

/// The first names (at most `most`) of the entries of the directory `fd` (not `.` and `..`): the read stops there, so a
/// directory with very many entries takes no more memory than `most` names (A8).
///
/// # Errors
///
/// The error of the system.
pub fn names_first(fd: &OwnedFd, most: usize) -> io::Result<Vec<CString>> {
    let mut dir = Dir::from_fd(fd.try_clone()?).map_err(io_error)?;
    let mut out = Vec::new();
    for entry in dir.iter() {
        if out.len() >= most {
            break;
        }
        let entry = entry.map_err(io_error)?;
        let name = entry.file_name();
        if name.to_bytes() != b"." && name.to_bytes() != b".." {
            out.push(name.to_owned());
        }
    }
    Ok(out)
}

/// The most names that [`remove_tree`] reads from one directory at a time (A8): a tree that a job wrote can have a
/// directory with very many entries, and the remove runs as root.
pub const REMOVE_BATCH: usize = LIST_BATCH;

/// The text of a C string name, for a plan or a log line.
#[must_use]
pub fn text_of(name: &CString) -> String {
    String::from_utf8_lossy(name.to_bytes()).into_owned()
}

/// The name of a C string as an `OsStr`.
#[must_use]
pub fn os(name: &CString) -> &OsStr {
    OsStr::from_bytes(name.to_bytes())
}

/// Changes the owner of the open file `fd` (a directory of the walk).
///
/// # Errors
///
/// The error of the system.
pub fn chown_fd(fd: impl AsFd, uid: u32, gid: u32) -> io::Result<()> {
    fchown(fd, Some(Uid::from_raw(uid)), Some(Gid::from_raw(gid))).map_err(io_error)
}

/// The flags of [`open_entry`] on Linux: `O_PATH` opens no file (a FIFO or a device is not opened), and with
/// `O_NOFOLLOW` a link gives a descriptor of the link itself.
#[cfg(target_os = "linux")]
const ENTRY_FLAGS: OFlag = OFlag::O_PATH.union(OFlag::O_NOFOLLOW).union(OFlag::O_CLOEXEC);

/// The flags of [`open_entry`] on another system: a link fails with `ELOOP`, and a FIFO does not wait for a writer.
#[cfg(not(target_os = "linux"))]
const ENTRY_FLAGS: OFlag = OFlag::O_RDONLY.union(OFlag::O_NOFOLLOW).union(OFlag::O_NONBLOCK).union(OFlag::O_CLOEXEC);

/// Opens the entry `name` of `dir` (a file or, on Linux, a link) with no follow of a link, for a check of its facts
/// and a change of its owner through the descriptor ([`chown_entry`]).
///
/// # Errors
///
/// The error of the system (`ELOOP` for a link on a system other than Linux).
pub fn open_entry(dir: impl AsFd, name: &OsStr) -> io::Result<OwnedFd> {
    let name = component(name)?;
    openat(dir, name.as_c_str(), ENTRY_FLAGS, Mode::empty()).map_err(io_error)
}

/// Changes the owner of the entry that [`open_entry`] opened: on Linux `fchownat(fd, "", AT_EMPTY_PATH)` (an `O_PATH`
/// descriptor, also of a link, whose own owner changes), else `fchown`.
///
/// # Errors
///
/// The error of the system.
pub fn chown_entry(fd: &OwnedFd, uid: u32, gid: u32) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        fchownat(fd, c"", Some(Uid::from_raw(uid)), Some(Gid::from_raw(gid)), AtFlags::AT_EMPTY_PATH).map_err(io_error)
    }
    #[cfg(not(target_os = "linux"))]
    {
        chown_fd(fd, uid, gid)
    }
}

/// Changes the owner of the entry `name` of `dir` with no follow of a link (a file or a link of the walk).
///
/// # Errors
///
/// The error of the system.
pub fn chown_at(dir: impl AsFd, name: &OsStr, uid: u32, gid: u32) -> io::Result<()> {
    let name = component(name)?;
    fchownat(dir, name.as_c_str(), Some(Uid::from_raw(uid)), Some(Gid::from_raw(gid)), AtFlags::AT_SYMLINK_NOFOLLOW).map_err(io_error)
}

/// Sets the mode of the open file `fd`.
///
/// # Errors
///
/// The error of the system.
pub fn chmod_fd(fd: impl AsFd, mode: u32) -> io::Result<()> {
    fchmod(fd, mode_of(mode)?).map_err(io_error)
}

/// The `Mode` of the mode bits `mode` (`mode_t` is `u16` on macOS).
pub(crate) fn mode_of(mode: u32) -> io::Result<Mode> {
    narrow(mode).and_then(Mode::from_bits).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "a mode of 12 bits was expected"))
}

/// `value` as the type `T` of a field of the system, when it fits.
fn narrow<T: TryFrom<u32>>(value: u32) -> Option<T> {
    T::try_from(value).ok()
}

/// Makes the directory `name` in `dir` with the mode `mode` (less the umask; the caller sets the mode again).
///
/// # Errors
///
/// The error of the system; `AlreadyExists` when it exists.
pub fn mkdir_at(dir: impl AsFd, name: &OsStr, mode: u32) -> io::Result<()> {
    let name = component(name)?;
    mkdirat(dir, name.as_c_str(), mode_of(mode)?).map_err(io_error)
}

/// Opens the regular file `name` of `dir` for a read with `O_NOFOLLOW`, and reads at most `limit` bytes; `Ok(None)`
/// when the file holds more.
///
/// # Errors
///
/// The error of the system; `InvalidData` when it is not a regular file.
pub fn read_at(dir: impl AsFd, name: &OsStr, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let name = component(name)?;
    let fd = openat(dir, name.as_c_str(), OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK, Mode::empty())
        .map_err(io_error)?;
    if facts_of(&fd)?.kind != Kind::File {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a regular file"));
    }
    let mut bytes = Vec::new();
    File::from(fd).take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    Ok((u64::try_from(bytes.len()).unwrap_or(u64::MAX) <= limit).then_some(bytes))
}

/// The SHA-256 of the bytes of the open file `fd` from its start, which must hold exactly `size` bytes.
///
/// # Errors
///
/// The error of the system; `InvalidData` when the file gives more or fewer bytes than `size`.
pub fn sha256_exact(fd: OwnedFd, size: u64) -> io::Result<[u8; 32]> {
    use sha2::{Digest as _, Sha256};
    // One byte more than `size` is read at most: a process that still appends cannot keep the read going.
    let mut file = File::from(fd).take(size.saturating_add(1));
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut read_total = 0_u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        read_total = read_total.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
        hasher.update(buffer.get(..read).unwrap_or_default());
    }
    if read_total != size {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "the file changed its size"));
    }
    Ok(hasher.finalize().into())
}

/// The flags of [`write_at`]: `O_WRONLY | O_NOFOLLOW` (ruling 38). A build with `test-support` adds
/// `O_CREAT | O_TRUNC`, so that a test can use a plain directory as a cgroup; the files of a real cgroup exist.
#[cfg(not(feature = "test-support"))]
const WRITE_FLAGS: OFlag = OFlag::O_WRONLY.union(OFlag::O_NOFOLLOW).union(OFlag::O_CLOEXEC);

/// The flags of [`write_at`] in a build with `test-support`.
#[cfg(feature = "test-support")]
const WRITE_FLAGS: OFlag = OFlag::O_WRONLY.union(OFlag::O_NOFOLLOW).union(OFlag::O_CLOEXEC).union(OFlag::O_CREAT).union(OFlag::O_TRUNC);

/// Opens the file `name` of `dir` for a write with `WRITE_FLAGS` and writes `text`.
///
/// # Errors
///
/// The error of the system.
pub fn write_at(dir: impl AsFd, name: &OsStr, text: &str) -> io::Result<()> {
    let name = component(name)?;
    let flags = WRITE_FLAGS;
    let fd = openat(dir, name.as_c_str(), flags, Mode::from_bits_truncate(0o600)).map_err(io_error)?;
    File::from(fd).write_all(text.as_bytes())
}

/// Removes the entry `name` of `dir` that is not a directory, with no follow of a link; an absent one is no error.
///
/// # Errors
///
/// The error of the system.
pub fn unlink_at(dir: impl AsFd, name: &OsStr) -> io::Result<()> {
    let name = component(name)?;
    match unlinkat(dir, name.as_c_str(), UnlinkatFlags::NoRemoveDir) {
        Ok(()) | Err(Errno::ENOENT) => Ok(()),
        Err(errno) => Err(io_error(errno)),
    }
}

/// Removes the entry `name` of `dir`: a directory with each entry below it, by descriptors, with no follow of a link.
/// A directory that the process can change gets the mode 0700 first (a sealed build is read-only).
///
/// # Errors
///
/// The error of the system.
pub fn remove_tree(dir: &OwnedFd, name: &OsStr) -> io::Result<()> {
    remove_tree_depth(dir, name, 0, &mut 0)
}

/// [`remove_tree`] that gives the count of names of the largest batch that it read (a test seam of A8).
///
/// # Errors
///
/// As [`remove_tree`].
#[cfg(feature = "test-support")]
pub fn remove_tree_largest_batch(dir: &OwnedFd, name: &OsStr) -> io::Result<usize> {
    let mut largest = 0;
    remove_tree_depth(dir, name, 0, &mut largest)?;
    Ok(largest)
}

/// The deepest directory that a walk enters below its start.
pub const MAX_DEPTH: usize = 128;

/// [`remove_tree`] at the depth `depth`; `largest` gets the count of names of the largest batch read.
fn remove_tree_depth(dir: &OwnedFd, name: &OsStr, depth: usize, largest: &mut usize) -> io::Result<()> {
    let Some(found) = facts_at(dir, name)? else { return Ok(()) };
    let c_name = component(name)?;
    if found.kind != Kind::Dir {
        return match unlinkat(dir, c_name.as_c_str(), UnlinkatFlags::NoRemoveDir) {
            Ok(()) | Err(Errno::ENOENT) => Ok(()),
            Err(errno) => Err(io_error(errno)),
        };
    }
    if depth >= MAX_DEPTH {
        return Err(io::Error::other("the tree is deeper than the walk goes"));
    }
    // A8: the entries go in batches of at most `REMOVE_BATCH` names. Each batch reads the directory again from its start
    // through a new descriptor (a read of a directory whose entries go has no fixed order), and that descriptor must be
    // the directory that was checked first.
    loop {
        let child = open_dir(dir, name)?;
        if facts_of(&child)?.id != found.id {
            return Err(io::Error::other("the directory changed during its remove"));
        }
        // A read-only directory of the process's own uid cannot lose its entries; root needs no write bit.
        let _ = chmod_fd(&child, 0o700);
        let batch = names_first(&child, REMOVE_BATCH)?;
        if batch.is_empty() {
            break;
        }
        *largest = (*largest).max(batch.len());
        for entry in batch {
            remove_tree_depth(&child, os(&entry), depth + 1, largest)?;
        }
    }
    match unlinkat(dir, c_name.as_c_str(), UnlinkatFlags::RemoveDir) {
        Ok(()) | Err(Errno::ENOENT) => Ok(()),
        Err(errno) => Err(io_error(errno)),
    }
}
