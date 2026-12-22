//! The S3 target (ruling 16 of the plan): the sets below the prefix of the bucket, the pool below `<prefix>/blobs`, each
//! file sealed with the format of ruling 4.
//!
//! Each object is sealed with the name it is stored under as associated data (`<set id>/<file>` for a file of a set,
//! `blob/<hash>` for a blob), so an object that was moved or renamed does not open. The name of a pool object is
//! [`BackupKey::pool_name`] of the content hash (never the hash itself), so the owner of the bucket cannot test a content
//! hash against the names; the names map back to hashes only through the `blobs.txt` of a set, which is sealed. The seal
//! of a set is the one plain object. A file is sealed through a private temp file (no whole file in memory), and each temp
//! file goes on every path.
//!
//! What the owner of the bucket still sees: the exact size of each object (the sealed size is the plain size plus 40
//! bytes and 16 bytes for each 64 KiB chunk, so a file of a distinctive size can be guessed), the number of blobs, the
//! size of the database of each set, and the time and kind of each set (a set id is plain). No padding is added. The
//! README of the backups (Task 12) says so.
//!
//! Each target has its own spool below `work`: `work/<id>/`, with the lock file `work/<id>.lock` that the target holds for
//! its life. A target removes only its own spool, and the spools whose lock nobody holds (the owner is gone).

use crate::manifest::{MANIFEST_MAX_BYTES, SetId, is_lower_hex, is_owner_id};
use crate::sealed::{CHUNK, HEADER_LEN, TAG_LEN, open_bytes, open_reader, seal_file, seal_file_until};
use crate::target::{FileSum, PoolNamer, Target, TargetFuture, set_file_name_is_valid};
use crate::{BackupError, BackupKey};
use data_encoding::HEXLOWER;
use ferrobase_data::files::{LocalBlobs, TempBlob};
use ferrobase_s3::{ObjectName, S3Blobs, S3Config, S3Error, S3Limits, S3Secret};
use ferrobase_spawn::FileLock;
use nix::fcntl::OFlag;
use std::collections::BTreeMap;
use std::fs::{DirBuilder, File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::AsyncWriteExt as _;

/// The most keys of one list page of S3.
const LIST_PAGE: usize = 1_000;
/// The length of the id of a spool: 12 random bytes in hex.
const SPOOL_ID_LEN: usize = 24;
/// The most list pages that `sets` follows (1 000 keys each): a service that lists for ever ends in an error.
pub const SETS_MAX_PAGES: usize = 100;
/// The most plain bytes of the owner object.
const OWNER_MAX_PLAIN: usize = 64;
/// The same limit, as the length of the stored form is computed.
const OWNER_MAX_BYTES: u64 = OWNER_MAX_PLAIN as u64;
/// The most bytes of the plain seal text that this target reads.
const SEAL_READ_MAX: u64 = 128;
/// The chunks of a download that wait for the opener.
const FETCH_CHUNKS: usize = 4;

/// The sealed bytes of a download, for the opener on a blocking thread: each `recv` blocks that thread, never the
/// runtime. An `Err` from the sender is a download that failed.
struct ChannelReader<T> {
    receiver: tokio::sync::mpsc::Receiver<Result<T, ()>>,
    current: Option<T>,
    offset: usize,
}

impl<T: AsRef<[u8]>> std::io::Read for ChannelReader<T> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if let Some(chunk) = &self.current {
                let rest = chunk.as_ref().get(self.offset..).unwrap_or_default();
                if !rest.is_empty() {
                    let count = rest.len().min(buf.len());
                    buf[..count].copy_from_slice(&rest[..count]);
                    self.offset += count;
                    return Ok(count);
                }
            }
            match self.receiver.blocking_recv() {
                Some(Ok(chunk)) => {
                    self.current = Some(chunk);
                    self.offset = 0;
                }
                Some(Err(())) => return Err(std::io::Error::from(ErrorKind::Other)),
                None => return Ok(0),
            }
        }
    }
}

