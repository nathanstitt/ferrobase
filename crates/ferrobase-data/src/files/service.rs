//! The `Files` service (part 1e-2, spec 6.1): uploads to the local blob store, the rows of `_files`, the sweep of
//! blobs and the trim of unattached files.
//!
//! No log line holds a name or bytes.
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::database::Database;
use crate::files::{
    BlobStore, BlobStream, ByteRange, FileRecord, FileUrlKey, FilesAnswer, FilesOp, LocalBlobs, NewFile, check_name, sniff,
};
use crate::names::{UserId, new_ulid};
use crate::session::DbError;

/// The bytes of an upload that the type sniff reads.
const SNIFF_BYTES: usize = 8 * 1024;

/// The hashes of the trash that one page of the sweep reads.
const SWEEP_PAGE: usize = 100;

/// The limits of the service.
#[derive(Debug, Clone)]
pub struct FileLimits {
    /// The most bytes of one upload.
    pub max_upload_bytes: u64,
    /// The life of a signed URL.
    pub url_life: Duration,
    /// How long an unattached file stays.
    pub unattached: Duration,
}

/// What a client says of an upload.
pub struct PutFile<'a> {
    /// The user who uploads; none for server code.
    pub owner: Option<&'a UserId>,
    /// The name of the file.
    pub name: &'a str,
    /// The type that the client claims.
    pub claimed_type: Option<&'a str>,
}

/// Why an upload failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PutError {
    /// The body is over the limit.
    TooLarge {
        /// The limit, in bytes.
        limit: u64,
    },
    /// The body stopped with an error.
    Cut,
    /// The name is not good.
    Invalid(String),
    /// The disk or the quota of the store is full.
    NoSpace,
    /// The disk or the database failed.
    Storage(String),
    /// The app is in read-only mode (plan 9-1, ruling 14): no row was made.
    ReadOnly,
}

/// A local copy of the bytes of a blob, for a decode. The temp file goes with the value.
#[derive(Debug)]
pub struct SourceCopy {
    /// The copy, open for reading from its start.
    pub file: std::fs::File,
    _temp: crate::files::TempBlob,
}

/// Why no copy was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceError {
    /// The file is larger than the limit (its row says so: no byte was read).
    TooLarge,
    /// The blob is not in the store.
    Missing,
    /// The store or the disk failed, or the store gave bytes that are not the bytes of the row (the kind of the error only).
    Store(std::io::ErrorKind),
}

/// What a trim removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilesTrim {
    /// The unattached rows that went.
    pub rows: usize,
    /// The blobs that went.
    pub blobs: usize,
}

/// The hashes of the uploads in flight (each with the count of its uploads) and the hashes that the sweep works on.
///
/// The lock is held for a map update only, never across a database call or a file call. The atomicity of ruling 13
/// (the check, the delete and the trash row of a sweep against a new upload of the same hash) comes from `sweeping`:
/// the sweep marks the hash under the lock, after it saw that no upload holds it, and the guard of a new upload waits
/// (on a blocking thread) until the mark is gone.
struct PendingSet {
    state: Mutex<PendingState>,
    done: Condvar,
    /// The count of uploads that had to wait for the mark of a sweep (`Files::mark_waits`).
    #[cfg(feature = "test-support")]
    waits: tokio::sync::watch::Sender<u64>,
}

impl Default for PendingSet {
    fn default() -> PendingSet {
        PendingSet {
            state: Mutex::new(PendingState::default()),
            done: Condvar::new(),
            #[cfg(feature = "test-support")]
            waits: tokio::sync::watch::channel(0).0,
        }
    }
}

#[derive(Default)]
struct PendingState {
    uploads: HashMap<String, usize>,
    sweeping: HashSet<String>,
}

type Pending = Arc<PendingSet>;

impl PendingSet {
    fn state(&self) -> MutexGuard<'_, PendingState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Marks `hash` as swept; false when an upload holds it or another sweep has marked it.
    fn start_sweep(&self, hash: &str) -> bool {
        let mut state = self.state();
        if state.uploads.contains_key(hash) {
            return false;
        }
        state.sweeping.insert(hash.to_string())
    }

