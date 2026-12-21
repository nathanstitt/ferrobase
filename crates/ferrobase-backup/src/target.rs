//! The places of sets (ruling 8 of the plan): the [`Target`] trait and the local target.
//!
//! The local target keeps the sets below `sets/<id>/` and the pool below `blobs/sha256/<2>/<2>/<hash>` of its root. Each
//! name that reaches a path passes its form check first (a [`SetId`], a set file name, a 64-hex hash), so no path leaves the
//! root. A file is written to `work/`, synced, renamed to its place, and its directory is synced.

use crate::BackupError;
use crate::copy::{Pacer, copy_database};
use crate::manifest::{Kind, MANIFEST_MAX_BYTES, Manifest, PartEntry, SetId, is_lower_hex, is_owner_id, part_name_is_valid, seal_text};
use crate::writer::{SetReport, WorkFiles, checked_manifest_bytes};
use data_encoding::HEXLOWER;
use ferrobase_data::files::LocalBlobs;
use nix::errno::Errno;
use nix::fcntl::OFlag;
use sha2::{Digest as _, Sha256};
use std::collections::BTreeSet;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// The most pool hashes of one page.
pub const POOL_PAGE_MAX: usize = 1_000;
/// The most bytes of a seal.
const SEAL_MAX_BYTES: u64 = 256;
/// The most bytes of a stored manifest: the manifest and the overhead of the encrypted format.
const MANIFEST_STORED_MAX: u64 = MANIFEST_MAX_BYTES as u64 + 1024;
/// The bytes of one read or write of a copy.
const COPY_CHUNK: usize = 64 * 1024;

/// Makes `owner` (a backup owner id, 32 lower-case hex characters) the owner of the target when it has none, and refuses a
/// target that another deployment owns. A target belongs to ONE deployment: every write of a set and every prune calls
/// this first, so a second deployment cannot add to it or prune it. The owner is the backup owner id of the database
/// (`_meta('backup_owner_id')`), not its database id: a data step, an unclean stop and `ferrobase data new-id` replace
/// the database id and keep the backup owner id, so the deployment keeps its targets. A restore gives the restored
/// database a new backup owner id, so the old targets refuse it.
///
/// # Errors
/// `OtherOwner` for another owner; `OtherKey` when the owner record of an encrypted target was sealed with another backup
/// key; another fault when the owner cannot be read; `BadName` for an owner that is not 32 lower-case hex characters.
pub async fn claim_owner(target: &dyn Target, owner: &str) -> Result<(), BackupError> {
    if !is_owner_id(owner) {
        return Err(BackupError::BadName);
    }
    let mut recorded = read_owner(target).await?;
    if recorded.is_none() {
        // The first use: record the owner, and read it back, so that a second deployment that raced for the claim sees
        // who won. (The writers of one deployment run one at a time; this guards the case of two deployments on one
        // target.)
        target.put_owner(owner).await?;
        recorded = read_owner(target).await?;
    }
    match recorded {
        Some(recorded) if recorded == owner => Ok(()),
        Some(_) => Err(BackupError::OtherOwner),
        None => Err(BackupError::Io(ErrorKind::NotFound)),
    }
}

/// The owner of the target, read and never claimed (for a list). The owner record of an encrypted target that another
/// backup key sealed is `OtherKey`: a new key needs a new prefix.
///
/// # Errors
/// `OtherKey`, and the faults of the target.
pub async fn read_owner(target: &dyn Target) -> Result<Option<String>, BackupError> {
    match target.get_owner().await {
        Err(BackupError::WrongKey) => Err(BackupError::OtherKey),
        other => other,
    }
}

/// A function from a content hash to a pool name (see [`Target::pool_namer`]).
pub type PoolNamer = Arc<dyn Fn(&str) -> Result<String, BackupError> + Send + Sync>;

/// The future of a target method.
pub type TargetFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = Result<T, BackupError>> + Send + 'a>>;