/// The S3 target (ruling 16): the sets at the prefix, the pool at `<prefix>/blobs`, each file encrypted (ruling 4).
pub struct S3Target {
    inner: Arc<Inner>,
}

struct Inner {
    objects: S3Blobs,
    pool: S3Blobs,
    key: Arc<BackupKey>,
    /// Temp files of sealed objects, in the spool of this target (a download is opened straight into its output).
    spool: LocalBlobs,
    /// The directory of this target below `work` (its spool and the work files of its sets).
    dir: PathBuf,
    lock_path: PathBuf,
    describe: String,
    // Held while the target lives; its drop unlocks before the close, after `Inner::drop` removed the spool. A lock that
    // nobody holds marks a spool of a dead owner.
    _lock: FileLock,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // The spool is ours. A failure leaves a stale spool, which the next target removes (its lock is free then).
        let _ = std::fs::remove_dir_all(&self.dir);
        let _ = std::fs::remove_file(&self.lock_path);
    }
}

impl std::fmt::Debug for S3Target {
    // The identity text of the store only: never a key, a secret or a credential.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "S3Target({})", self.inner.describe)
    }
}

/// The fixed code and status of an `S3Error`.
fn s3_error(error: S3Error) -> BackupError {
    let (code, status) = match error {
        S3Error::Client => ("client", None),
        S3Error::NoCredentials => ("no_credentials", None),
        S3Error::Timeout => ("timeout", None),
        S3Error::Connect => ("connect", None),
        S3Error::Status(status) => ("status", Some(status)),
        S3Error::Body => ("body", None),
        S3Error::Busy => ("busy", None),
        S3Error::BadAnswer => ("bad_answer", None),
        S3Error::BadArgument => ("bad_argument", None),
        S3Error::NotFound => ("not_found", None),
        S3Error::AlreadyExists => ("already_exists", None),
    };
    BackupError::S3 { code, status }
}

/// An error of a download stream: the S3 store gives its errors as `io::Error` kinds with a fixed text, and the text is
/// dropped here.
fn stream_error(error: &std::io::Error) -> BackupError {
    let code = match error.kind() {
        ErrorKind::NotFound => "not_found",
        ErrorKind::TimedOut => "timeout",
        ErrorKind::ConnectionRefused => "connect",
        ErrorKind::WouldBlock => "busy",
        _ => "body",
    };
    BackupError::S3 { code, status: None }
}

fn join_error<T>(joined: Result<Result<T, BackupError>, tokio::task::JoinError>) -> Result<T, BackupError> {
    joined.map_err(|_| BackupError::Io(ErrorKind::Other))?
}

fn object_name(text: &str) -> Result<ObjectName, BackupError> {
    ObjectName::new(text).ok_or(BackupError::BadName)
}

fn is_hash(text: &str) -> bool {
    is_lower_hex(text, 64)
}

/// The name of the object of a pool name below the pool store: `sha256/<2>/<2>/<name>`.
fn pool_object(name: &str) -> Result<ObjectName, BackupError> {
    if !is_hash(name) {
        return Err(BackupError::BadName);
    }
    object_name(&format!("sha256/{}/{}/{name}", &name[0..2], &name[2..4]))
}

/// The pool name of the blob `hash` under `key`: a MAC of the hash, never the hash.
fn pool_name_with(key: &BackupKey, hash: &str) -> Result<String, BackupError> {
    if !is_hash(hash) {
        return Err(BackupError::BadName);
    }
    let decoded = HEXLOWER.decode(hash.as_bytes()).map_err(|_| BackupError::BadName)?;
    let raw: [u8; 32] = decoded.try_into().map_err(|_| BackupError::BadName)?;
    Ok(key.pool_name(&raw))
}