    fn end_sweep(&self, hash: &str) {
        self.state().sweeping.remove(hash);
        self.done.notify_all();
    }
}

/// The mark of a sweep on a hash; the drop clears it, also when the sweep panics.
struct SweepMark {
    pending: Pending,
    hash: String,
}

impl Drop for SweepMark {
    fn drop(&mut self) {
        self.pending.end_sweep(&self.hash);
    }
}

/// A hash in the pending set; the drop takes it out, on each path of an upload. The drop only updates the map.
struct PendingGuard {
    pending: Pending,
    hash: String,
}

impl PendingGuard {
    /// Blocks while the sweep works on `hash`: call it on a blocking thread.
    fn new(pending: &Pending, hash: String) -> PendingGuard {
        let mut state = pending.state();
        #[cfg(feature = "test-support")]
        if state.sweeping.contains(&hash) {
            // Counted before the wait, so a test that sees the count knows that the upload is held.
            pending.waits.send_modify(|count| *count += 1);
        }
        while state.sweeping.contains(&hash) {
            state = pending.done.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        *state.uploads.entry(hash.clone()).or_insert(0) += 1;
        drop(state);
        PendingGuard { pending: pending.clone(), hash }
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        let mut state = self.pending.state();
        if let Some(count) = state.uploads.get_mut(&self.hash) {
            *count -= 1;
            if *count == 0 {
                state.uploads.remove(&self.hash);
            }
        }
    }
}

/// What the sweep did with one hash.
enum Step {
    Skipped,
    /// The delete ended in a time-out or a connect error: the run stops.
    Unreachable,
    Kept,
    Deleted(bool),
}

/// The files of one database: the blobs in a store (the local disk, or another) and the rows in `_files`.
pub struct Files {
    database: Arc<Database>,
    /// The local area of the temp files of uploads: under `<root>/tmp`, also when the store is not the local one.
    temp_area: LocalBlobs,
    /// The store that holds the blobs.
    store: Arc<dyn BlobStore>,
    pending: Pending,
    /// Held for a whole sweep: one sweep at a time, so no sweep clears the mark that another needs.
    sweep_lock: tokio::sync::Mutex<()>,
    /// The count of sweeps that had to wait for `sweep_lock` (`Files::sweep_waits`).
    #[cfg(feature = "test-support")]
    sweep_waits: tokio::sync::watch::Sender<u64>,
    key: Arc<dyn FileUrlKey>,
    limits: FileLimits,
    origin: String,
    /// The origin of the listener, set once after it binds ([`Files::bind_origin`]); it replaces `origin`.
    bound_origin: std::sync::OnceLock<String>,
    /// The uploads that run at one time in the process: the upload route and the `files` of server code take one each.
    upload_slots: Arc<tokio::sync::Semaphore>,
}

/// The uploads at one time in a service that was not given a count (`files.uploads` has the same default).
const DEFAULT_UPLOAD_SLOTS: usize = 64;

fn storage_error(error: &DbError) -> PutError {
    if error.code == "read_only" {
        return PutError::ReadOnly;
    }
    PutError::Storage(format!("the file store failed ({})", error.code))
}

fn io_error(error: &std::io::Error) -> PutError {
    if matches!(error.kind(), std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded) {
        return PutError::NoSpace;
    }
    PutError::Storage(format!("the file store failed ({})", error.kind()))
}

/// Writes the whole blob to `file` and checks it against its row. A body that ends early, runs long or has other bytes is a
/// store error: a decoder error must only ever be about the bytes of the file, because a failed decode is recorded for good.
async fn copy_source(stream: &mut BlobStream, mut file: tokio::fs::File, record: &FileRecord) -> Result<(), SourceError> {
    let store_error = |error: &std::io::Error| SourceError::Store(error.kind());
    let mut hasher = Sha256::new();
    let mut count = 0_u64;
    while let Some(chunk) = stream.next_chunk().await.map_err(|error| store_error(&error))? {
        count = count.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
        // The row is within `max_bytes` (the caller checked it), so a body over the row is a store that lies, not a large file.
        if count > record.size {
            return Err(SourceError::Store(std::io::ErrorKind::InvalidData));
        }
        hasher.update(&chunk);
        file.write_all(&chunk).await.map_err(|error| store_error(&error))?;
    }
    if count != record.size {
        return Err(SourceError::Store(std::io::ErrorKind::UnexpectedEof));
    }
    if data_encoding::HEXLOWER.encode(&hasher.finalize()) != record.hash {
        return Err(SourceError::Store(std::io::ErrorKind::InvalidData));
    }
    file.flush().await.map_err(|error| store_error(&error))?;
    file.sync_all().await.map_err(|error| store_error(&error))
}

fn db_failed(what: &str) -> DbError {
    DbError { code: "storage", message: format!("a {what} task failed"), field: None, reason: None }
}

impl Files {
    /// Opens the service on the directory `root` (made when needed; the temp files of a crash go).
    ///
    /// # Errors
    /// The directories cannot be made.
    pub fn open(
        root: &Path,
        database: Arc<Database>,
        key: Arc<dyn FileUrlKey>,
        limits: FileLimits,
        origin: String,
    ) -> std::io::Result<Files> {
        let temp_area = LocalBlobs::at(root)?;
        // No upload of this service runs yet, so the files of `tmp` are the leftovers of a crash.
        temp_area.clean_tmp()?;
        Ok(Files {
            database,
            store: Arc::new(temp_area.clone()),
            temp_area,
            pending: Pending::default(),
            sweep_lock: tokio::sync::Mutex::new(()),
            #[cfg(feature = "test-support")]
            sweep_waits: tokio::sync::watch::Sender::new(0),
            key,
            limits,
            origin,
            bound_origin: std::sync::OnceLock::new(),
            upload_slots: Arc::new(tokio::sync::Semaphore::new(DEFAULT_UPLOAD_SLOTS)),
        })
    }