/// A place of sets (ruling 8). Names are relative to the root and passed their form check.
pub trait Target: Send + Sync + std::fmt::Debug {
    /// `local <dir>` or `s3 <endpoint> <bucket> <prefix>`, for messages and answers.
    fn describe(&self) -> String;
    /// Whether the files of the target are encrypted.
    fn encrypted(&self) -> bool;
    /// Stores the local file `from` (plain) as the set file `name` of `set`; it is encrypted on an encrypted target. The
    /// bytes that the target reads from `from` must have the hash and length of `expect` (the facts that the manifest
    /// will name): else nothing is stored and the error is `FileChanged`.
    fn put_set_file<'a>(&'a self, set: &'a SetId, name: &'a str, from: &'a Path, expect: &'a FileSum) -> TargetFuture<'a, ()>;
    /// Stores the text of a seal (never encrypted).
    fn put_seal<'a>(&'a self, set: &'a SetId, text: &'a str) -> TargetFuture<'a, ()>;
    /// Reads the set file `name` of `set` into the new local file `to` (plain), at most `max_bytes`; gives the SHA-256
    /// (hex) and length of the plain bytes.
    fn get_set_file<'a>(&'a self, set: &'a SetId, name: &'a str, to: &'a Path, max_bytes: u64) -> TargetFuture<'a, (String, u64)>;
    /// The text of the seal of `set`, or `None`.
    fn get_seal<'a>(&'a self, set: &'a SetId) -> TargetFuture<'a, Option<String>>;
    /// The stored (as stored: encrypted on S3) bytes of the manifest of `set`, at most 64 KiB + overhead.
    fn get_manifest_stored<'a>(&'a self, set: &'a SetId) -> TargetFuture<'a, Vec<u8>>;
    /// The backup owner id (32 lower-case hex) that owns this target, or `None` when no set was ever written. It is sealed
    /// on an encrypted target, so another key gives `WrongKey` (use [`read_owner`], which makes it `OtherKey`).
    fn get_owner<'a>(&'a self) -> TargetFuture<'a, Option<String>>;
    /// Records `owner` as the owner of this target, and never replaces an owner that exists: a local target links a work
    /// file to `owner` (a link fails when the file exists); an S3 target makes a create-only PUT (`If-None-Match: *`), so
    /// of two deployments that claim an empty prefix at once the service stores one. When an owner exists (also one that
    /// was made a moment ago) the answer is `Ok` for the same id and `OtherOwner` for another. Use [`claim_owner`].
    fn put_owner<'a>(&'a self, owner: &'a str) -> TargetFuture<'a, ()>;
    /// Each set id of the target, sealed or not, in id order, with whether it has a seal.
    fn sets<'a>(&'a self) -> TargetFuture<'a, Vec<(SetId, bool)>>;
    /// Deletes the seal of `set`, then each of its other files.
    fn delete_set<'a>(&'a self, set: &'a SetId) -> TargetFuture<'a, ()>;
    /// Whether the pool has `hash`. It checks the name only: a pool file with the right name and wrong bytes counts as
    /// present, and only a restore, which checks the hash of each blob it reads (ruling 18), finds it.
    fn pool_has<'a>(&'a self, hash: &'a str) -> TargetFuture<'a, bool>;
    /// Stores the local plain file `from` as the pool blob `hash` (the caller checked its hash). `cancel` is read between
    /// the chunks of the copy, of the seal and of the upload: a set flag ends the call with `Cancelled` and stores nothing,
    /// so the stop of a server does not wait for the whole of a large blob.
    fn pool_put<'a>(&'a self, hash: &'a str, from: &'a Path, cancel: &'a Arc<AtomicBool>) -> TargetFuture<'a, ()>;
    /// Reads the pool blob `hash` into the new local file `to` (plain); gives the SHA-256 (hex) and length.
    fn pool_get<'a>(&'a self, hash: &'a str, to: &'a Path, max_bytes: u64) -> TargetFuture<'a, (String, u64)>;
    /// The pool names after `after` (a name that an earlier page gave), in order, at most 1 000. On a local target a pool
    /// name is the hash; on an encrypted target it is [`Target::pool_name_of`] of the hash, which nobody can turn back
    /// into the hash, so a caller compares names, never hashes.
    fn pool_page<'a>(&'a self, after: Option<&'a str>) -> TargetFuture<'a, Vec<String>>;
    /// Deletes the pool object `name`: a name that `pool_page` gave or `pool_name_of` computed (a hash, on a local target).
    fn pool_delete<'a>(&'a self, name: &'a str) -> TargetFuture<'a, ()>;
    /// The pool name of the blob `hash` (64 lower-case hex characters): the hash itself, unless the target hides it.
    ///
    /// # Errors
    /// `BadName` for a text that is not a hash.
    fn pool_name_of(&self, hash: &str) -> Result<String, BackupError> {
        if is_hash(hash) { Ok(hash.to_string()) } else { Err(BackupError::BadName) }
    }
    /// [`Target::pool_name_of`] as a value that owns what it needs, for blocking work on another thread.
    fn pool_namer(&self) -> PoolNamer {
        Arc::new(|hash| if is_hash(hash) { Ok(hash.to_string()) } else { Err(BackupError::BadName) })
    }
    /// A local directory of this target for work files (private; no other target removes what is in it).
    fn work_dir(&self) -> &Path;
    /// The check value (32 lower-case hex characters) of the key of an encrypted target, for the `keyCheck` of the
    /// manifest; `None` for a target that has no key.
    fn key_check(&self) -> Option<String> {
        None
    }
}

/// Whether a name is a set file: a part name (`db.sqlite`, `blobs.txt`, `parts/<name>`) or `manifest.json`.
#[must_use]
pub fn set_file_name_is_valid(name: &str) -> bool {
    name == "manifest.json" || part_name_is_valid(name)
}

/// The SHA-256 (64 lower-case hex characters) and the length that a file must have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSum {
    /// The SHA-256 of the plain bytes.
    pub sha256: String,
    /// The length of the plain bytes.
    pub bytes: u64,
}

fn is_hash(text: &str) -> bool {
    is_lower_hex(text, 64)
}

fn is_two_hex(text: &str) -> bool {
    is_lower_hex(text, 2)
}

/// Copies `reader` to `writer` in chunks of 64 KiB, with the SHA-256 and the length of the bytes. More than `max` bytes
/// is `TooLarge`.
pub(crate) fn copy_hashed(reader: &mut impl Read, writer: &mut impl Write, max: u64) -> Result<(String, u64), BackupError> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; COPY_CHUNK];
    let mut total = 0_u64;
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        total += read as u64;
        if total > max {
            return Err(BackupError::TooLarge);
        }
        hasher.update(&buffer[..read]);
        writer.write_all(&buffer[..read])?;
    }
    Ok((HEXLOWER.encode(&hasher.finalize()), total))
}

/// The length and SHA-256 of a file, read in chunks.
pub(crate) fn hash_file(path: &Path) -> Result<(u64, String), BackupError> {
    let mut file = open_plain(path)?;
    let (hash, length) = copy_hashed(&mut file, &mut std::io::sink(), u64::MAX)?;
    Ok((length, hash))
}

/// A new file with mode 0600 (`create_new`, no link followed).
pub(crate) fn create_private(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(OFlag::O_NOFOLLOW.bits()).open(path)
}

/// A file for reading; a link is refused.
pub(crate) fn open_plain(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().read(true).custom_flags(OFlag::O_NOFOLLOW.bits()).open(path)
}

fn private_dirs(path: &Path) -> std::io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// A directory of this target must be a real directory, or must not exist yet: a link is `UnsafeTarget`.
fn plain_dir_or_absent(path: &Path) -> Result<(), BackupError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(BackupError::UnsafeTarget),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn sync_dir(path: &Path) -> std::io::Result<()> {
    File::open(path)?.sync_all()
}

fn random_name() -> Result<String, BackupError> {
    let mut random = [0_u8; 12];
    getrandom::fill(&mut random).map_err(|_| BackupError::Random)?;
    Ok(HEXLOWER.encode(&random))
}

