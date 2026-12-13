//! The `Files` service (part 1e-2, spec 6.1): uploads to the local blob store, the rows of `_files`, the sweep of
//! blobs and the trim of unattached files.
//!
//! No log line holds a name or bytes.
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::database::Database;
use crate::files::{BlobStream, ByteRange, FileRecord, FileUrlKey, FilesAnswer, FilesOp, LocalBlobs, NewFile, check_name, sniff};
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
    /// The disk or the database failed.
    Storage(String),
}

/// What a trim removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilesTrim {
    /// The unattached rows that went.
    pub rows: usize,
    /// The blobs that went.
    pub blobs: usize,
}

/// The hashes of the uploads in flight, each with the count of its uploads.
type Pending = Arc<Mutex<HashMap<String, usize>>>;

fn lock(pending: &Pending) -> MutexGuard<'_, HashMap<String, usize>> {
    pending.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A hash in the pending set; the drop takes it out, on each path of an upload.
struct PendingGuard {
    pending: Pending,
    hash: String,
}

impl PendingGuard {
    fn new(pending: &Pending, hash: String) -> PendingGuard {
        *lock(pending).entry(hash.clone()).or_insert(0) += 1;
        PendingGuard { pending: pending.clone(), hash }
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        let mut set = lock(&self.pending);
        if let Some(count) = set.get_mut(&self.hash) {
            *count -= 1;
            if *count == 0 {
                set.remove(&self.hash);
            }
        }
    }
}

/// What the sweep did with one hash.
enum Step {
    Skipped,
    Kept,
    Deleted(bool),
}

/// The files of one database: the blobs on the disk and the rows in `_files`.
pub struct Files {
    database: Arc<Database>,
    blobs: LocalBlobs,
    pending: Pending,
    key: Arc<dyn FileUrlKey>,
    limits: FileLimits,
    origin: String,
}

fn storage_error(error: &DbError) -> PutError {
    PutError::Storage(format!("the file store failed ({})", error.code))
}

fn io_error(error: &std::io::Error) -> PutError {
    PutError::Storage(format!("the file store failed ({})", error.kind()))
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
        Ok(Files { database, blobs: LocalBlobs::at(root)?, pending: Pending::default(), key, limits, origin })
    }

    /// Runs a database op on a blocking thread.
    async fn run(&self, op: FilesOp) -> Result<FilesAnswer, DbError> {
        let database = self.database.clone();
        tokio::task::spawn_blocking(move || database.files(op)).await.map_err(|_| db_failed("database"))?
    }

    /// Stores an upload: streams `body` to a temp file with its SHA-256, then makes the blob and the row.
    ///
    /// # Errors
    /// [`PutError`]; a failed upload leaves no temp file and no row.
    pub async fn put(
        &self,
        put: PutFile<'_>,
        mut body: tokio::sync::mpsc::Receiver<Result<bytes::Bytes, std::io::Error>>,
    ) -> Result<FileRecord, PutError> {
        check_name(put.name).map_err(PutError::Invalid)?;
        let (temp, mut file) = self.blobs.temp().await.map_err(|error| io_error(&error))?;
        let limit = self.limits.max_upload_bytes;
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

        // The hash is pending before its intent, so that no sweep deletes the blob between the rename and the row.
        let _pending = PendingGuard::new(&self.pending, hash.clone());
        self.run(FilesOp::Intent { hash: hash.clone() }).await.map_err(|error| storage_error(&error))?;
        self.blobs.put(&hash, temp).await.map_err(|error| io_error(&error))?;
        let now = u64::try_from(self.now_ms()).unwrap_or(0);
        let mut random = [0_u8; 10];
        getrandom::fill(&mut random).map_err(|_| PutError::Storage("the file store has no random bytes".to_string()))?;
        let new = NewFile {
            id: new_ulid(now, random),
            hash,
            size,
            file_type: sniff(&head, put.claimed_type),
            name: put.name.to_string(),
            owner: put.owner.cloned(),
        };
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

    /// Opens the bytes of a file, or one range of them.
    ///
    /// # Errors
    /// The blob cannot be opened.
    pub async fn open_blob(&self, record: &FileRecord, range: Option<ByteRange>) -> std::io::Result<BlobStream> {
        self.blobs.open(&record.hash, range).await
    }

    /// Deletes the row of an unattached file; its blob goes at the next sweep.
    ///
    /// # Errors
    /// `not_found` for no row, `conflict` for an attached file.
    pub fn delete_unattached(&self, id: &str) -> Result<(), DbError> {
        self.database.files(FilesOp::DeleteUnattached { id: id.to_string() }).map(|_| ())
    }

    /// Deletes each blob in the trash that no row names and no upload in flight needs. Gives the count of blobs deleted.
    ///
    /// # Errors
    /// The database failed or a blob cannot be deleted.
    pub async fn sweep(&self) -> Result<usize, DbError> {
        let mut deleted = 0;
        // A skipped hash stays in the trash: the page grows by the skipped hashes, so the loop ends.
        let mut skipped: Vec<String> = Vec::new();
        loop {
            let limit = SWEEP_PAGE + skipped.len();
            let FilesAnswer::Hashes(page) = self.run(FilesOp::TrashPage { limit }).await? else { return Err(db_failed("sweep")) };
            let fresh: Vec<String> = page.into_iter().filter(|hash| !skipped.contains(hash)).collect();
            if fresh.is_empty() {
                return Ok(deleted);
            }
            for hash in fresh {
                match self.sweep_one(hash.clone()).await? {
                    Step::Skipped => skipped.push(hash),
                    Step::Kept | Step::Deleted(false) => {}
                    Step::Deleted(true) => deleted += 1,
                }
            }
        }
    }

    /// One hash of the trash, under the lock of the pending set: an upload cannot start its hash while the check runs.
    async fn sweep_one(&self, hash: String) -> Result<Step, DbError> {
        let database = self.database.clone();
        let blobs = self.blobs.clone();
        let pending = self.pending.clone();
        tokio::task::spawn_blocking(move || {
            let set = lock(&pending);
            if set.contains_key(&hash) {
                return Ok(Step::Skipped);
            }
            let FilesAnswer::InUse(in_use) = database.files(FilesOp::HashInUse { hash: hash.clone() })? else {
                return Err(db_failed("sweep"));
            };
            let step = if in_use {
                Step::Kept
            } else {
                let gone = blobs.delete_blocking(&hash).map_err(|error| DbError {
                    code: "storage",
                    message: format!("a blob cannot be deleted ({})", error.kind()),
                    field: None,
                    reason: None,
                })?;
                Step::Deleted(gone)
            };
            database.files(FilesOp::TrashDone { hash })?;
            drop(set);
            Ok(step)
        })
        .await
        .map_err(|_| db_failed("sweep"))?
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
        &self.origin
    }

    /// The clock of the database, in milliseconds.
    #[must_use]
    pub fn now_ms(&self) -> i64 {
        self.database.now_ms()
    }
}