/// The pool name inside a listed object name, when its parts agree: `sha256/<2>/<2>/<64 hex>`.
fn pool_name_of_object(object: &str) -> Option<&str> {
    let mut parts = object.split('/');
    let (Some("sha256"), Some(first), Some(second), Some(name), None) =
        (parts.next(), parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    (is_hash(name) && name.starts_with(first) && name[2..].starts_with(second) && first.len() == 2 && second.len() == 2).then_some(name)
}

/// The set and the file of a listed name `sets/<id>/<file>`, when the id has its form.
fn set_and_file(object: &str) -> Option<(SetId, &str)> {
    let (id, file) = object.strip_prefix("sets/")?.split_once('/')?;
    Some((SetId::parse(id)?, file)).filter(|(_, file)| !file.is_empty())
}

/// One line for each list that met objects of another form: a bucket of many strays does not flood the log.
fn warn_strays(count: u64) {
    if count > 0 {
        // The names are not logged: they are the text of the bucket, not ours.
        tracing::warn!(
            event = "backup_stray_name",
            count,
            "backup_stray_name: objects of the target are not set files or pool blobs and are skipped"
        );
    }
}

/// The most bytes of the sealed form of `plain` bytes: the header, and a tag for each chunk (the last chunk can be empty).
fn sealed_limit(plain: u64) -> u64 {
    let chunks = plain / CHUNK as u64 + 1;
    plain.saturating_add(HEADER_LEN as u64).saturating_add(chunks.saturating_mul(TAG_LEN as u64))
}

fn lock_file(path: &Path, create_new: bool) -> std::io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(create_new)
        .create(!create_new)
        .truncate(false)
        .mode(0o600)
        .custom_flags(OFlag::O_NOFOLLOW.bits())
        .open(path)
}

