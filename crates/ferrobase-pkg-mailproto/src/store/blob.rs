//! The raw blob of a message (spec 10.1): the bytes go to the files service in chunks through a bounded channel (fact A3:
//! the files service has no put from a path), so a large message is never held in memory twice.

use bytes::Bytes;
use ferrobase_data::UserId;
use ferrobase_data::files::{FileRecord, PutError};
use ferrobase_packages::package_data::PackageFiles;
use tokio::io::AsyncReadExt as _;
use tokio::sync::mpsc;

use crate::store::parse::{ParseLimits, ParsedMessage, parse_message};
use crate::store::trace::strip_own_auth_results;

/// The source of the bytes of a raw blob.
#[derive(Debug)]
pub enum RawSource {
    /// An open file (a spool file of the package). It is closed when the put ends, also on each error.
    File(std::fs::File),
    /// The bytes in memory.
    Bytes(Bytes),
}

/// The bytes of one chunk.
const CHUNK_BYTES: usize = 64 * 1024;

/// The chunks that wait in the channel at most: the memory of one put is about `CHANNEL_PLACES * CHUNK_BYTES`.
const CHANNEL_PLACES: usize = 4;

/// The name of the `_files` row of a raw blob.
const RAW_NAME: &str = "message.eml";

/// The type of a raw blob.
const RAW_TYPE: &str = "message/rfc822";

/// Sends `raw` in chunks to `sender`. It stops at the first error of the file (the files service gets that error and
/// gives `Cut`) and when the files service stops reading (it refused the body). The file is closed when this ends.
async fn pump(raw: RawSource, sender: mpsc::Sender<Result<Bytes, std::io::Error>>) {
    match raw {
        RawSource::Bytes(mut bytes) => {
            while !bytes.is_empty() {
                let chunk = bytes.split_to(CHUNK_BYTES.min(bytes.len()));
                if sender.send(Ok(chunk)).await.is_err() {
                    return;
                }
            }
        }
        RawSource::File(file) => {
            let mut file = tokio::fs::File::from_std(file);
            let mut buffer = vec![0_u8; CHUNK_BYTES];
            loop {
                match file.read(&mut buffer).await {
                    Ok(0) => return,
                    Ok(read) => {
                        let chunk = Bytes::copy_from_slice(buffer.get(..read).unwrap_or_default());
                        if sender.send(Ok(chunk)).await.is_err() {
                            return;
                        }
                    }
                    Err(error) => {
                        let _closed = sender.send(Err(error)).await;
                        return;
                    }
                }
            }
        }
    }
}

/// Sends the bytes as chunks into a bounded channel to `PackageFiles::put` (fact A3), with the limit `limit`. The new
/// file is unattached until an index row names it; a file that no row names is removed by the files trim (ruling 31).
///
/// # Errors
/// The errors of `PackageFiles::put`: `TooLarge` above `limit` (no file stays), `Cut` when the file could not be read.
pub async fn put_raw(files: &PackageFiles, owner: Option<&UserId>, raw: RawSource, limit: u64) -> Result<FileRecord, PutError> {
    let (sender, chunks) = mpsc::channel(CHANNEL_PLACES);
    let (stored, ()) = tokio::join!(files.put(owner, RAW_NAME, Some(RAW_TYPE), chunks, Some(limit)), pump(raw, sender));
    stored
}

/// Why a received message was not stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawError {
    /// The message has no bytes after the removal of our own `Authentication-Results` headers.
    Malformed,
    /// The files service refused the bytes.
    Put(PutError),
    /// The parse task stopped before it gave an answer (the runtime stops).
    Stopped,
}

impl RawError {
    /// The stable code of the refusal, for a log line.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            RawError::Malformed => "mail_malformed",
            RawError::Put(PutError::TooLarge { .. }) => "mail_too_large",
            RawError::Put(_) => "mail_store_failed",
            RawError::Stopped => "mail_stopped",
        }
    }
}

/// A received message in the files store, with its parse.
#[derive(Debug)]
pub struct StoredRaw {
    /// The `_files` row of the blob.
    pub record: FileRecord,
    /// The parse of the stored bytes.
    pub parsed: ParsedMessage,
}

/// Stores a received message (spec 10.1). Each `Authentication-Results` header of the top header block with our
/// `authserv_id` is removed first; the files service stores (and hashes) only the bytes after the removal, and the parse
/// reads the same bytes, so the blob, its hash and the index agree. The parse runs in `spawn_blocking` (spec 10.4).
///
/// # Errors
/// `Malformed` when no byte is left after the removal; `Put` for a refusal of the files service; `Stopped` when the
/// parse task did not end.
pub async fn put_message(
    files: &PackageFiles,
    owner: Option<&UserId>,
    raw: &[u8],
    authserv_id: &str,
    limit: u64,
    limits: ParseLimits,
) -> Result<StoredRaw, RawError> {
    let stripped = Bytes::from(strip_own_auth_results(raw, authserv_id).into_owned());
    if stripped.is_empty() {
        return Err(RawError::Malformed);
    }
    let record = put_raw(files, owner, RawSource::Bytes(stripped.clone()), limit).await.map_err(RawError::Put)?;
    let parsed = ferrobase_spawn::spawn_blocking(move || parse_message(&stripped, &limits)).await.map_err(|_| RawError::Stopped)?;
    Ok(StoredRaw { record, parsed })
}
