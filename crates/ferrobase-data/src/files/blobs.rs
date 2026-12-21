//! The local blob store (part 1e-2, spec 6.1): content-addressed files at `<root>/sha256/aa/bb/<hash>`.
//!
//! A path comes only from a hash of 64 lower-case hex characters ([`LocalBlobs::path_of`]); no name, type, id or header
//! reaches a path. An upload is written to `<root>/tmp/<random>` (mode 0600) and renamed to its blob path, so a reader
//! never sees a torn blob. Directories have mode 0700 and blobs 0600.
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{Error, ErrorKind, SeekFrom};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use tokio::io::{AsyncReadExt, AsyncSeekExt};

use super::store::{BlobStore, PresignGet, StoreFuture, StoreIdentity};

/// The most bytes that one chunk of a [`BlobStream`] holds.
const CHUNK: u64 = 64 * 1024;

/// A temp file of an upload, in `<root>/tmp`. The file is deleted when the value is dropped, unless
/// [`LocalBlobs::put`] moved it to its blob path.
#[derive(Debug)]
pub struct TempBlob {
    path: Option<PathBuf>,
}

impl TempBlob {
    /// The path of the temp file while it exists.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Gives up the delete: the file has moved.
    fn disarm(&mut self) {
        self.path = None;
    }

    /// Deletes the file on a blocking thread. An error path of an async caller uses this; the drop is the fallback for a
    /// cancelled future.
    pub async fn discard(mut self) {
        if let Some(path) = self.path.take() {
            // The file may be gone already; a leftover is removed at the start of the service.
            let _ = ferrobase_spawn::spawn_blocking(move || std::fs::remove_file(path)).await;
        }
    }
}

impl Drop for TempBlob {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            // The file may be gone already; a leftover is removed at the start of the service.
            let _ = std::fs::remove_file(path);
        }
    }
}

/// A byte range of a blob: `start` and the count of bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    /// The first byte.
    pub start: u64,
    /// The count of bytes.
    pub len: u64,
}

/// Where the bytes of a [`BlobStream`] come from.
#[derive(Debug)]
enum Source {
    File { file: tokio::fs::File, left: u64 },
    Chunks(tokio::sync::mpsc::Receiver<std::io::Result<bytes::Bytes>>),
}

/// The bytes of one blob (or of one range), read in chunks: a file of the local disk, or a channel of chunks.
#[derive(Debug)]
pub struct BlobStream {
    source: Source,
    /// The permit of a download stream of a store (ruling 8); the drop gives it back.
    _permit: Option<tokio::sync::OwnedSemaphorePermit>,
}

impl BlobStream {
    /// A stream of the chunks of `chunks`: an `Err` item ends it with that error; a closed channel is the end. `permit`
    /// (a download stream of a store, ruling 8) is held by the stream and given back at its drop.
    #[must_use]
    pub fn from_chunks(
        chunks: tokio::sync::mpsc::Receiver<std::io::Result<bytes::Bytes>>,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> BlobStream {
        BlobStream { source: Source::Chunks(chunks), _permit: permit }
    }

    /// The next chunk, or `None` at the end of the range (or of the blob, when it is shorter than the range).
    ///
    /// # Errors
    /// The read failed, or the chunk source gave an error (the stream ends after it).
    pub async fn next_chunk(&mut self) -> std::io::Result<Option<bytes::Bytes>> {
        match &mut self.source {
            Source::File { file, left } => read_file_chunk(file, left).await,
            Source::Chunks(chunks) => match chunks.recv().await {
                Some(Ok(chunk)) => Ok(Some(chunk)),
                Some(Err(error)) => {
                    chunks.close();
                    // The chunks that are still in the channel do not follow an error.
                    while chunks.try_recv().is_ok() {}
                    Err(error)
                }
                None => Ok(None),
            },
        }
    }
}

async fn read_file_chunk(file: &mut tokio::fs::File, left: &mut u64) -> std::io::Result<Option<bytes::Bytes>> {
    if *left == 0 {
        return Ok(None);
    }
    let size = usize::try_from((*left).min(CHUNK)).unwrap_or(usize::MAX);
    let mut buffer = vec![0_u8; size];
    let read = file.read(&mut buffer).await?;
    if read == 0 {
        *left = 0;
        return Ok(None);
    }
    buffer.truncate(read);
    *left = left.saturating_sub(u64::try_from(read).unwrap_or(u64::MAX));
    Ok(Some(bytes::Bytes::from(buffer)))
}

/// The blobs on the local disk.
#[derive(Debug, Clone)]
pub struct LocalBlobs {
    root: PathBuf,
}

fn bad_hash() -> Error {
    Error::new(ErrorKind::InvalidInput, "a blob hash is 64 lower-case hex characters")
}

fn make_dirs(path: &Path) -> std::io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}