/// Makes `work` (0700) when it is absent. A `work` that is a link, is not a directory, belongs to another user or can be
/// written by the group or others is refused. Nothing in it is removed here.
fn private_work_root(work: &Path) -> Result<(), BackupError> {
    match std::fs::symlink_metadata(work) {
        Ok(meta) => {
            let ours = meta.uid() == nix::unistd::geteuid().as_raw();
            if !meta.is_dir() || !ours || meta.mode() & 0o022 != 0 {
                return Err(BackupError::UnsafeTarget);
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            DirBuilder::new().recursive(true).mode(0o700).create(work)?;
            // The umask can only remove bits, but the mode of the directory is the rule, so it is set.
            std::fs::set_permissions(work, std::fs::Permissions::from_mode(0o700))?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

/// Removes each spool below `work` whose lock nobody holds. Each target holds the lock of its spool for its life, so a
/// lock that can be taken belongs to a process that is gone. The caller holds the gate, so no new spool is half made.
fn remove_stale_spools(work: &Path) -> Result<(), BackupError> {
    for entry in std::fs::read_dir(work)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".lock")) else { continue };
        if !is_lower_hex(id, SPOOL_ID_LEN) || !entry.file_type()?.is_file() {
            continue;
        }
        let lock = lock_file(&entry.path(), false)?;
        match lock.try_lock() {
            Ok(()) => {
                let _probe = FileLock::held(lock);
                std::fs::remove_dir_all(work.join(id))
                    .or_else(|error| if error.kind() == ErrorKind::NotFound { Ok(()) } else { Err(error) })?;
                std::fs::remove_file(entry.path())?;
            }
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Makes the spool of a new target below `work`: removes the stale spools, then makes `work/<id>.lock` (held) and
/// `work/<id>/`. A short lock on `work/new.lock` makes the two steps one step for the targets of other processes.
fn make_spool(work: &Path) -> Result<(PathBuf, PathBuf, FileLock), BackupError> {
    private_work_root(work)?;
    let gate = lock_file(&work.join("new.lock"), false)?;
    gate.lock()?;
    let gate = FileLock::held(gate);
    remove_stale_spools(work)?;
    let mut random = [0_u8; SPOOL_ID_LEN / 2];
    getrandom::fill(&mut random).map_err(|_| BackupError::Random)?;
    let id = HEXLOWER.encode(&random);
    let lock_path = work.join(format!("{id}.lock"));
    let lock = lock_file(&lock_path, true)?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err(BackupError::Running),
        Err(TryLockError::Error(error)) => return Err(error.into()),
    }
    let lock = FileLock::held(lock);
    let dir = work.join(&id);
    DirBuilder::new().mode(0o700).create(&dir)?;
    drop(gate);
    Ok((dir, lock_path, lock))
}

impl S3Target {
    /// The target. `config` is the configuration of `backup.s3.*` (its prefix is the root); `work` is a private local
    /// directory (made 0700 when absent) that targets of other processes can share: this target makes its own spool in it
    /// and removes only that spool, and the spools of owners that are gone.
    ///
    /// # Errors
    /// `S3` with the code of the fault (`client` for a configuration that cannot make the pool prefix), `UnsafeTarget` for a
    /// `work` that is a link or that others can write, `Io`.
    pub fn new(
        config: S3Config,
        secret: Arc<dyn S3Secret>,
        clock: Arc<dyn ferrobase_data::Clock>,
        key: Arc<BackupKey>,
        work: &Path,
    ) -> Result<S3Target, BackupError> {
        let (dir, lock_path, lock) = make_spool(work)?;
        // From here the `Inner` is the owner of the spool; before it exists, a failure leaves a spool with a free lock,
        // which the next target removes.
        let spool = LocalBlobs::at(&dir.join("spool"))?;
        let pool_prefix = if config.prefix().is_empty() { "blobs".to_string() } else { format!("{}/blobs", config.prefix()) };
        let pool_config = S3Config::new(
            config.endpoint().as_str(),
            config.region(),
            config.bucket(),
            &pool_prefix,
            config.path_style(),
            config.access_key_id(),
        )
        .map_err(|_| BackupError::S3 { code: "client", status: None })?;
        let describe = config.identity().as_str().to_string();
        let objects = S3Blobs::new(config, secret.clone(), clock.clone()).map_err(s3_error)?.with_limits(S3Limits::default());
        let pool = S3Blobs::new(pool_config, secret, clock).map_err(s3_error)?.with_limits(S3Limits::default());
        Ok(S3Target { inner: Arc::new(Inner { objects, pool, key, spool, dir, lock_path, describe, _lock: lock }) })
    }

    /// One HEAD of the bucket (the probe of 1e-5).
    ///
    /// # Errors
    /// `S3` with the code of the fault.
    pub async fn probe(&self) -> Result<(), BackupError> {
        self.inner.objects.probe().await.map_err(s3_error)
    }
}

impl Inner {
    /// Seals the plain file `from` into a new temp file under the associated name `ad`; gives the temp file and the SHA-256
    /// and length of the PLAIN bytes. A set `cancel` ends the seal between two chunks.
    async fn sealed_temp(
        &self,
        ad: String,
        from: &Path,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<(TempBlob, [u8; 32], u64), BackupError> {
        let (temp, file) = self.spool.temp().await?;
        drop(file);
        let path = temp.path().ok_or(BackupError::Io(ErrorKind::Other))?.to_path_buf();
        let (key, from, cancel) = (self.key.clone(), from.to_path_buf(), cancel.cloned());
        // `seal_file` makes its output itself (`create_new`), so the empty file that the guard made is replaced at the same
        // path. The guard still removes the file on each path, and `seal_file` removes its own output when it fails.
        let sealing = ferrobase_spawn::spawn_blocking(move || {
            std::fs::remove_file(&path)?;
            match cancel {
                Some(cancel) => seal_file_until(&key, &ad, &from, &path, &cancel),
                None => seal_file(&key, &ad, &from, &path),
            }
        });
        let (hash, bytes) = join_error(sealing.await)?;
        Ok((temp, hash, bytes))
    }

    /// Downloads `object` of `store` and opens it straight into the new file `to` (the associated name `ad`): the sealed
    /// bytes pass through a bounded channel to the opener on a blocking thread, so no copy of the object is on a disk (a
    /// restore needs the space of its staging directory only, and never the system temp directory). At most
    /// [`FETCH_CHUNKS`] chunks wait in memory. A stream error, a stream longer than the sealed limit, and each error of the
    /// opener end the fetch, and the opener removes `to`.
    async fn fetch(
        &self,
        store: &S3Blobs,
        object: &ObjectName,
        ad: String,
        to: &Path,
        max_bytes: u64,
    ) -> Result<(String, u64), BackupError> {
        let mut stream = store.open_named(object).await.map_err(s3_error)?;
        let (sender, receiver) = tokio::sync::mpsc::channel(FETCH_CHUNKS);
        let (key, to) = (self.key.clone(), to.to_path_buf());
        let opening = ferrobase_spawn::spawn_blocking(move || {
            open_reader(&key, &ad, ChannelReader { receiver, current: None, offset: 0 }, &to, max_bytes)
        });
        let limit = sealed_limit(max_bytes);
        let pumped = async {
            let mut total = 0_u64;
            loop {
                let chunk = match stream.next_chunk().await {
                    Ok(Some(chunk)) => chunk,
                    Ok(None) => return Ok(()),
                    Err(error) => {
                        // The opener must not take a cut stream for its end; it gets an error, and the fetch the code.
                        let _ = sender.send(Err(())).await;
                        return Err(stream_error(&error));
                    }
                };
                total = total.saturating_add(chunk.len() as u64);
                if total > limit {
                    let _ = sender.send(Err(())).await;
                    return Err(BackupError::TooLarge);
                }
                // A closed channel: the opener ended with its own error, which the join gives.
                if sender.send(Ok(chunk)).await.is_err() {
                    return Ok(());
                }
            }
        }
        .await;
        drop(sender);
        let opened = join_error(opening.await.map(|opened| opened.map(|(hash, length)| (HEXLOWER.encode(&hash), length))));
        pumped?;
        opened
    }

    /// The bytes of a small plain or sealed object, at most `max`; `None` when it does not exist.
    async fn read_small(&self, object: &ObjectName, max: u64) -> Result<Option<Vec<u8>>, BackupError> {
        let mut stream = match self.objects.open_named(object).await {
            Ok(stream) => stream,
            Err(S3Error::NotFound) => return Ok(None),
            Err(error) => return Err(s3_error(error)),
        };
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next_chunk().await.map_err(|error| stream_error(&error))? {
            if (bytes.len() + chunk.len()) as u64 > max {
                return Err(BackupError::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(Some(bytes))
    }

    fn set_object(set: &SetId, name: &str) -> Result<ObjectName, BackupError> {
        object_name(&format!("sets/{}/{name}", set.as_str()))
    }

    async fn put_set_file(&self, set: &SetId, name: &str, from: &Path, expect: &FileSum) -> Result<(), BackupError> {
        if !set_file_name_is_valid(name) {
            return Err(BackupError::BadName);
        }
        let object = Inner::set_object(set, name)?;
        let (temp, hash, bytes) = self.sealed_temp(format!("{}/{name}", set.as_str()), from, None).await?;
        // The facts of the manifest come from an earlier read of the work file: a file that changed since is not stored.
        if HEXLOWER.encode(&hash) != expect.sha256 || bytes != expect.bytes {
            temp.discard().await;
            return Err(BackupError::FileChanged);
        }
        self.objects.put_named(&object, temp).await.map_err(s3_error)
    }

    async fn put_seal(&self, set: &SetId, text: &str) -> Result<(), BackupError> {
        let object = Inner::set_object(set, "seal")?;
        let (temp, mut file) = self.spool.temp().await?;
        file.write_all(text.as_bytes()).await?;
        file.flush().await?;
        file.sync_all().await?;
        drop(file);
        self.objects.put_named(&object, temp).await.map_err(s3_error)
    }

    async fn get_set_file(&self, set: &SetId, name: &str, to: &Path, max_bytes: u64) -> Result<(String, u64), BackupError> {
        if !set_file_name_is_valid(name) {
            return Err(BackupError::BadName);
        }
        let object = Inner::set_object(set, name)?;
        self.fetch(&self.objects, &object, format!("{}/{name}", set.as_str()), to, max_bytes).await
    }

    async fn get_seal(&self, set: &SetId) -> Result<Option<String>, BackupError> {
        let object = Inner::set_object(set, "seal")?;
        match self.read_small(&object, SEAL_READ_MAX).await? {
            Some(bytes) => String::from_utf8(bytes).map(Some).map_err(|_| BackupError::Tampered),
            None => Ok(None),
        }
    }

    async fn get_manifest_stored(&self, set: &SetId) -> Result<Vec<u8>, BackupError> {
        let object = Inner::set_object(set, "manifest.json")?;
        let limit = sealed_limit(MANIFEST_MAX_BYTES as u64);
        self.read_small(&object, limit).await?.ok_or(BackupError::Io(ErrorKind::NotFound))
    }

    async fn get_owner(&self) -> Result<Option<String>, BackupError> {
        let object = object_name("owner")?;
        let Some(stored) = self.read_small(&object, sealed_limit(OWNER_MAX_BYTES)).await? else { return Ok(None) };
        let plain = open_bytes(&self.key, "owner", &stored, OWNER_MAX_PLAIN)?;
        let text = String::from_utf8(plain).map_err(|_| BackupError::Tampered)?;
        if is_owner_id(&text) { Ok(Some(text)) } else { Err(BackupError::Tampered) }
    }

    async fn put_owner(&self, owner_id: &str) -> Result<(), BackupError> {
        if !is_owner_id(owner_id) {
            return Err(BackupError::BadName);
        }
        let (plain, mut file) = self.spool.temp().await?;
        file.write_all(owner_id.as_bytes()).await?;
        file.flush().await?;
        file.sync_all().await?;
        drop(file);
        let path = plain.path().ok_or(BackupError::Io(ErrorKind::Other))?.to_path_buf();
        let sealed = self.sealed_temp("owner".to_string(), &path, None).await;
        plain.discard().await;
        let (temp, _, _) = sealed?;
        // Create-only (`If-None-Match: *`): of two deployments that claim an empty prefix at once, the service stores one.
        match self.objects.put_named_new(&object_name("owner")?, temp).await {
            Ok(()) => Ok(()),
            Err(S3Error::AlreadyExists) => match self.get_owner().await? {
                Some(owner) if owner == owner_id => Ok(()),
                Some(_) => Err(BackupError::OtherOwner),
                None => Err(BackupError::Io(ErrorKind::NotFound)),
            },
            Err(error) => Err(s3_error(error)),
        }
    }

    async fn sets(&self) -> Result<Vec<(SetId, bool)>, BackupError> {
        let mut found: BTreeMap<SetId, bool> = BTreeMap::new();
        let mut after: Option<String> = None;
        let mut pages = 0_usize;
        let mut strays = 0_u64;
        loop {
            // A service that lists for ever (or a bucket that is far too large) is an error, not a loop.
            if pages == SETS_MAX_PAGES {
                warn_strays(strays);
                return Err(BackupError::S3 { code: "bad_answer", status: None });
            }
            pages += 1;
            let (page, more) = match self.objects.list("sets/", after.as_deref(), LIST_PAGE).await {
                Ok(listed) => listed,
                Err(error) => {
                    warn_strays(strays);
                    return Err(s3_error(error));
                }
            };
            for (name, _) in &page {
                match set_and_file(name.as_str()) {
                    Some((id, file)) => {
                        let sealed = found.entry(id).or_insert(false);
                        *sealed = *sealed || file == "seal";
                    }
                    None => strays += 1,
                }
            }
            match page.last() {
                Some((last, _)) if more => after = Some(last.as_str().to_string()),
                _ => break,
            }
        }
        warn_strays(strays);
        Ok(found.into_iter().collect())
    }

    async fn delete_set(&self, set: &SetId) -> Result<(), BackupError> {
        // The seal goes first, so a set that is half deleted never counts.
        self.objects.delete_named(&Inner::set_object(set, "seal")?).await.map_err(s3_error)?;
        let under = format!("sets/{}/", set.as_str());
        let mut after: Option<String> = None;
        loop {
            let (page, more) = self.objects.list(&under, after.as_deref(), LIST_PAGE).await.map_err(s3_error)?;
            for (name, _) in &page {
                self.objects.delete_named(name).await.map_err(s3_error)?;
            }
            match page.last() {
                Some((last, _)) if more => after = Some(last.as_str().to_string()),
                _ => break,
            }
        }
        Ok(())
    }

    /// The object of the pool store for the blob `hash`: a name that is a MAC of the hash, never the hash.
    fn pool_object_of(&self, hash: &str) -> Result<ObjectName, BackupError> {
        pool_object(&self.pool_name(hash)?)
    }

    fn pool_name(&self, hash: &str) -> Result<String, BackupError> {
        pool_name_with(&self.key, hash)
    }

    async fn pool_has(&self, hash: &str) -> Result<bool, BackupError> {
        self.pool.exists_named(&self.pool_object_of(hash)?).await.map_err(s3_error)
    }

    async fn pool_put(&self, hash: &str, from: &Path, cancel: &Arc<AtomicBool>) -> Result<(), BackupError> {
        let object = self.pool_object_of(hash)?;
        let (temp, sealed_hash, _) = self.sealed_temp(format!("blob/{hash}"), from, Some(cancel)).await?;
        // The caller checked the hash; a file that changed since is not stored under a name that is not its own.
        if HEXLOWER.encode(&sealed_hash) != hash {
            temp.discard().await;
            return Err(BackupError::FileChanged);
        }
        // The upload reads the flag between its chunks and its parts: a stop waits for one chunk.
        let stored = self.pool.put_named_until(&object, temp, cancel.clone()).await;
        if cancel.load(Ordering::SeqCst) && stored.is_err() {
            return Err(BackupError::Cancelled);
        }
        stored.map_err(s3_error)
    }

    async fn pool_get(&self, hash: &str, to: &Path, max_bytes: u64) -> Result<(String, u64), BackupError> {
        let object = self.pool_object_of(hash)?;
        self.fetch(&self.pool, &object, format!("blob/{hash}"), to, max_bytes).await
    }

    async fn pool_page(&self, after: Option<&str>) -> Result<Vec<String>, BackupError> {
        let mut start = match after {
            Some(after) => Some(pool_object(after)?),
            None => None,
        };
        let mut strays = 0_u64;
        for _ in 0..SETS_MAX_PAGES {
            let (page, more) = match self.pool.list("sha256/", start.as_ref().map(ObjectName::as_str), LIST_PAGE).await {
                Ok(listed) => listed,
                Err(error) => {
                    warn_strays(strays);
                    return Err(s3_error(error));
                }
            };
            let mut names = Vec::with_capacity(page.len());
            for (object, _) in &page {
                match pool_name_of_object(object.as_str()) {
                    Some(name) => names.push(name.to_string()),
                    None => strays += 1,
                }
            }
            // An empty answer is the end of the pool only when the list has no more: a page of strays goes on.
            match page.last() {
                Some((last, _)) if names.is_empty() && more => start = Some(last.clone()),
                _ => {
                    warn_strays(strays);
                    return Ok(names);
                }
            }
        }
        warn_strays(strays);
        Err(BackupError::S3 { code: "bad_answer", status: None })
    }

    async fn pool_delete(&self, name: &str) -> Result<(), BackupError> {
        self.pool.delete_named(&pool_object(name)?).await.map_err(s3_error)
    }
}

impl Target for S3Target {
    fn describe(&self) -> String {
        self.inner.describe.clone()
    }

    fn encrypted(&self) -> bool {
        true
    }

    fn put_set_file<'a>(&'a self, set: &'a SetId, name: &'a str, from: &'a Path, expect: &'a FileSum) -> TargetFuture<'a, ()> {
        Box::pin(self.inner.put_set_file(set, name, from, expect))
    }

    fn put_seal<'a>(&'a self, set: &'a SetId, text: &'a str) -> TargetFuture<'a, ()> {
        Box::pin(self.inner.put_seal(set, text))
    }

    fn get_set_file<'a>(&'a self, set: &'a SetId, name: &'a str, to: &'a Path, max_bytes: u64) -> TargetFuture<'a, (String, u64)> {
        Box::pin(self.inner.get_set_file(set, name, to, max_bytes))
    }

    fn get_seal<'a>(&'a self, set: &'a SetId) -> TargetFuture<'a, Option<String>> {
        Box::pin(self.inner.get_seal(set))
    }

    fn get_manifest_stored<'a>(&'a self, set: &'a SetId) -> TargetFuture<'a, Vec<u8>> {
        Box::pin(self.inner.get_manifest_stored(set))
    }

    fn get_owner<'a>(&'a self) -> TargetFuture<'a, Option<String>> {
        Box::pin(self.inner.get_owner())
    }

    fn put_owner<'a>(&'a self, owner: &'a str) -> TargetFuture<'a, ()> {
        Box::pin(self.inner.put_owner(owner))
    }

    fn sets<'a>(&'a self) -> TargetFuture<'a, Vec<(SetId, bool)>> {
        Box::pin(self.inner.sets())
    }

    fn delete_set<'a>(&'a self, set: &'a SetId) -> TargetFuture<'a, ()> {
        Box::pin(self.inner.delete_set(set))
    }

    fn pool_has<'a>(&'a self, hash: &'a str) -> TargetFuture<'a, bool> {
        Box::pin(self.inner.pool_has(hash))
    }

    fn pool_put<'a>(&'a self, hash: &'a str, from: &'a Path, cancel: &'a Arc<AtomicBool>) -> TargetFuture<'a, ()> {
        Box::pin(self.inner.pool_put(hash, from, cancel))
    }

    fn pool_get<'a>(&'a self, hash: &'a str, to: &'a Path, max_bytes: u64) -> TargetFuture<'a, (String, u64)> {
        Box::pin(self.inner.pool_get(hash, to, max_bytes))
    }

    fn pool_page<'a>(&'a self, after: Option<&'a str>) -> TargetFuture<'a, Vec<String>> {
        Box::pin(self.inner.pool_page(after))
    }

    fn pool_delete<'a>(&'a self, name: &'a str) -> TargetFuture<'a, ()> {
        Box::pin(self.inner.pool_delete(name))
    }

    fn pool_name_of(&self, hash: &str) -> Result<String, BackupError> {
        self.inner.pool_name(hash)
    }

    fn pool_namer(&self) -> PoolNamer {
        let key = self.inner.key.clone();
        Arc::new(move |hash| pool_name_with(&key, hash))
    }

    fn work_dir(&self) -> &Path {
        &self.inner.dir
    }

    fn key_check(&self) -> Option<String> {
        Some(self.inner.key.check_hex())
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    /// A child that holds a copy of the descriptor does not keep the lock of a spool after the drop. A child that
    /// another thread spawns holds such a copy until its exec; here the copy stays until the kill.
    #[test]
    fn a_child_with_a_copy_does_not_keep_the_spool_lock() {
        let base = ferrobase_testlog::private_tempdir();
        std::fs::set_permissions(base.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let work = base.path().join("work");
        let (_dir, lock_path, lock) = super::make_spool(&work).unwrap();
        let child = ferrobase_testlog::ChildWithCopy::start(&lock);
        drop(lock);
        let again = super::lock_file(&lock_path, false).unwrap().try_lock().map_err(|error| error.to_string());
        drop(child);
        assert_eq!(again, Ok(()), "the copy of the descriptor in the child kept the spool lock after the drop");
    }
}