    /// The service with `store` for the blobs (the default is the `LocalBlobs` of `root`). Call it before the service is shared.
    #[must_use]
    pub fn with_store(mut self, store: Arc<dyn BlobStore>) -> Files {
        self.store = store;
        self
    }

    /// The store of the blobs.
    #[must_use]
    pub fn store(&self) -> &Arc<dyn BlobStore> {
        &self.store
    }

    /// Holds the sweep: no blob of the trash is deleted while the guard lives (1e-6 ruling 14). A sweep that starts
    /// during the hold waits for it.
    pub async fn hold_sweeps(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.sweep_lock.lock().await
    }

    /// The local area of temp files (`<root>/tmp`), also with an S3 store.
    #[must_use]
    pub fn temp_area(&self) -> &LocalBlobs {
        &self.temp_area
    }

    /// The count of uploads that had to wait for the mark of a sweep (`PendingGuard::new` found the hash in `sweeping`),
    /// counted before the wait.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn mark_waits(&self) -> tokio::sync::watch::Receiver<u64> {
        self.pending.waits.subscribe()
    }

    /// The count of sweeps that had to wait for another sweep or for a hold of the sweeps ([`Files::hold_sweeps`]),
    /// counted before the wait.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn sweep_waits(&self) -> tokio::sync::watch::Receiver<u64> {
        self.sweep_waits.subscribe()
    }

    /// The service with `count` uploads at one time in the process (`files.uploads`). Call it before the service is shared.
    #[must_use]
    pub fn with_upload_slots(mut self, count: usize) -> Files {
        self.upload_slots = Arc::new(tokio::sync::Semaphore::new(count));
        self
    }

    /// A slot for one upload, or `None` when the process runs the most uploads. The drop gives the slot back, also when the
    /// upload is dropped. The callers (the upload route, `files.put` of server code) take it before they read a body.
    #[must_use]
    pub fn upload_slot(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.upload_slots.clone().try_acquire_owned().ok()
    }

    /// Runs a database op on a blocking thread.
    pub(super) async fn run(&self, op: FilesOp) -> Result<FilesAnswer, DbError> {
        let database = self.database.clone();
        ferrobase_spawn::spawn_blocking(move || database.files(op)).await.map_err(|_| db_failed("database"))?
    }

    /// Stores an upload: streams `body` to a temp file with its SHA-256, then makes the blob and the row.
    ///
    /// # Errors
    /// [`PutError`]; a failed upload leaves no temp file and no row.
    pub async fn put(
        &self,
        put: PutFile<'_>,
        body: tokio::sync::mpsc::Receiver<Result<bytes::Bytes, std::io::Error>>,
    ) -> Result<FileRecord, PutError> {
        self.put_limited(put, body, None).await
    }

    /// [`Files::put`] with the limit `min(limit, max_upload_bytes)`: a caller that has a limit of its own (the `maxBytes` of a
    /// field) gives it as `limit`; `None` leaves the limit of the service.
    ///
    /// # Errors
    /// [`PutError`]; a failed upload leaves no temp file and no row.
    pub async fn put_limited(
        &self,
        put: PutFile<'_>,
        body: tokio::sync::mpsc::Receiver<Result<bytes::Bytes, std::io::Error>>,
        limit: Option<u64>,
    ) -> Result<FileRecord, PutError> {
        check_name(put.name).map_err(PutError::Invalid)?;
        let (temp, file) = self.temp_area.temp().await.map_err(|error| io_error(&error))?;
        let mut slot = Some(temp);
        let result = self.store_upload(put, body, file, &mut slot, limit).await;
        if let Some(temp) = slot {
            // An error path: delete the temp file on a blocking thread before the answer. A cancelled future uses the drop.
            temp.discard().await;
        }
        result
    }

    /// Starts the hash in the pending set and puts its intent in the trash, both on a blocking thread.
    async fn start_hash(&self, hash: String) -> Result<PendingGuard, DbError> {
        let database = self.database.clone();
        let pending = self.pending.clone();
        ferrobase_spawn::spawn_blocking(move || {
            // The hash is pending before its intent, so that no sweep deletes the blob between the rename and the row.
            let guard = PendingGuard::new(&pending, hash.clone());
            database.files(FilesOp::Intent { hash })?;
            Ok(guard)
        })
        .await
        .map_err(|_| db_failed("database"))?
    }

    async fn store_upload(
        &self,
        put: PutFile<'_>,
        mut body: tokio::sync::mpsc::Receiver<Result<bytes::Bytes, std::io::Error>>,
        mut file: tokio::fs::File,
        slot: &mut Option<crate::files::TempBlob>,
        caller_limit: Option<u64>,
    ) -> Result<FileRecord, PutError> {
        let limit = caller_limit.map_or(self.limits.max_upload_bytes, |own| own.min(self.limits.max_upload_bytes));
        let mut hasher = Sha256::new();
        let mut head: Vec<u8> = Vec::with_capacity(SNIFF_BYTES);
        let mut size = 0_u64;
        while let Some(item) = body.recv().await {
            let chunk = item.map_err(|_| PutError::Cut)?;
            size = size.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
            if size > limit {
                return Err(PutError::TooLarge { limit });
            }
            hasher.update(&chunk);
            let room = SNIFF_BYTES.saturating_sub(head.len());
            head.extend_from_slice(&chunk[..chunk.len().min(room)]);
            file.write_all(&chunk).await.map_err(|error| io_error(&error))?;
        }
        file.flush().await.map_err(|error| io_error(&error))?;
        file.sync_all().await.map_err(|error| io_error(&error))?;
        drop(file);
        let hash = data_encoding::HEXLOWER.encode(&hasher.finalize());

        let _pending = self.start_hash(hash.clone()).await.map_err(|error| storage_error(&error))?;
        let Some(temp) = slot.take() else { return Err(PutError::Storage("the file store lost the temp file".to_string())) };
        self.store.put(&hash, temp).await.map_err(|error| io_error(&error))?;
        let id = self.new_id().map_err(|error| storage_error(&error))?;
        let new =
            NewFile { id, hash, size, file_type: sniff(&head, put.claimed_type), name: put.name.to_string(), owner: put.owner.cloned() };
        match self.run(FilesOp::Create(new)).await.map_err(|error| storage_error(&error))? {
            FilesAnswer::Created(record) => Ok(record),
            _ => Err(PutError::Storage("the file store gave a wrong answer".to_string())),
        }
    }

    /// The row of a file.
    ///
    /// # Errors
    /// The database failed.
    pub fn get(&self, id: &str) -> Result<Option<FileRecord>, DbError> {
        match self.database.files(FilesOp::Get { id: id.to_string() })? {
            FilesAnswer::Found(record) => Ok(record),
            _ => Err(db_failed("file")),
        }
    }

    /// A new unattached row of the blob of `record`, with a new id and the hash, size, type, name and owner of the row of
    /// `record.id`. One writer op reads the source row and inserts the new row, so a blob is named by a row at each time: the
    /// sweep deletes only a hash that no row names.
    ///
    /// # Errors
    /// `not_found` when the source row is gone; `storage` when the database fails.
    pub fn duplicate(&self, record: &FileRecord) -> Result<FileRecord, DbError> {
        self.duplicate_owned(record, None)
    }

    /// As [`Files::duplicate`], but the new row is `owner`'s (plan dav-2, Task 9): a user who copies a file that another
    /// user owns gets a file of their own, which the attach check of a write as that user takes.
    ///
    /// # Errors
    /// `not_found` when the source row is gone; `storage` when the database fails.
    pub fn duplicate_for(&self, record: &FileRecord, owner: &UserId) -> Result<FileRecord, DbError> {
        self.duplicate_owned(record, Some(owner.as_str().to_string()))
    }

    fn duplicate_owned(&self, record: &FileRecord, owner: Option<String>) -> Result<FileRecord, DbError> {
        let id = self.new_id()?;
        match self.database.files(FilesOp::Duplicate { source: record.id.clone(), id, owner })? {
            FilesAnswer::Created(copy) => Ok(copy),
            _ => Err(db_failed("file")),
        }
    }

    /// A new id for a row of `_files`: from the seed of a test database, else a ULID of the clock and random bytes.
    fn new_id(&self) -> Result<String, DbError> {
        if let Some(seed) = self.database.seed() {
            return Ok(seed.writer_id());
        }
        let now = u64::try_from(self.now_ms()).unwrap_or(0);
        let mut random = [0_u8; 10];
        getrandom::fill(&mut random).map_err(|_| db_failed("random"))?;
        Ok(new_ulid(now, random))
    }

    /// Opens the bytes of a file, or one range of them.
    ///
    /// # Errors
    /// The blob cannot be opened.
    pub async fn open_blob(&self, record: &FileRecord, range: Option<ByteRange>) -> std::io::Result<BlobStream> {
        self.store.open(&record.hash, range).await
    }

    /// Deletes the row of an unattached file; its blob goes at the next sweep.
    ///
    /// # Errors
    /// `not_found` for no row, `conflict` for an attached file.
    pub fn delete_unattached(&self, id: &str) -> Result<(), DbError> {
        self.database.files(FilesOp::DeleteUnattached { id: id.to_string() }).map(|_| ())
    }

    /// Deletes each blob in the trash that no row names and no upload in flight needs. Gives the count of blobs deleted.
    /// A delete that ends in a time-out or a connect error stops the run: the store does not answer, so each other delete
    /// would wait for its own limit. The trash rows stay for the next sweep.
    ///
    /// # Errors
    /// The database failed. A blob that cannot be deleted is logged and skipped; the next sweep tries it again.
    pub async fn sweep(&self) -> Result<usize, DbError> {
        let _one_at_a_time = match self.sweep_lock.try_lock() {
            Ok(guard) => guard,
            Err(_) => {
                #[cfg(feature = "test-support")]
                self.sweep_waits.send_modify(|count| *count += 1);
                self.sweep_lock.lock().await
            }
        };
        let mut deleted = 0;
        // A skipped hash stays in the trash: the page grows by the skipped hashes, so the loop ends.
        let mut skipped: HashSet<String> = HashSet::new();
        loop {
            let limit = SWEEP_PAGE + skipped.len();
            let FilesAnswer::Hashes(page) = self.run(FilesOp::TrashPage { limit }).await? else { return Err(db_failed("sweep")) };
            let fresh: Vec<String> = page.into_iter().filter(|hash| !skipped.contains(hash)).collect();
            if fresh.is_empty() {
                return Ok(deleted);
            }
            for hash in fresh {
                match self.sweep_one(hash.clone()).await? {
                    Step::Skipped => {
                        skipped.insert(hash);
                    }
                    Step::Unreachable => {
                        tracing::warn!(
                            event = "files_sweep_stopped",
                            "files_sweep_stopped: the store did not answer; the trash stays for the next sweep"
                        );
                        return Ok(deleted);
                    }
                    Step::Kept | Step::Deleted(false) => {}
                    Step::Deleted(true) => deleted += 1,
                }
            }
        }
    }

    /// One hash of the trash. The sweep marks the hash while the check, the delete of the store and the trash row run (the
    /// mark spans the await of the delete), and the guard of a new upload of the hash waits for the mark on its blocking
    /// thread (see [`PendingSet`]); no lock is held across an await. The mark is cleared at the end, also at a cancel.
    async fn sweep_one(&self, hash: String) -> Result<Step, DbError> {
        // A short `std` lock that only updates a map: fine on a worker.
        if !self.pending.start_sweep(&hash) {
            return Ok(Step::Skipped);
        }
        let _mark = SweepMark { pending: self.pending.clone(), hash: hash.clone() };
        let FilesAnswer::InUse(in_use) = self.run(FilesOp::HashInUse { hash: hash.clone() }).await? else {
            return Err(db_failed("sweep"));
        };
        let step = if in_use {
            Step::Kept
        } else {
            match self.store.delete(&hash).await {
                Ok(gone) => Step::Deleted(gone),
                Err(error) => {
                    // The trash row stays, so that the next sweep tries again; one bad blob does not stop the others,
                    // but a store that does not answer stops the run.
                    tracing::warn!(%hash, kind = ?error.kind(), "a blob cannot be deleted");
                    let unreachable = matches!(error.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::ConnectionRefused);
                    return Ok(if unreachable { Step::Unreachable } else { Step::Skipped });
                }
            }
        };
        self.run(FilesOp::TrashDone { hash }).await?;
        Ok(step)
    }

    /// Deletes each unattached file that is older than the limit, then sweeps the trash.
    ///
    /// # Errors
    /// The database failed or a blob cannot be deleted.
    pub async fn trim(&self) -> Result<FilesTrim, DbError> {
        let life = i64::try_from(self.limits.unattached.as_millis()).unwrap_or(i64::MAX);
        let before = self.now_ms().saturating_sub(life);
        let FilesAnswer::Trimmed(rows) = self.run(FilesOp::Trim { before }).await? else { return Err(db_failed("trim")) };
        let blobs = self.sweep().await?;
        Ok(FilesTrim { rows, blobs })
    }

    /// The thumbnail of `hash` at `size` (`FilesOp::ThumbGet`, on a blocking thread): its hash and length.
    ///
    /// # Errors
    /// The database failed.
    pub async fn thumb(&self, hash: &str, size: &str) -> Result<Option<Option<(String, u64)>>, DbError> {
        match self.run(FilesOp::ThumbGet { hash: hash.to_string(), size: size.to_string() }).await? {
            FilesAnswer::Thumb(answer) => Ok(answer),
            _ => Err(db_failed("thumbnail")),
        }
    }

    /// Stores `webp` as a blob and records it as the thumbnail of `hash` at `size`. Gives the hash and the length of the
    /// recorded thumbnail, or `None` when no file row names `hash` any longer (the blob then goes at the next sweep).
    ///
    /// # Errors
    /// `PutError::Storage` when the disk, the store or the database failed.
    pub async fn put_thumb(&self, hash: &str, size: &str, webp: Vec<u8>) -> Result<Option<(String, u64)>, PutError> {
        let (temp, file) = self.temp_area.temp().await.map_err(|error| io_error(&error))?;
        let mut slot = Some(temp);
        let result = self.store_thumb(hash, size, &webp, file, &mut slot).await;
        if let Some(temp) = slot {
            // An error path: delete the temp file on a blocking thread before the answer. A cancelled future uses the drop.
            temp.discard().await;
        }
        result
    }

    async fn store_thumb(
        &self,
        hash: &str,
        size: &str,
        webp: &[u8],
        mut file: tokio::fs::File,
        slot: &mut Option<crate::files::TempBlob>,
    ) -> Result<Option<(String, u64)>, PutError> {
        file.write_all(webp).await.map_err(|error| io_error(&error))?;
        file.flush().await.map_err(|error| io_error(&error))?;
        file.sync_all().await.map_err(|error| io_error(&error))?;
        drop(file);
        let thumb_hash = data_encoding::HEXLOWER.encode(&Sha256::digest(webp));
        let length = u64::try_from(webp.len()).unwrap_or(u64::MAX);

        // The hash is pending from before the put to after the row: `HashInUse` sees written rows only, so without the guard
        // a sweep could delete the blob in between.
        let _pending = self.start_hash(thumb_hash.clone()).await.map_err(|error| storage_error(&error))?;
        let Some(temp) = slot.take() else { return Err(PutError::Storage("the file store lost the temp file".to_string())) };
        self.store.put(&thumb_hash, temp).await.map_err(|error| io_error(&error))?;
        let done = FilesOp::ThumbDone { hash: hash.to_string(), size: size.to_string(), thumb: Some((thumb_hash, length)) };
        match self.run(done).await.map_err(|error| storage_error(&error))? {
            FilesAnswer::ThumbStored(false) => Ok(None),
            // A row exists: it can be the row of a request that recorded first, so the row says what is stored.
            // A recorded failure gives `None`.
            FilesAnswer::ThumbStored(true) => Ok(self.thumb(hash, size).await.map_err(|error| storage_error(&error))?.flatten()),
            _ => Err(PutError::Storage("the file store gave a wrong answer".to_string())),
        }
    }

    /// Records a failed decode of `hash` at `size`.
    ///
    /// # Errors
    /// The database failed.
    pub async fn thumb_failed(&self, hash: &str, size: &str) -> Result<(), DbError> {
        let done = FilesOp::ThumbDone { hash: hash.to_string(), size: size.to_string(), thumb: None };
        match self.run(done).await? {
            FilesAnswer::ThumbStored(_) => Ok(()),
            _ => Err(db_failed("thumbnail")),
        }
    }

    /// Copies the bytes of the file to a temp file of the local area, at most `max_bytes` (checked against the row first).
    ///
    /// # Errors
    /// `SourceError`.
    pub async fn source_copy(&self, record: &FileRecord, max_bytes: u64) -> Result<SourceCopy, SourceError> {
        if record.size > max_bytes {
            return Err(SourceError::TooLarge);
        }
        let mut stream = self.store.open(&record.hash, None).await.map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => SourceError::Missing,
            kind => SourceError::Store(kind),
        })?;
        let (temp, file) = self.temp_area.temp().await.map_err(|error| SourceError::Store(error.kind()))?;
        let copied = copy_source(&mut stream, file, record).await;
        let Some(path) = temp.path().map(Path::to_path_buf) else {
            // The temp file always has its path here: an internal fault, not a missing blob.
            return Err(SourceError::Store(std::io::ErrorKind::Other));
        };
        let reopened = match copied {
            // The copy is read again from the path: the file that was written is not the file that the decoder reads.
            Ok(()) => tokio::fs::File::open(&path).await.map_err(|error| SourceError::Store(error.kind())),
            Err(error) => Err(error),
        };
        match reopened {
            Ok(file) => Ok(SourceCopy { file: file.into_std().await, _temp: temp }),
            Err(error) => {
                temp.discard().await;
                Err(error)
            }
        }
    }

    /// The limits of the service.
    #[must_use]
    pub fn limits(&self) -> &FileLimits {
        &self.limits
    }

    /// The MAC key of signed URLs.
    #[must_use]
    pub fn url_key(&self) -> &Arc<dyn FileUrlKey> {
        &self.key
    }

    /// The public origin that signed URLs start with.
    #[must_use]
    pub fn origin(&self) -> &str {
        self.bound_origin.get().map_or(&self.origin, String::as_str)
    }

    /// Sets the origin of URLs to the address of the listener, once it is bound: a server that listens on a free port
    /// (port 0) does not know its port when the service opens. Only the first call counts.
    pub fn bind_origin(&self, origin: String) {
        if self.bound_origin.set(origin).is_err() {
            tracing::debug!("the origin of file URLs is set already");
        }
    }

    /// The database that holds the rows of the files: the download route reads the records that hold a file with it.
    #[must_use]
    pub fn database(&self) -> &Arc<Database> {
        &self.database
    }

    /// The clock of the database, in milliseconds.
    #[must_use]
    pub fn now_ms(&self) -> i64 {
        self.database.now_ms()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Durability, Options, PackageName, Schema};

    struct Key;

    impl FileUrlKey for Key {
        fn file_url_mac(&self, _parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
            Ok([7; 32])
        }
    }

    /// A hash that one sweep marks is not marked again by another, so the first end cannot clear the mark of the second.
    #[test]
    fn a_marked_hash_is_not_marked_twice() {
        let pending = Pending::default();
        assert!(pending.start_sweep("h"));
        assert!(!pending.start_sweep("h"));
        pending.end_sweep("h");
        assert!(pending.start_sweep("h"));
    }

    /// A panic of the sweep clears its mark.
    #[test]
    fn a_panic_clears_the_mark() {
        let pending = Pending::default();
        let held = pending.clone();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            assert!(held.start_sweep("h"));
            let _mark = SweepMark { pending: held.clone(), hash: "h".to_string() };
            panic!("the sweep failed");
        }));
        assert!(result.is_err());
        assert!(pending.start_sweep("h"));
    }

    /// Ruling 13: the sweep skips a hash that an upload holds, keeps its trash row, and deletes the blob once the upload ends.
    #[tokio::test]
    async fn the_sweep_skips_a_pending_hash() {
        let dir = ferrobase_testlog::private_tempdir();
        let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), r#"{"formatVersion": 7, "collections": {}}"#).unwrap();
        let options = Options { durability: Durability::Off, ..Options::default() };
        let db = Arc::new(Database::open(&dir.path().join("data"), schema, options).unwrap());
        let limits = FileLimits { max_upload_bytes: 1024, url_life: Duration::from_secs(60), unattached: Duration::from_secs(60) };
        let root = dir.path().join("files");
        let files = Files::open(&root, db, Arc::new(Key), limits, "https://a.example".into()).unwrap();
        let (sender, body) = tokio::sync::mpsc::channel(2);
        sender.try_send(Ok(bytes::Bytes::from_static(b"hello world"))).unwrap();
        drop(sender);
        let put = PutFile { owner: None, name: "a.txt", claimed_type: None };
        let record = files.put(put, body).await.unwrap();
        files.delete_unattached(&record.id).unwrap();

        let guard = files.start_hash(record.hash.clone()).await.unwrap();
        assert_eq!(files.sweep().await.unwrap(), 0);
        assert!(files.store().exists(&record.hash).await.unwrap());
        let FilesAnswer::Hashes(trash) = files.run(FilesOp::TrashPage { limit: 10 }).await.unwrap() else { panic!("no hashes") };
        assert_eq!(trash, vec![record.hash.clone()]);

        drop(guard);
        assert_eq!(files.sweep().await.unwrap(), 1);
        assert!(!files.store().exists(&record.hash).await.unwrap());
    }
}
