//! The files of the data core (part 1e-2, spec 6): the private tables `_files`, `_file_refs`, `_file_trash`,
//! `_file_thumbs` and `_file_store`, the writer ops on them, the local blob store and the `Files` service.
mod blobs;
mod migrate;
pub(crate) mod refs;
mod rows;
mod service;
mod sniff;
mod store;
mod urls;

pub use blobs::{BlobStream, ByteRange, LocalBlobs, TempBlob};
pub use migrate::{COPY_PAGE, CopyError, CopyReport, copy_blobs};
pub use refs::{free_field_refs, move_field_refs};
pub use rows::{BLOB_PAGE_MAX, FilePlace, FileRecord, FilesAnswer, FilesOp, NewFile, blob_page_on, check_size};
pub(crate) use rows::{FILES_DDL, apply_on, forget};
pub use service::{FileLimits, Files, FilesTrim, PutError, PutFile, SourceCopy, SourceError};
pub use sniff::{check_claim, check_name, inline_type, sniff};
pub use store::{BlobStore, PresignGet, StoreFuture, StoreIdentity};
pub use urls::UrlRefusal;

use crate::session::DbError;

/// The MAC key of the signed URLs of files. The data core never sees auth: the binary gives the key.
pub trait FileUrlKey: Send + Sync {
    /// The HMAC-SHA-256 of `parts` (each part with its length prefix) under the key of file URLs.
    ///
    /// # Errors
    /// The key is not available.
    fn file_url_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], DbError>;
}
