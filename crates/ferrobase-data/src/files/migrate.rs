//! The copy of the blobs between two stores (part 1e-5, ruling 17).
//!
//! The rule of the copy: the recorded store changes only after each blob is in the target and read back from it with its
//! hash, and no blob is deleted on either store, so a failure at any step leaves the old store whole and the next run
//! ends the work.
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use super::{BLOB_PAGE_MAX, BlobStore, BlobStream, Files, FilesAnswer, FilesOp};

/// What a copy did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CopyReport {
    /// The blobs that the copy wrote to the target.
    pub copied: u64,
    /// The blobs that the target had already (each read back with its hash).
    pub present: u64,
}

/// Why a copy stopped. No `_file_store` change was made.
#[derive(Debug, thiserror::Error)]
pub enum CopyError {
    /// A row names a blob that the source store does not have.
    #[error("the blob {hash} is not in the source store")]
    Missing {
        /// The hash of the blob.
        hash: String,
    },
    /// The bytes that the source gave do not have the hash.
    #[error("the bytes of the blob {hash} do not have its hash: the source store holds changed bytes")]
    Corrupt {
        /// The hash of the blob.
        hash: String,
    },
    /// The target holds a blob of this hash with other bytes. Nothing was deleted: remove that blob from the target by hand.
    #[error("the target store holds the blob {hash} with other bytes: remove it from the target store, then run the copy again")]
    TargetCorrupt {
        /// The hash of the blob.
        hash: String,
    },
    /// A store failed.
    #[error("the store failed at the blob {hash}: {kind:?}")]
    Store {
        /// The hash of the blob.
        hash: String,
        /// The kind of the error (no text of it is kept).
        kind: std::io::ErrorKind,
    },
    /// The database failed.
    #[error("the database failed: {0}")]
    Database(String),
}

/// The SHA-256 (hex) and the length of the bytes of `stream`, which are also written to `sink` when there is one. A chunk
/// is at most 64 KiB, so no blob is held in memory.
async fn digest(stream: &mut BlobStream, mut sink: Option<&mut tokio::fs::File>) -> std::io::Result<(String, u64)> {
    let mut hasher = Sha256::new();
    let mut count = 0_u64;
    while let Some(chunk) = stream.next_chunk().await? {
        hasher.update(&chunk);
        count = count.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
        if let Some(file) = sink.as_deref_mut() {
            file.write_all(&chunk).await?;
        }
    }
    if let Some(file) = sink {
        file.flush().await?;
        file.sync_all().await?;
    }
    Ok((data_encoding::HEXLOWER.encode(&hasher.finalize()), count))
}

/// Reads the blob back from `to` and compares its hash (the read-back of S3 is a GET, which the store bounds).
async fn verify_target(to: &dyn BlobStore, hash: &str, written: Option<u64>) -> Result<(), CopyError> {
    let store = |error: &std::io::Error| CopyError::Store { hash: hash.to_string(), kind: error.kind() };
    let mut stream = to.open(hash, None).await.map_err(|error| store(&error))?;
    let (found, count) = digest(&mut stream, None).await.map_err(|error| store(&error))?;
    if found != hash || written.is_some_and(|written| written != count) {
        return Err(CopyError::TargetCorrupt { hash: hash.to_string() });
    }
    Ok(())
}

/// Copies one blob. Gives true when the target got the bytes, false when it had them.
async fn copy_one(files: &Files, from: &dyn BlobStore, to: &dyn BlobStore, hash: &str) -> Result<bool, CopyError> {
    let store = |error: &std::io::Error| CopyError::Store { hash: hash.to_string(), kind: error.kind() };
    if to.exists(hash).await.map_err(|error| store(&error))? {
        // A blob of the target is checked as well: a copy that left a wrong blob must not switch the store.
        verify_target(to, hash, None).await?;
        return Ok(false);
    }
    let mut stream = from.open(hash, None).await.map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => CopyError::Missing { hash: hash.to_string() },
        _ => store(&error),
    })?;
    let (temp, mut file) = files.temp_area().temp().await.map_err(|error| store(&error))?;
    let copied = digest(&mut stream, Some(&mut file)).await;
    drop(file);
    let (found, count) = match copied {
        Ok(found) => found,
        Err(error) => {
            temp.discard().await;
            return Err(store(&error));
        }
    };
    if found != hash {
        temp.discard().await;
        return Err(CopyError::Corrupt { hash: hash.to_string() });
    }
    // The put takes the temp file in each case.
    to.put(hash, temp).await.map_err(|error| store(&error))?;
    verify_target(to, hash, Some(count)).await?;
    Ok(true)
}

/// Copies each blob that a row names from `from` to `to` (ruling 17), then records `to` in `_file_store`. Hashes in
/// order, one at a time, through the local temp area of `files`; each copy is read back from `to` and compared with its
/// hash. Nothing is deleted.
///
/// # Errors
/// `CopyError`; the recorded store is then unchanged.
pub async fn copy_blobs(files: &Files, from: &dyn BlobStore, to: &dyn BlobStore) -> Result<CopyReport, CopyError> {
    let database = |error: crate::session::DbError| CopyError::Database(error.message);
    let mut report = CopyReport::default();
    let mut after: Option<String> = None;
    loop {
        let answer = files.run(FilesOp::BlobPage { after: after.clone(), limit: BLOB_PAGE_MAX }).await.map_err(database)?;
        let FilesAnswer::Hashes(page) = answer else {
            return Err(CopyError::Database("the page of blobs is not a list of hashes".to_string()));
        };
        let Some(last) = page.last().cloned() else { break };
        for hash in &page {
            if copy_one(files, from, to, hash).await? {
                report.copied += 1;
            } else {
                report.present += 1;
            }
        }
        after = Some(last);
    }
    // Only now: each blob is in the target and was read back from it.
    files.run(FilesOp::StoreSet { identity: to.identity().as_str().to_string() }).await.map_err(database)?;
    Ok(report)
}