/// The most bytes of an owner file.
const OWNER_MAX_BYTES: u64 = 64;

fn ignore_missing(result: std::io::Result<()>) -> std::io::Result<()> {
    match result {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// The names in `dir` that `accept` takes, sorted, of entries that are directories (`want_dir`) or plain files. A link
/// is never taken. A missing directory has no names.
fn sorted_names(dir: &Path, want_dir: bool, accept: fn(&str) -> bool) -> Result<Vec<String>, BackupError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else { continue };
        let kind = entry.file_type()?;
        let right_kind = if want_dir { kind.is_dir() } else { kind.is_file() };
        if right_kind && accept(&name) {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

#[derive(Debug)]
struct Inner {
    root: PathBuf,
    /// The writer of the pool; `None` for a read-only view.
    blobs: Option<LocalBlobs>,
    work: PathBuf,
    // Held while the target lives. A read-only view holds none.
    _lock: Option<RootLock>,
}

/// The roots (device and inode) whose lock this process holds.
static HELD_ROOTS: Mutex<BTreeSet<(u64, u64)>> = Mutex::new(BTreeSet::new());

/// The lock of a root: a record lock (`fcntl` `F_SETLK`) on its `lock` file, for the other processes, and an entry of
/// [`HELD_ROOTS`], for this process.
///
/// Not `flock`: a `flock` lock belongs to the open file description, and a child that another thread forks shares the
/// description until its exec. A target that was dropped then stayed locked for that window, and the next set of this
/// process got `Running`. A record lock belongs to the process, and a child never gets it. A record lock does not
/// exclude this process and goes when ANY descriptor of the file in this process closes, so the entry of
/// `HELD_ROOTS` excludes this process, and the file is opened only while no entry names the root.
#[derive(Debug)]
struct RootLock {
    key: (u64, u64),
    file: Option<File>,
}

impl RootLock {
    fn take(root: &Path, key: (u64, u64)) -> Result<RootLock, BackupError> {
        let mut held = HELD_ROOTS.lock().unwrap_or_else(PoisonError::into_inner);
        if held.contains(&key) {
            return Err(BackupError::Running);
        }
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(OFlag::O_NOFOLLOW.bits())
            .open(root.join("lock"))?;
        match nix::fcntl::fcntl(&file, nix::fcntl::FcntlArg::F_SETLK(&whole_file_write_lock())) {
            Ok(_) => {}
            Err(Errno::EAGAIN | Errno::EACCES) => return Err(BackupError::Running),
            Err(error) => return Err(std::io::Error::from(error).into()),
        }
        held.insert(key);
        Ok(RootLock { key, file: Some(file) })
    }
}

/// The write lock of a whole file, for `F_SETLK`.
#[allow(
    clippy::cast_possible_truncation,
    clippy::unnecessary_cast,
    reason = "the field types are those of the C struct of each platform; F_WRLCK and SEEK_SET are small constants"
)]
fn whole_file_write_lock() -> nix::libc::flock {
    nix::libc::flock { l_type: nix::libc::F_WRLCK as _, l_whence: nix::libc::SEEK_SET as _, l_start: 0, l_len: 0, l_pid: 0 }
}

impl Drop for RootLock {
    fn drop(&mut self) {
        let mut held = HELD_ROOTS.lock().unwrap_or_else(PoisonError::into_inner);
        // The close lets the record lock go; the entry goes after it, so no open of this process meets the old lock.
        drop(self.file.take());
        held.remove(&self.key);
    }
}

/// The local target (rulings 5, 8). Its methods also have blocking forms for the pre-migration set (ruling 11).
#[derive(Debug)]
pub struct LocalTarget {
    inner: Arc<Inner>,
}

impl LocalTarget {
    /// Opens (and makes, 0700) the root; refuses a root that another user owns or that the group or others can write
    /// (`BackupError::UnsafeTarget`), and a root whose lock another process or another target of this process holds
    /// (`BackupError::Running`). The lock is held while the value lives. Empties `blobs/tmp/` and `work/`.
    ///
    /// # Errors
    /// `UnsafeTarget`, `Running`, or `Io`.
    pub fn open(root: &Path) -> Result<LocalTarget, BackupError> {
        private_dirs(root)?;
        let meta = std::fs::symlink_metadata(root)?;
        let owner_ok = meta.uid() == nix::unistd::geteuid().as_raw();
        if !meta.is_dir() || !owner_ok || meta.mode() & 0o022 != 0 {
            return Err(BackupError::UnsafeTarget);
        }
        let lock = RootLock::take(root, (meta.dev(), meta.ino()))?;
        // A directory of the root that is a link (to a place outside the root) is refused before anything is made in it.
        let blobs_root = root.join("blobs");
        for dir in [root.join("sets"), blobs_root.clone(), blobs_root.join("sha256"), blobs_root.join("tmp")] {
            plain_dir_or_absent(&dir)?;
        }
        // The lock is ours: nothing else uses the work area or the temp area of the pool.
        let work = root.join("work");
        ignore_missing(std::fs::remove_dir_all(&work))?;
        private_dirs(&work)?;
        private_dirs(&root.join("sets"))?;
        let blobs = LocalBlobs::at(&blobs_root)?;
        blobs.clean_tmp()?;
        sync_dir(root)?;
        Ok(LocalTarget { inner: Arc::new(Inner { root: root.to_path_buf(), blobs: Some(blobs), work, _lock: Some(lock) }) })
    }

    /// A read-only view of the root, for `backup list` and `backup restore`. It takes no lock, makes no directory, empties
    /// no work directory and writes nothing, so it works beside a run that holds the lock of the root. The root rules are
    /// those of [`LocalTarget::open`]; a root that does not exist is a target with no set.
    ///
    /// # Errors
    /// `UnsafeTarget` or `Io`.
    pub fn open_read_only(root: &Path) -> Result<LocalTarget, BackupError> {
        match std::fs::symlink_metadata(root) {
            Ok(meta) => {
                let owner_ok = meta.uid() == nix::unistd::geteuid().as_raw();
                if !meta.is_dir() || !owner_ok || meta.mode() & 0o022 != 0 {
                    return Err(BackupError::UnsafeTarget);
                }
            }
            // A root that is not there has no sets; nothing is made for it.
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let blobs_root = root.join("blobs");
        for dir in [root.join("sets"), blobs_root.clone(), blobs_root.join("sha256")] {
            plain_dir_or_absent(&dir)?;
        }
        Ok(LocalTarget { inner: Arc::new(Inner { root: root.to_path_buf(), blobs: None, work: root.join("work"), _lock: None }) })
    }

    /// The blocking form of a database-only set (pre-migration, ruling 11): copy from `source`, then manifest and seal.
    /// `owner` is the backup owner id of the database (the caller made it on the writer).
    ///
    /// # Errors
    /// Each error of a set; the set stays with no seal.
    #[expect(clippy::too_many_arguments, reason = "the inputs of one set; a struct for one caller adds nothing")]
    pub fn write_db_only_set_blocking(
        &self,
        source: &rusqlite::Connection,
        owner: &str,
        at_ms: i64,
        kind: Kind,
        binary: &str,
        cancel: &AtomicBool,
        pacer: &dyn Pacer,
    ) -> Result<SetReport, BackupError> {
        self.write_blocking_set(source, owner, at_ms, kind, binary, None, cancel, pacer)
    }

    /// The one writer of both blocking sets. `blobs` is the sorted list of hashes with the source that gives them, or `None`
    /// for a set with no blob.
    #[expect(clippy::too_many_arguments, reason = "the inputs of one set; a struct for one caller adds nothing")]
    fn write_blocking_set(
        &self,
        source: &rusqlite::Connection,
        owner: &str,
        at_ms: i64,
        kind: Kind,
        binary: &str,
        blobs: Option<(&[String], &dyn BlobSource)>,
        cancel: &AtomicBool,
        pacer: &dyn Pacer,
    ) -> Result<SetReport, BackupError> {
        let inner = &self.inner;
        // Before any file: a name that is not a hash never reaches a path.
        let hashes = match blobs {
            Some((list, _)) => sorted_hashes(list)?,
            None => Vec::new(),
        };
        let set = SetId::new(at_ms, kind)?;
        let mut work = WorkFiles::default();
        let name = |what: &str| inner.work.join(format!("{}.{what}", set.as_str()));
        // Before the copy and the first file of the set: a target of another deployment is refused as it is.
        crate::prune::poll_ready(claim_owner(&BlockingView(inner), owner))?;
        let db_path = work.track(name("db.sqlite"));
        let copy = copy_database(source, &db_path, cancel, pacer, None)?;
        inner.put_file(&set, "db.sqlite", &db_path, &FileSum { sha256: copy.sha256.clone(), bytes: copy.bytes })?;
        work.remove(&db_path);

        let mut lists = BlobLists::default();
        if let Some((_, source_blobs)) = blobs {
            for hash in &hashes {
                if cancel.load(Ordering::SeqCst) {
                    return Err(BackupError::Cancelled);
                }
                lists.add(hash, inner.blob_into_pool(hash, source_blobs, cancel)?);
            }
        }
        let mut parts = vec![PartEntry { name: "db.sqlite".into(), bytes: copy.bytes, sha256: copy.sha256.clone(), count: None }];
        for (file, text, count) in [("blobs.txt", &lists.listed, Some(lists.count)), ("missing.txt", &lists.missing, None)] {
            // `missing.txt` exists only when a blob was lost before the set.
            if file == "missing.txt" && text.is_empty() {
                continue;
            }
            let path = work.track(name(file));
            let mut out = create_private(&path)?;
            out.write_all(text.as_bytes())?;
            out.sync_all()?;
            let sum = FileSum { sha256: HEXLOWER.encode(&Sha256::digest(text.as_bytes())), bytes: text.len() as u64 };
            inner.put_file(&set, file, &path, &sum)?;
            work.remove(&path);
            parts.push(PartEntry { name: file.into(), bytes: sum.bytes, sha256: sum.sha256, count });
        }

        let manifest = Manifest {
            id: set.clone(),
            kind,
            at: at_ms,
            binary: binary.to_string(),
            schema_version: None,
            database_id: copy.database_id,
            owner: owner.to_string(),
            encrypted: false,
            key_check: None,
            parts,
            blob_bytes: lists.blob_bytes,
        };
        let manifest_bytes = checked_manifest_bytes(&manifest)?;
        let manifest_path = work.track(name("manifest.json"));
        let mut file = create_private(&manifest_path)?;
        file.write_all(&manifest_bytes)?;
        file.sync_all()?;
        let manifest_sum = FileSum { sha256: HEXLOWER.encode(&Sha256::digest(&manifest_bytes)), bytes: manifest_bytes.len() as u64 };
        inner.put_file(&set, "manifest.json", &manifest_path, &manifest_sum)?;
        work.remove(&manifest_path);

        let stored = inner.manifest_stored(&set)?;
        // The owner is checked again just before the seal: a target that another deployment took meanwhile gets no seal.
        crate::prune::poll_ready(claim_owner(&BlockingView(inner), owner))?;
        inner.put_bytes(&set, "seal", seal_text(&stored).as_bytes())?;
        let bytes = manifest.parts.iter().map(|part| part.bytes).sum::<u64>() + manifest_bytes.len() as u64;
        tracing::info!(
            event = "backup_set_done",
            kind = kind.as_str(),
            blobs = lists.count,
            copied = lists.copied,
            present = lists.present,
            bytes,
            "backup_set_done"
        );
        Ok(SetReport { set, bytes, blobs: lists.count, blobs_copied: lists.copied, blobs_present: lists.present })
    }
}

/// How a blob of the list of a set came out.
enum BlobOutcome {
    /// The pool had it.
    Present,
    /// The set copied it; its size.
    Copied(u64),
    /// The source has no blob of the hash.
    Missing,
}

/// The lists and counts of the blobs of a set.
#[derive(Default)]
struct BlobLists {
    listed: String,
    missing: String,
    count: u64,
    copied: u64,
    present: u64,
    blob_bytes: u64,
}

impl BlobLists {
    fn add(&mut self, hash: &str, outcome: BlobOutcome) {
        let (list, count) = match outcome {
            BlobOutcome::Present => (&mut self.listed, &mut self.present),
            BlobOutcome::Copied(size) => {
                self.blob_bytes += size;
                (&mut self.listed, &mut self.copied)
            }
            BlobOutcome::Missing => {
                self.missing.push_str(hash);
                self.missing.push('\n');
                return;
            }
        };
        list.push_str(hash);
        list.push('\n');
        *count += 1;
        self.count += 1;
    }
}

/// The hashes of `list`, sorted and with no repeat; a name that is not a hash is `BadName`.
fn sorted_hashes(list: &[String]) -> Result<Vec<String>, BackupError> {
    if !list.iter().all(|hash| is_hash(hash)) {
        return Err(BackupError::BadName);
    }
    let mut hashes = list.to_vec();
    hashes.sort_unstable();
    hashes.dedup();
    Ok(hashes)
}

/// Gives the bytes of a blob by its hash through the files service's own read path (local store or S3; ruling 15).
pub trait BlobSource: Send + Sync {
    /// Gives each chunk of the blob `hash`, in order, to `sink`; the blob is never held whole. `Ok(true)` when the whole
    /// blob went to `sink`; `Ok(false)` when the store has no blob of `hash` (the chunks that went before are void). When
    /// `sink` gives an `Err`, the source stops and gives an `Err`.
    ///
    /// # Errors
    /// A text for a failed read or a failed `sink`; the text holds no key and no path.
    fn read_blob(&self, hash: &str, sink: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<bool, String>;
}

impl LocalTarget {
    /// A set of the database `source` (as `write_db_only_set_blocking`) whose `blobs.txt` lists each blob of `blobs`
    /// that `source_blobs` has, copied into the blob store, and whose `missing.txt` lists the others (one `warn` line
    /// `backup_blob_missing` each); the seal is written last.
    ///
    /// # Errors
    /// Each error of a set; the set stays with no seal.
    #[expect(clippy::too_many_arguments, reason = "the inputs of one set; a struct for one caller adds nothing")]
    pub fn write_db_set_with_blobs_blocking(
        &self,
        source: &rusqlite::Connection,
        owner: &str,
        at_ms: i64,
        kind: Kind,
        binary: &str,
        blobs: &[String],
        source_blobs: &dyn BlobSource,
        cancel: &AtomicBool,
        pacer: &dyn Pacer,
    ) -> Result<SetReport, BackupError> {
        self.write_blocking_set(source, owner, at_ms, kind, binary, Some((blobs, source_blobs)), cancel, pacer)
    }
}

impl LocalTarget {
    /// The blocking form of [`crate::prune::prune`] for the pre-migration step: the same code over the blocking methods of
    /// this target. It needs no async runtime.
    ///
    /// # Errors
    /// The errors of `prune`.
    pub fn prune_blocking(&self, keep: usize, current: Option<&SetId>, owner: &str) -> Result<crate::prune::PruneReport, BackupError> {
        crate::prune::prune_ready(&BlockingView(&self.inner), keep, current, owner)
    }
}

/// The methods of a local target that a prune uses, as futures that are ready at once: the blocking form of the prune
/// drives the same code without a runtime. It has no `pool_put` (a prune never writes the pool).
struct BlockingView<'a>(&'a Inner);

impl std::fmt::Debug for BlockingView<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BlockingView({})", self.0.root.display())
    }
}

