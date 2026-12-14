//! The place of blobs (part 1e-5, spec section 9): the [`BlobStore`] trait, which the local store and the S3 store implement.
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use crate::files::{BlobStream, ByteRange, TempBlob};

/// The future of a store method.
pub type StoreFuture<'a, T> = Pin<Box<dyn Future<Output = std::io::Result<T>> + Send + 'a>>;

/// What the answer of a presigned GET carries (ruling 12).
#[derive(Debug, Clone, Copy)]
pub struct PresignGet<'a> {
    /// How long the URL works.
    pub life: Duration,
    /// The `Content-Type` of the answer.
    pub content_type: &'a str,
    /// The `Content-Disposition` of the answer.
    pub disposition: &'a str,
    /// The `Cache-Control` of the answer.
    pub cache_control: &'a str,
}

/// The store that holds the blobs (ruling 4): `local`, or `s3 <endpoint> <bucket> <prefix>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreIdentity(String);

impl StoreIdentity {
    /// The local store.
    #[must_use]
    pub fn local() -> StoreIdentity {
        StoreIdentity("local".to_string())
    }

    /// An S3 store. `endpoint` has no `/` at its end; `prefix` is as configured (no `/` at the end).
    #[must_use]
    pub fn s3(endpoint: &str, bucket: &str, prefix: &str) -> StoreIdentity {
        StoreIdentity(format!("s3 {endpoint} {bucket} {prefix}"))
    }

    /// The identity of a stored text: `local`, or `s3 ` and three parts with no space (the prefix may be empty); `None` else.
    #[must_use]
    pub fn parse(text: &str) -> Option<StoreIdentity> {
        if text == "local" {
            return Some(StoreIdentity::local());
        }
        let parts: Vec<&str> = text.strip_prefix("s3 ")?.split(' ').collect();
        let [endpoint, bucket, _prefix] = parts[..] else { return None };
        if endpoint.is_empty() || bucket.is_empty() {
            return None;
        }
        Some(StoreIdentity(text.to_string()))
    }

    /// The text of the identity.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether the store is the local one.
    #[must_use]
    pub fn is_local(&self) -> bool {
        self.0 == "local"
    }
}

/// The place of blobs (spec section 9, ruling 2). Each hash is 64 lower-case hex characters; another text is
/// `ErrorKind::InvalidInput`.
pub trait BlobStore: Send + Sync + std::fmt::Debug {
    /// Stores the temp file as the blob of `hash`; when the blob exists, the temp file goes. The temp file goes in each case.
    fn put<'a>(&'a self, hash: &'a str, temp: TempBlob) -> StoreFuture<'a, ()>;
    /// The bytes of the blob, or one range of them. A missing blob is `ErrorKind::NotFound`.
    fn open<'a>(&'a self, hash: &'a str, range: Option<ByteRange>) -> StoreFuture<'a, BlobStream>;
    /// Deletes the blob; gives whether there was one (S3: true for each accepted delete, ruling 19).
    fn delete<'a>(&'a self, hash: &'a str) -> StoreFuture<'a, bool>;
    /// Whether the blob exists.
    fn exists<'a>(&'a self, hash: &'a str) -> StoreFuture<'a, bool>;
    /// A URL that gives the blob to anyone for `get.life`, or `None` (the local store). No request is sent.
    /// Errors: `hash` is not a hash, or the store has no credentials.
    fn presign_get<'a>(&'a self, hash: &'a str, get: PresignGet<'a>) -> StoreFuture<'a, Option<String>>;
    /// The identity of the store.
    fn identity(&self) -> StoreIdentity;
}