fn private_dir(path: &Path) -> std::io::Result<()> {
    make_dirs(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

/// Makes the directory entry of a new file durable.
fn sync_dir(path: &Path) -> std::io::Result<()> {
    File::open(path)?.sync_all()
}

impl LocalBlobs {
    /// Opens the store at `root`: makes `root`, `root/sha256` and `root/tmp` (mode 0700). It keeps the files of `root/tmp`,
    /// which can belong to uploads in flight of a live store; the service start calls [`LocalBlobs::clean_tmp`].
    ///
    /// # Errors
    /// A directory cannot be made.
    pub fn at(root: &Path) -> std::io::Result<LocalBlobs> {
        private_dir(root)?;
        private_dir(&root.join("sha256"))?;
        private_dir(&root.join("tmp"))?;
        sync_dir(root)?;
        Ok(LocalBlobs { root: root.to_path_buf() })
    }

    /// Empties `root/tmp`, where a crash left the files of uploads. Call it only when no upload runs: at the start of the
    /// service.
    ///
    /// # Errors
    /// The directory cannot be emptied or made again.
    pub fn clean_tmp(&self) -> std::io::Result<()> {
        let tmp = self.root.join("tmp");
        match std::fs::remove_dir_all(&tmp) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        private_dir(&tmp)
    }

    /// The path of the blob of `hash`: `Some` only for 64 lower-case hex characters. The one place that builds a blob path.
    #[must_use]
    pub fn path_of(&self, hash: &str) -> Option<PathBuf> {
        let valid = hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        if !valid {
            return None;
        }
        Some(self.root.join("sha256").join(&hash[0..2]).join(&hash[2..4]).join(hash))
    }

    fn require_path(&self, hash: &str) -> std::io::Result<PathBuf> {
        self.path_of(hash).ok_or_else(bad_hash)
    }

    /// Makes a temp file in `root/tmp` for an upload: a random name, `create_new`, mode 0600.
    ///
    /// # Errors
    /// The random name or the file failed.
    pub async fn temp(&self) -> std::io::Result<(TempBlob, tokio::fs::File)> {
        let mut random = [0_u8; 16];
        getrandom::fill(&mut random).map_err(Error::other)?;
        let path = self.root.join("tmp").join(data_encoding::HEXLOWER.encode(&random));
        // The guard is made inside the blocking task: a cancelled caller drops the task result, and with it the guard, so
        // no cancel leaves the file behind.
        let (guard, file) = ferrobase_spawn::spawn_blocking(move || {
            let file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
            Ok::<_, Error>((TempBlob { path: Some(path) }, file))
        })
        .await
        .map_err(Error::other)??;
        Ok((guard, tokio::fs::File::from_std(file)))
    }

    /// Moves the temp file to the blob path of `hash`, or deletes it when the blob exists.
    ///
    /// # Errors
    /// `hash` is not a hash, or a file operation failed; the temp file is deleted in each case.
    pub async fn put(&self, hash: &str, temp: TempBlob) -> std::io::Result<()> {
        let path = self.require_path(hash)?;
        ferrobase_spawn::spawn_blocking(move || put_sync(&path, temp)).await.map_err(Error::other)?
    }

    /// Whether the blob of `hash` exists.
    ///
    /// # Errors
    /// `hash` is not a hash, or the check failed.
    pub async fn exists(&self, hash: &str) -> std::io::Result<bool> {
        let path = self.require_path(hash)?;
        ferrobase_spawn::spawn_blocking(move || exists_at(&path)).await.map_err(Error::other)?
    }

    /// Opens the blob of `hash`, or one range of it.
    ///
    /// # Errors
    /// `hash` is not a hash, or the blob cannot be opened.
    pub async fn open(&self, hash: &str, range: Option<ByteRange>) -> std::io::Result<BlobStream> {
        let path = self.require_path(hash)?;
        let mut file = tokio::fs::File::open(path).await?;
        let size = file.metadata().await?.len();
        let left = match range {
            None => size,
            // A start at or past the end is an empty range: no seek, so no OS error for a huge start.
            Some(range) if range.start >= size => 0,
            Some(range) => {
                file.seek(SeekFrom::Start(range.start)).await?;
                range.len.min(size - range.start)
            }
        };
        Ok(BlobStream { source: Source::File { file, left }, _permit: None })
    }

    /// Deletes the blob of `hash`. Gives whether there was a blob.
    ///
    /// # Errors
    /// `hash` is not a hash, or the delete failed.
    pub async fn delete(&self, hash: &str) -> std::io::Result<bool> {
        let path = self.require_path(hash)?;
        ferrobase_spawn::spawn_blocking(move || delete_at(&path)).await.map_err(Error::other)?
    }
}

impl BlobStore for LocalBlobs {
    fn put<'a>(&'a self, hash: &'a str, temp: TempBlob) -> StoreFuture<'a, ()> {
        Box::pin(LocalBlobs::put(self, hash, temp))
    }

    fn open<'a>(&'a self, hash: &'a str, range: Option<ByteRange>) -> StoreFuture<'a, BlobStream> {
        Box::pin(LocalBlobs::open(self, hash, range))
    }

    fn delete<'a>(&'a self, hash: &'a str) -> StoreFuture<'a, bool> {
        Box::pin(LocalBlobs::delete(self, hash))
    }

    fn exists<'a>(&'a self, hash: &'a str) -> StoreFuture<'a, bool> {
        Box::pin(LocalBlobs::exists(self, hash))
    }

    fn presign_get<'a>(&'a self, hash: &'a str, _get: PresignGet<'a>) -> StoreFuture<'a, Option<String>> {
        Box::pin(std::future::ready(self.require_path(hash).map(|_| None)))
    }

    fn identity(&self) -> StoreIdentity {
        StoreIdentity::local()
    }
}

fn exists_at(path: &Path) -> std::io::Result<bool> {
    match std::fs::metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn delete_at(path: &Path) -> std::io::Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn put_sync(path: &Path, mut temp: TempBlob) -> std::io::Result<()> {
    let Some(parent) = path.parent() else { return Err(bad_hash()) };
    if exists_at(path)? {
        // The same content is stored already: the temp file goes when `temp` drops. A concurrent upload of it may not have
        // synced its directories yet, so this upload syncs them before its row can commit.
        return sync_blob_dirs(parent);
    }
    make_dirs(parent)?;
    let Some(from) = temp.path.as_deref() else { return Err(Error::other("the temp file is gone")) };
    std::fs::rename(from, path)?;
    temp.disarm();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    sync_blob_dirs(parent)
}

/// `make_dirs` can have made `aa` and `aa/bb`: sync the directory of each new entry (the blob in `bb`, `bb` in `aa`,
/// `aa` in `sha256`), so that a committed row never lacks its blob after a crash.
fn sync_blob_dirs(bb: &Path) -> std::io::Result<()> {
    let mut dir = Some(bb);
    for _ in 0..3 {
        let Some(current) = dir else { break };
        sync_dir(current)?;
        dir = current.parent();
    }
    Ok(())
}