fn ready<'a, T: Send + 'a>(value: Result<T, BackupError>) -> TargetFuture<'a, T> {
    Box::pin(std::future::ready(value))
}

impl Target for BlockingView<'_> {
    fn describe(&self) -> String {
        format!("local {}", self.0.root.display())
    }

    fn encrypted(&self) -> bool {
        false
    }

    fn put_set_file<'a>(&'a self, set: &'a SetId, name: &'a str, from: &'a Path, expect: &'a FileSum) -> TargetFuture<'a, ()> {
        ready(self.0.put_file(set, name, from, expect))
    }

    fn put_seal<'a>(&'a self, set: &'a SetId, text: &'a str) -> TargetFuture<'a, ()> {
        ready(self.0.put_bytes(set, "seal", text.as_bytes()))
    }

    fn get_set_file<'a>(&'a self, set: &'a SetId, name: &'a str, to: &'a Path, max_bytes: u64) -> TargetFuture<'a, (String, u64)> {
        ready(self.0.get_file(set, name, to, max_bytes))
    }

    fn get_seal<'a>(&'a self, set: &'a SetId) -> TargetFuture<'a, Option<String>> {
        ready(self.0.seal(set))
    }

    fn get_manifest_stored<'a>(&'a self, set: &'a SetId) -> TargetFuture<'a, Vec<u8>> {
        ready(self.0.manifest_stored(set))
    }

    fn get_owner<'a>(&'a self) -> TargetFuture<'a, Option<String>> {
        ready(self.0.owner())
    }

    fn put_owner<'a>(&'a self, owner: &'a str) -> TargetFuture<'a, ()> {
        ready(self.0.put_owner(owner))
    }

    fn sets<'a>(&'a self) -> TargetFuture<'a, Vec<(SetId, bool)>> {
        ready(self.0.sets())
    }

    fn delete_set<'a>(&'a self, set: &'a SetId) -> TargetFuture<'a, ()> {
        ready(self.0.delete_set(set))
    }

    fn pool_has<'a>(&'a self, hash: &'a str) -> TargetFuture<'a, bool> {
        ready(self.0.pool_has(hash))
    }

    fn pool_put<'a>(&'a self, _hash: &'a str, _from: &'a Path, _cancel: &'a Arc<AtomicBool>) -> TargetFuture<'a, ()> {
        ready(Err(BackupError::Io(ErrorKind::Unsupported)))
    }

    fn pool_get<'a>(&'a self, hash: &'a str, to: &'a Path, max_bytes: u64) -> TargetFuture<'a, (String, u64)> {
        ready(self.0.pool_get(hash, to, max_bytes))
    }

    fn pool_page<'a>(&'a self, after: Option<&'a str>) -> TargetFuture<'a, Vec<String>> {
        ready(self.0.pool_page(after))
    }

    fn pool_delete<'a>(&'a self, hash: &'a str) -> TargetFuture<'a, ()> {
        ready(self.0.pool_delete(hash))
    }

    fn work_dir(&self) -> &Path {
        &self.0.work
    }
}

impl Inner {
    fn set_dir(&self, set: &SetId) -> PathBuf {
        self.root.join("sets").join(set.as_str())
    }

    fn set_file_path(&self, set: &SetId, name: &str) -> Result<PathBuf, BackupError> {
        if !set_file_name_is_valid(name) {
            return Err(BackupError::BadName);
        }
        // The set directory and `parts/` are made by this target: a link in their place is refused, not followed.
        let dir = self.set_dir(set);
        plain_dir_or_absent(&dir)?;
        if name.starts_with("parts/") {
            plain_dir_or_absent(&dir.join("parts"))?;
        }
        Ok(dir.join(name))
    }

    /// The layout of the pool, `blobs/sha256/<2>/<2>/<hash>` (the layout of `LocalBlobs`), which a read-only view reads
    /// with no `LocalBlobs`.
    fn pool_path(&self, hash: &str) -> Result<PathBuf, BackupError> {
        if !is_hash(hash) {
            return Err(BackupError::BadName);
        }
        Ok(self.root.join("blobs").join("sha256").join(&hash[0..2]).join(&hash[2..4]).join(hash))
    }

    /// A read-only view writes nothing.
    fn writable(&self) -> Result<(), BackupError> {
        if self.blobs.is_some() { Ok(()) } else { Err(BackupError::Io(ErrorKind::PermissionDenied)) }
    }

    /// Moves the synced work file `tmp` to `dest` and makes the move durable, up to the directory `stop`.
    fn place(&self, tmp: &Path, dest: &Path, stop: &Path) -> Result<(), BackupError> {
        let Some(dir) = dest.parent() else { return Err(BackupError::BadName) };
        private_dirs(dir)?;
        std::fs::rename(tmp, dest)?;
        sync_dir(dir)?;
        // A new directory of the path (a set directory, `parts/`, `aa/`) is an entry of the directory above it.
        let mut up = dir;
        while up != stop {
            let Some(parent) = up.parent() else { break };
            sync_dir(parent)?;
            up = parent;
        }
        Ok(())
    }

    fn put_file(&self, set: &SetId, name: &str, from: &Path, expect: &FileSum) -> Result<(), BackupError> {
        self.writable()?;
        let dest = self.set_file_path(set, name)?;
        let tmp = self.work.join(format!("put-{}", random_name()?));
        let mut work = WorkFiles::default();
        work.track(tmp.clone());
        let mut input = open_plain(from)?;
        let mut output = create_private(&tmp)?;
        let (sha256, bytes) = copy_hashed(&mut input, &mut output, u64::MAX)?;
        // The facts of the manifest come from an earlier read of the work file: a file that changed since is not stored.
        if sha256 != expect.sha256 || bytes != expect.bytes {
            return Err(BackupError::FileChanged);
        }
        output.sync_all()?;
        self.place(&tmp, &dest, &self.root.join("sets"))
    }

    fn put_bytes(&self, set: &SetId, name: &str, bytes: &[u8]) -> Result<(), BackupError> {
        self.writable()?;
        let dest = if name == "seal" {
            let dir = self.set_dir(set);
            plain_dir_or_absent(&dir)?;
            dir.join("seal")
        } else {
            self.set_file_path(set, name)?
        };
        let tmp = self.work.join(format!("put-{}", random_name()?));
        let mut work = WorkFiles::default();
        work.track(tmp.clone());
        let mut output = create_private(&tmp)?;
        output.write_all(bytes)?;
        output.sync_all()?;
        self.place(&tmp, &dest, &self.root.join("sets"))
    }

    fn get_file(&self, set: &SetId, name: &str, to: &Path, max: u64) -> Result<(String, u64), BackupError> {
        let from = self.set_file_path(set, name)?;
        copy_out(&from, to, max)
    }

    fn read_small(&self, path: &Path, max: u64) -> Result<Option<Vec<u8>>, BackupError> {
        let file = match open_plain(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut bytes = Vec::new();
        file.take(max + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > max {
            return Err(BackupError::TooLarge);
        }
        Ok(Some(bytes))
    }

    fn seal(&self, set: &SetId) -> Result<Option<String>, BackupError> {
        let dir = self.set_dir(set);
        plain_dir_or_absent(&dir)?;
        let Some(bytes) = self.read_small(&dir.join("seal"), SEAL_MAX_BYTES)? else { return Ok(None) };
        String::from_utf8(bytes).map(Some).map_err(|_| BackupError::Tampered)
    }

    fn manifest_stored(&self, set: &SetId) -> Result<Vec<u8>, BackupError> {
        let path = self.set_file_path(set, "manifest.json")?;
        self.read_small(&path, MANIFEST_STORED_MAX)?.ok_or(BackupError::Io(ErrorKind::NotFound))
    }

    fn owner(&self) -> Result<Option<String>, BackupError> {
        let Some(bytes) = self.read_small(&self.root.join("owner"), OWNER_MAX_BYTES)? else { return Ok(None) };
        let text = String::from_utf8(bytes).map_err(|_| BackupError::Tampered)?;
        if is_owner_id(&text) { Ok(Some(text)) } else { Err(BackupError::Tampered) }
    }

    /// Writes `owner` through a work file and a hard link, so a file that exists is never replaced. The target holds the lock
    /// of its root, so no other process writes it.
    fn put_owner(&self, owner_id: &str) -> Result<(), BackupError> {
        self.writable()?;
        if !is_owner_id(owner_id) {
            return Err(BackupError::BadName);
        }
        let tmp = self.work.join(format!("owner-{}", random_name()?));
        let mut work = WorkFiles::default();
        work.track(tmp.clone());
        let mut output = create_private(&tmp)?;
        output.write_all(owner_id.as_bytes())?;
        output.sync_all()?;
        match std::fs::hard_link(&tmp, self.root.join("owner")) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                return match self.owner()? {
                    Some(owner) if owner == owner_id => Ok(()),
                    Some(_) => Err(BackupError::OtherOwner),
                    None => Err(BackupError::Io(ErrorKind::NotFound)),
                };
            }
            Err(error) => return Err(error.into()),
        }
        sync_dir(&self.root)?;
        Ok(())
    }

    fn sets(&self) -> Result<Vec<(SetId, bool)>, BackupError> {
        let mut found = Vec::new();
        let entries = match std::fs::read_dir(self.root.join("sets")) {
            Ok(entries) => entries,
            // A root that was never written (a read-only view of it) has no sets.
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(found),
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            let is_dir = entry.file_type()?.is_dir();
            let Some(id) = entry.file_name().to_str().and_then(SetId::parse).filter(|_| is_dir) else {
                // A name that is not a set is not ours: it is skipped and never deleted. The name is not logged.
                tracing::warn!(event = "backup_stray_name", "backup_stray_name: an entry of sets/ is not a set and is skipped");
                continue;
            };
            let sealed = std::fs::symlink_metadata(entry.path().join("seal")).is_ok_and(|meta| meta.is_file());
            found.push((id, sealed));
        }
        found.sort();
        Ok(found)
    }

    fn delete_set(&self, set: &SetId) -> Result<(), BackupError> {
        self.writable()?;
        let dir = self.set_dir(set);
        // The seal goes first, so a set that is half deleted never counts.
        ignore_missing(std::fs::remove_file(dir.join("seal")))?;
        ignore_missing(sync_dir(&dir))?;
        ignore_missing(std::fs::remove_dir_all(&dir))?;
        sync_dir(&self.root.join("sets"))?;
        Ok(())
    }

    fn pool_has(&self, hash: &str) -> Result<bool, BackupError> {
        let path = self.pool_path(hash)?;
        match std::fs::symlink_metadata(path) {
            Ok(meta) => Ok(meta.is_file()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    /// Puts the blob `hash` in the pool from `source`, unless the pool has it. The bytes are checked against the hash before
    /// they are placed; a read that failed is `Store`, never a lost blob. The copy goes to `blobs/tmp/` and is renamed into
    /// place, as the writer of an async set does.
    fn blob_into_pool(&self, hash: &str, source: &dyn BlobSource, cancel: &AtomicBool) -> Result<BlobOutcome, BackupError> {
        self.writable()?;
        if self.pool_has(hash)? {
            return Ok(BlobOutcome::Present);
        }
        let dest = self.pool_path(hash)?;
        let tmp = self.root.join("blobs").join("tmp").join(format!("backup-{}", random_name()?));
        let mut work = WorkFiles::default();
        work.track(tmp.clone());
        let mut output = create_private(&tmp)?;
        let (mut hasher, mut size) = (Sha256::new(), 0_u64);
        // The sink can only give a text back: the fault of the writer waits here for the end of the read.
        let mut fault: Option<BackupError> = None;
        let read = source.read_blob(hash, &mut |chunk| {
            if cancel.load(Ordering::SeqCst) {
                fault = Some(BackupError::Cancelled);
                return Err("the set was stopped".to_string());
            }
            hasher.update(chunk);
            size += chunk.len() as u64;
            output.write_all(chunk).map_err(|error| {
                fault = Some(error.into());
                "the blob could not be written".to_string()
            })
        });
        if let Some(fault) = fault {
            return Err(fault);
        }
        match read {
            Ok(true) => {}
            // A partial copy of a blob that is gone is removed with the work file.
            Ok(false) => {
                tracing::warn!(event = "backup_blob_missing", hash = %crate::writer::hash12(hash), "backup_blob_missing");
                return Ok(BlobOutcome::Missing);
            }
            Err(text) => {
                tracing::warn!(event = "backup_blob_read_failed", hash = %crate::writer::hash12(hash), cause = %text, "backup_blob_read_failed");
                return Err(BackupError::Store(ErrorKind::Other));
            }
        }
        if HEXLOWER.encode(&hasher.finalize()) != hash {
            return Err(BackupError::BlobCorrupt { hash12: crate::writer::hash12(hash) });
        }
        output.sync_all()?;
        drop(output);
        self.place(&tmp, &dest, &self.root.join("blobs"))?;
        Ok(BlobOutcome::Copied(size))
    }

    fn pool_get(&self, hash: &str, to: &Path, max: u64) -> Result<(String, u64), BackupError> {
        let from = self.pool_path(hash)?;
        copy_out(&from, to, max)
    }

    fn pool_delete(&self, hash: &str) -> Result<(), BackupError> {
        self.writable()?;
        ignore_missing(std::fs::remove_file(self.pool_path(hash)?))?;
        Ok(())
    }

    fn pool_page(&self, after: Option<&str>) -> Result<Vec<String>, BackupError> {
        if let Some(after) = after {
            self.pool_path(after)?;
        }
        let base = self.root.join("blobs").join("sha256");
        let mut page = Vec::new();
        for first in sorted_names(&base, true, is_two_hex)? {
            if after.is_some_and(|after| first.as_str() < &after[0..2]) {
                continue;
            }
            for second in sorted_names(&base.join(&first), true, is_two_hex)? {
                if after.is_some_and(|after| (first.as_str(), second.as_str()) < (&after[0..2], &after[2..4])) {
                    continue;
                }
                for name in sorted_names(&base.join(&first).join(&second), false, is_hash)? {
                    let in_place = name[0..2] == first && name[2..4] == second;
                    if in_place && after.is_none_or(|after| name.as_str() > after) {
                        page.push(name);
                    }
                    if page.len() == POOL_PAGE_MAX {
                        return Ok(page);
                    }
                }
            }
        }
        Ok(page)
    }
}

/// Copies the file `from` into the new file `to`, with its hash and length. A failure removes `to`.
fn copy_out(from: &Path, to: &Path, max: u64) -> Result<(String, u64), BackupError> {
    let mut input = open_plain(from)?;
    let mut output = create_private(to)?;
    let result = copy_hashed(&mut input, &mut output, max).and_then(|done| output.sync_all().map(|()| done).map_err(Into::into));
    if result.is_err() {
        // Best effort: the error that the caller gets is the one that matters.
        let _ = std::fs::remove_file(to);
    }
    result
}

/// Runs blocking work of the target on a blocking thread.
fn blocking<'a, T: Send + 'static>(work: impl FnOnce() -> Result<T, BackupError> + Send + 'static) -> TargetFuture<'a, T> {
    Box::pin(async move { ferrobase_spawn::spawn_blocking(work).await.map_err(|_| BackupError::Io(ErrorKind::Other))? })
}

impl Target for LocalTarget {
    fn describe(&self) -> String {
        format!("local {}", self.inner.root.display())
    }

    fn encrypted(&self) -> bool {
        false
    }

    fn put_set_file<'a>(&'a self, set: &'a SetId, name: &'a str, from: &'a Path, expect: &'a FileSum) -> TargetFuture<'a, ()> {
        let (inner, set, name, from) = (self.inner.clone(), set.clone(), name.to_string(), from.to_path_buf());
        let expect = expect.clone();
        blocking(move || inner.put_file(&set, &name, &from, &expect))
    }

    fn put_seal<'a>(&'a self, set: &'a SetId, text: &'a str) -> TargetFuture<'a, ()> {
        let (inner, set, text) = (self.inner.clone(), set.clone(), text.to_string());
        blocking(move || inner.put_bytes(&set, "seal", text.as_bytes()))
    }

    fn get_set_file<'a>(&'a self, set: &'a SetId, name: &'a str, to: &'a Path, max_bytes: u64) -> TargetFuture<'a, (String, u64)> {
        let (inner, set, name, to) = (self.inner.clone(), set.clone(), name.to_string(), to.to_path_buf());
        blocking(move || inner.get_file(&set, &name, &to, max_bytes))
    }

    fn get_seal<'a>(&'a self, set: &'a SetId) -> TargetFuture<'a, Option<String>> {
        let (inner, set) = (self.inner.clone(), set.clone());
        blocking(move || inner.seal(&set))
    }

    fn get_manifest_stored<'a>(&'a self, set: &'a SetId) -> TargetFuture<'a, Vec<u8>> {
        let (inner, set) = (self.inner.clone(), set.clone());
        blocking(move || inner.manifest_stored(&set))
    }

    fn get_owner<'a>(&'a self) -> TargetFuture<'a, Option<String>> {
        let inner = self.inner.clone();
        blocking(move || inner.owner())
    }

    fn put_owner<'a>(&'a self, owner: &'a str) -> TargetFuture<'a, ()> {
        let (inner, id) = (self.inner.clone(), owner.to_string());
        blocking(move || inner.put_owner(&id))
    }

    fn sets<'a>(&'a self) -> TargetFuture<'a, Vec<(SetId, bool)>> {
        let inner = self.inner.clone();
        blocking(move || inner.sets())
    }

    fn delete_set<'a>(&'a self, set: &'a SetId) -> TargetFuture<'a, ()> {
        let (inner, set) = (self.inner.clone(), set.clone());
        blocking(move || inner.delete_set(&set))
    }

    fn pool_has<'a>(&'a self, hash: &'a str) -> TargetFuture<'a, bool> {
        let (inner, hash) = (self.inner.clone(), hash.to_string());
        blocking(move || inner.pool_has(&hash))
    }

    fn pool_put<'a>(&'a self, hash: &'a str, from: &'a Path, cancel: &'a Arc<AtomicBool>) -> TargetFuture<'a, ()> {
        Box::pin(async move {
            self.inner.pool_path(hash)?;
            let Some(blobs) = &self.inner.blobs else { return Err(BackupError::Io(ErrorKind::PermissionDenied)) };
            if self.pool_has(hash).await? {
                return Ok(());
            }
            // The file is copied to the temp area of the pool in chunks, with the stop flag read between them, and synced;
            // `LocalBlobs::put` moves it and syncs the directories. A temp file that an error leaves is removed by its guard.
            let (temp, mut output) = blobs.temp().await?;
            let mut input = tokio::fs::File::from_std(open_plain(from)?);
            let mut buffer = vec![0_u8; COPY_CHUNK];
            loop {
                if cancel.load(Ordering::SeqCst) {
                    return Err(BackupError::Cancelled);
                }
                let read = input.read(&mut buffer).await?;
                if read == 0 {
                    break;
                }
                output.write_all(&buffer[..read]).await?;
            }
            output.sync_all().await?;
            drop(output);
            blobs.put(hash, temp).await?;
            Ok(())
        })
    }

    fn pool_get<'a>(&'a self, hash: &'a str, to: &'a Path, max_bytes: u64) -> TargetFuture<'a, (String, u64)> {
        let (inner, hash, to) = (self.inner.clone(), hash.to_string(), to.to_path_buf());
        blocking(move || inner.pool_get(&hash, &to, max_bytes))
    }

    fn pool_page<'a>(&'a self, after: Option<&'a str>) -> TargetFuture<'a, Vec<String>> {
        let (inner, after) = (self.inner.clone(), after.map(str::to_string));
        blocking(move || inner.pool_page(after.as_deref()))
    }

    fn pool_delete<'a>(&'a self, hash: &'a str) -> TargetFuture<'a, ()> {
        let (inner, hash) = (self.inner.clone(), hash.to_string());
        blocking(move || inner.pool_delete(&hash))
    }

    fn work_dir(&self) -> &Path {
        &self.inner.work
    }
}
