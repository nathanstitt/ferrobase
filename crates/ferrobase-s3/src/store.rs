//! The S3 store: [`S3Blobs`], the [`BlobStore`] of the blobs of files on an S3 bucket (part 1e-5, task 4).
//!
//! Each request is a presigned URL of `rusty-s3`, sent by our own client ([`crate::http_client`]). The limits of the
//! plan hold here:
//!
//! - **Deadlines (ruling 7).** The send and the status line of each request run inside [`before`], on the clock of the
//!   database, so a stalled service cannot hold an upload, a sweep or a stop. The clock of a test moves by hand. The
//!   client of reqwest has real-time limits too: each request that is not a download gets a limit of twice its clock
//!   deadline, which also bounds the answer body (the client's own read time-out runs from the send to the response
//!   headers only, and does not cover a download).
//! - **Bounds (ruling 8).** At most `requests` requests at one time and at most `downloads` open download streams. A
//!   part of a multipart upload is streamed from the temp file in chunks of 64 KiB, so no part is in memory. An answer
//!   body that is read into memory is read to a fixed size. The `requests` permit of a request ends when its status
//!   line is read; for a download that is when `open` returns, and the body of a GET is bounded by `downloads` only.
//! - **No secret leaves the store (ruling 10).** No `reqwest::Error`, URL, query, header or answer body becomes text of
//!   an error or of a log line: the errors are the fixed texts of [`S3Error`]. The `Location` of a redirect is never
//!   read: a 3xx answer is `Status`.
use std::future::Future;
use std::io::{Error, ErrorKind, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::Clock;
use ferrobase_data::files::{BlobStore, BlobStream, ByteRange, PresignGet, StoreFuture, StoreIdentity, TempBlob};
use reqwest::header::{CONTENT_LENGTH, ETAG, IF_NONE_MATCH, RANGE};
use reqwest::{Method, StatusCode};
use rusty_s3::actions::{CompleteMultipartUpload, CompleteMultipartUploadResponse, CreateMultipartUpload, ListObjectsV2};
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use zeroize::Zeroizing;

use crate::config::{ObjectName, S3Config};
use crate::error::S3Error;

/// The largest blob that is one PUT, and the size of a part (ruling 9).
pub const PART_BYTES: u64 = 16 * 1024 * 1024;

/// The floor of the speed of a download: a download that gets fewer bytes for each second of waiting than this ends
/// with `TimedOut` after [`RATE_GRACE_MS`] of waiting. The idle limit alone does not stop a service that sends one byte
/// in each period of it.
pub const MIN_DOWNLOAD_BYTES_PER_SEC: u64 = 16 * 1024;

/// The longest life of a presigned GET (ruling 12).
const PRESIGN_MAX: Duration = Duration::from_secs(300);

/// The limit of the complete of a multipart upload, status line and body together: a service takes minutes to join the
/// parts of a large upload.
const COMPLETE_LIMIT: Duration = Duration::from_secs(300);

/// The time of waiting for the service before the floor of the speed of a download applies.
const RATE_GRACE_MS: u64 = 60_000;

/// The chunks of a download that wait in the channel of a stream (ruling 8).
const DOWNLOAD_CHUNKS: usize = 4;

/// The size of a chunk of an upload body.
const UPLOAD_CHUNK: u64 = 64 * 1024;

/// The most bytes of a refusal that the store reads; the rest of the body is dropped with the connection.
const REFUSAL_BYTES: usize = 8 * 1024;

/// The most bytes of an XML answer (create and complete of a multipart upload) that the store reads into memory.
const XML_BYTES: usize = 64 * 1024;

/// The most bytes of the key of a listed object: the prefix (256), a `/` and the name (512).
const LIST_KEY_BYTES: usize = 256 + 1 + 512;

/// The XML around a key in a `Contents` (the tags, the time, the ETag, the size, the storage class), with room.
const LIST_XML_PER_KEY: usize = 320;

/// The most bytes of the answer of a list that the store reads: a full page of keys of the longest allowed size, each
/// with its XML, and room for the rest of the answer.
pub const LIST_BYTES: usize = LIST_MAX_KEYS * (LIST_KEY_BYTES + LIST_XML_PER_KEY) + 64 * 1024;

/// The most keys of one page of a list (the limit of S3).
const LIST_MAX_KEYS: usize = 1_000;

/// The most parts of a multipart upload (S3 allows 10 000).
const MAX_PARTS: u64 = 10_000;

/// Whether a download is too slow: `waited_ms` of waiting for the service (not for the reader of the stream) passed the
/// grace time and fewer than [`MIN_DOWNLOAD_BYTES_PER_SEC`] bytes came for each second of it.
#[must_use]
pub fn download_too_slow(bytes: u64, waited_ms: u64) -> bool {
    waited_ms >= RATE_GRACE_MS && bytes.saturating_mul(1000) < MIN_DOWNLOAD_BYTES_PER_SEC.saturating_mul(waited_ms)
}

/// The secret key of the store (ruling 11).
pub trait S3Secret: Send + Sync {
    /// A number that changes when the secret may have changed.
    fn generation(&self) -> u64;
    /// The secret, or none.
    ///
    /// # Errors
    /// The secret cannot be read: `S3Error::NoCredentials`.
    fn secret(&self) -> Result<Option<Zeroizing<String>>, S3Error>;
}

/// The bounds and deadlines of the store (rulings 7 and 8). `Default`: 16, 64, 30 s, 120 s, 30 s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct S3Limits {
    /// The requests at one time.
    pub requests: usize,
    /// The open download streams.
    pub downloads: usize,
    /// From the send of a request to its status line.
    pub headers: Duration,
    /// A PUT of a whole blob or of one part.
    pub put: Duration,
    /// Between two chunks of the body of a download.
    pub idle: Duration,
}

impl Default for S3Limits {
    fn default() -> S3Limits {
        S3Limits {
            requests: 16,
            downloads: 64,
            headers: Duration::from_secs(30),
            put: Duration::from_secs(120),
            idle: Duration::from_secs(30),
        }
    }
}

struct Inner {
    config: S3Config,
    bucket: Bucket,
    client: reqwest::Client,
    secret: Arc<dyn S3Secret>,
    credentials: Mutex<Option<(u64, Arc<Credentials>)>>,
    clock: Arc<dyn Clock>,
    requests: Arc<Semaphore>,
    downloads: Arc<Semaphore>,
    limits: S3Limits,
    #[cfg(feature = "test-support")]
    waits: tokio::sync::watch::Sender<u64>,
}

/// The S3 store. `Debug` prints the [`S3Config`] only.
pub struct S3Blobs {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for S3Blobs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("S3Blobs").field("config", &self.inner.config).finish()
    }
}

#[cfg(feature = "test-support")]
impl S3Blobs {
    /// The count of requests that had to wait for a permit of `requests`, counted before the wait.
    #[must_use]
    pub fn permit_waits(&self) -> tokio::sync::watch::Receiver<u64> {
        self.inner.waits.subscribe()
    }
}

impl S3Blobs {
    /// The store, with the default limits.
    ///
    /// # Errors
    /// `S3Error::Client` (the client), `S3Error::BadAnswer` (rusty-s3 refuses the bucket).
    pub fn new(config: S3Config, secret: Arc<dyn S3Secret>, clock: Arc<dyn Clock>) -> Result<S3Blobs, S3Error> {
        let style = if config.path_style() { UrlStyle::Path } else { UrlStyle::VirtualHost };
        let bucket = Bucket::new(config.endpoint().clone(), style, config.bucket().to_string(), config.region().to_string())
            .map_err(|_| S3Error::BadAnswer)?;
        let client = crate::client::http_client()?;
        Ok(S3Blobs { inner: Arc::new(Inner::make(config, bucket, client, secret, clock, S3Limits::default())) })
    }

    /// The store with other limits.
    #[must_use]
    pub fn with_limits(self, limits: S3Limits) -> S3Blobs {
        let old = &*self.inner;
        let inner = Inner::make(
            old.config.clone(),
            old.bucket.clone(),
            old.client.clone(),
            Arc::clone(&old.secret),
            Arc::clone(&old.clock),
            limits,
        );
        S3Blobs { inner: Arc::new(inner) }
    }

    /// One HEAD of the bucket (ruling 13).
    ///
    /// # Errors
    /// The `S3Error` of the request.
    pub async fn probe(&self) -> Result<(), S3Error> {
        self.inner.probe().await
    }

    /// PUT of the temp file as the object `name` (multipart over `PART_BYTES`, as `put`).
    ///
    /// # Errors
    /// The `S3Error` of the request.
    pub async fn put_named(&self, name: &ObjectName, temp: TempBlob) -> Result<(), S3Error> {
        self.put_named_with(name, temp, None).await
    }

    /// [`S3Blobs::put_named`] that reads `stop` between the chunks of the body and between the parts: a set flag ends the
    /// upload with `S3Error::Body` (a multipart upload is aborted), so a stop waits for one chunk, not for the whole file.
    ///
    /// # Errors
    /// The `S3Error` of the request; `Body` when `stop` was set.
    pub async fn put_named_until(&self, name: &ObjectName, temp: TempBlob, stop: Arc<AtomicBool>) -> Result<(), S3Error> {
        self.put_named_with(name, temp, Some(stop)).await
    }

    async fn put_named_with(&self, name: &ObjectName, temp: TempBlob, stop: Option<Arc<AtomicBool>>) -> Result<(), S3Error> {
        if temp.path().is_none() {
            return Err(S3Error::BadArgument);
        }
        let key = self.inner.config.named_key(name);
        let sent = async {
            let (path, size) = Inner::stage(&temp).await.map_err(|_| S3Error::Body)?;
            self.inner.send(&key, path, size, stop.as_ref()).await
        };
        let result = sent.await;
        temp.discard().await;
        result
    }

    /// A create-only PUT of the temp file as the object `name`: the request has `If-None-Match: *` (signed), so the service
    /// stores it only when no object has that name. One request: a file over `PART_BYTES` is `BadArgument`.
    ///
    /// # Errors
    /// `S3Error::AlreadyExists` when the object exists (a 412), else the `S3Error` of the request.
    pub async fn put_named_new(&self, name: &ObjectName, temp: TempBlob) -> Result<(), S3Error> {
        if temp.path().is_none() {
            return Err(S3Error::BadArgument);
        }
        let key = self.inner.config.named_key(name);
        let sent = async {
            let (path, size) = Inner::stage(&temp).await.map_err(|_| S3Error::Body)?;
            if size > PART_BYTES {
                return Err(S3Error::BadArgument);
            }
            self.inner.put_new(&key, path, size).await
        };
        let result = sent.await;
        temp.discard().await;
        result
    }

    /// GET of the object `name` (the deadlines, the idle limit and the rate floor of `open`).
    ///
    /// # Errors
    /// `S3Error::NotFound` for a missing object, else the `S3Error` of the request.
    pub async fn open_named(&self, name: &ObjectName) -> Result<BlobStream, S3Error> {
        let key = self.inner.config.named_key(name);
        Inner::open_key(&self.inner, &key, None).await
    }

    /// HEAD of the object `name`.
    ///
    /// # Errors
    /// The `S3Error` of the request.
    pub async fn exists_named(&self, name: &ObjectName) -> Result<bool, S3Error> {
        let key = self.inner.config.named_key(name);
        self.inner.head(&key).await.map(|found| found.is_some())
    }

    /// DELETE of the object `name` (2xx and 404 are done).
    ///
    /// # Errors
    /// The `S3Error` of the request.
    pub async fn delete_named(&self, name: &ObjectName) -> Result<(), S3Error> {
        let key = self.inner.config.named_key(name);
        self.inner.delete_key(&key).await.map(|_| ())
    }

    /// One page of ListObjectsV2 below `under` (a name that ends with `/`, or empty), after `start_after` (a name below
    /// it), at most `max` (1 to 1 000) keys: the names relative to the prefix and their sizes, in key order, and whether
    /// more keys follow.
    ///
    /// The answer is not trusted: it is read to [`LIST_BYTES`], holds at most `max` keys, and each key must be below
    /// the requested prefix, be a checked [`ObjectName`] and come after the one before it (and after `start_after`).
    /// A key that breaks a rule makes the whole page `BadAnswer`, so a caller never reads or deletes a name that it did
    /// not ask for. An `under`, a `start_after` or a `max` that breaks its rule is `BadArgument` and sends nothing.
    ///
    /// # Errors
    /// The `S3Error` of the request, `BadAnswer` for an answer that breaks a rule, or `BadArgument`.
    pub async fn list(&self, under: &str, start_after: Option<&str>, max: usize) -> Result<(Vec<(ObjectName, u64)>, bool), S3Error> {
        let inner = &self.inner;
        let prefix = inner.config.list_prefix(under).ok_or(S3Error::BadArgument)?;
        let after = match start_after {
            Some(after) => {
                let name = ObjectName::new(after).filter(|name| name.as_str().starts_with(under)).ok_or(S3Error::BadArgument)?;
                Some(inner.config.named_key(&name))
            }
            None => None,
        };
        if !(1..=LIST_MAX_KEYS).contains(&max) {
            return Err(S3Error::BadArgument);
        }
        inner.list_page(&prefix, after.as_deref(), max).await
    }

    /// The configuration of the store.
    #[must_use]
    pub fn config(&self) -> &S3Config {
        &self.inner.config
    }
}

impl BlobStore for S3Blobs {
    fn put<'a>(&'a self, hash: &'a str, temp: TempBlob) -> StoreFuture<'a, ()> {
        Box::pin(Inner::put(&self.inner, hash, temp))
    }

    fn open<'a>(&'a self, hash: &'a str, range: Option<ByteRange>) -> StoreFuture<'a, BlobStream> {
        Box::pin(Inner::open(&self.inner, hash, range))
    }

    fn delete<'a>(&'a self, hash: &'a str) -> StoreFuture<'a, bool> {
        Box::pin(self.inner.delete(hash))
    }

    fn exists<'a>(&'a self, hash: &'a str) -> StoreFuture<'a, bool> {
        Box::pin(self.inner.exists(hash))
    }

    fn presign_get<'a>(&'a self, hash: &'a str, get: PresignGet<'a>) -> StoreFuture<'a, Option<String>> {
        Box::pin(self.inner.presign_get(hash, get))
    }

    fn identity(&self) -> StoreIdentity {
        self.inner.config.identity()
    }
}

/// Runs `future`, or gives `None` when `limit` passes first on `clock` (the shape of `routes_http::before` in the
/// binary).
async fn before<T>(clock: &dyn Clock, limit: Duration, future: impl Future<Output = T>) -> Option<T> {
    let at = clock.now_ms().saturating_add(i64::try_from(limit.as_millis()).unwrap_or(i64::MAX));
    let limit = clock.sleep_until(at);
    tokio::select! {
        biased;
        value = future => Some(value),
        () = limit => None,
    }
}

/// The deadline of a request as the whole seconds of its signed life (at least one).
fn whole_seconds(limit: Duration) -> Duration {
    Duration::from_secs((limit.as_secs() + u64::from(limit.subsec_nanos() > 0)).max(1))
}

/// A secret that is 1 to 256 bytes of printable ASCII.
fn secret_is_valid(secret: &str) -> bool {
    (1..=256).contains(&secret.len()) && secret.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

fn bad_hash() -> Error {
    Error::new(ErrorKind::InvalidInput, "a blob hash is 64 lower-case hex characters")
}

/// A refused request is `NotFound` for a 404 of an object, else `Status`.
fn status_error(status: StatusCode, object: bool) -> S3Error {
    if object && status == StatusCode::NOT_FOUND {
        S3Error::NotFound
    } else if status == StatusCode::PRECONDITION_FAILED {
        // Only a create-only put sends a precondition.
        S3Error::AlreadyExists
    } else {
        S3Error::Status(status.as_u16())
    }
}

/// The fixed `kind` and the `status` (0 for none) of an error for a log line.
fn kind_of(error: S3Error) -> (&'static str, u16) {
    match error {
        S3Error::Client => ("client", 0),
        S3Error::NoCredentials => ("no_credentials", 0),
        S3Error::Timeout => ("timeout", 0),
        S3Error::Connect => ("connect", 0),
        S3Error::Status(status) => ("status", status),
        S3Error::Body => ("body", 0),
        S3Error::Busy => ("busy", 0),
        S3Error::BadAnswer => ("bad_answer", 0),
        S3Error::BadArgument => ("bad_argument", 0),
        S3Error::NotFound => ("not_found", 0),
        S3Error::AlreadyExists => ("already_exists", 0),
    }
}

/// What a request has besides its method and its signed URL.
struct Extra {
    body: Option<reqwest::Body>,
    length: Option<u64>,
    /// The first and the last byte of a ranged GET.
    range: Option<(u64, u64)>,
    /// A PUT that the service takes only when the object does not exist (`If-None-Match: *`).
    create_only: bool,
}

impl Extra {
    fn none() -> Extra {
        Extra { body: None, length: None, range: None, create_only: false }
    }
}

impl Inner {
    fn make(
        config: S3Config,
        bucket: Bucket,
        client: reqwest::Client,
        secret: Arc<dyn S3Secret>,
        clock: Arc<dyn Clock>,
        limits: S3Limits,
    ) -> Inner {
        Inner {
            config,
            bucket,
            client,
            secret,
            credentials: Mutex::new(None),
            clock,
            requests: Arc::new(Semaphore::new(limits.requests.max(1))),
            downloads: Arc::new(Semaphore::new(limits.downloads.max(1))),
            limits,
            #[cfg(feature = "test-support")]
            waits: tokio::sync::watch::Sender::new(0),
        }
    }

    fn key_of(&self, hash: &str) -> std::io::Result<String> {
        self.config.object_key(hash).ok_or_else(bad_hash)
    }

    /// The credentials of the current generation of the secret. A change of the generation reads the secret again, on a
    /// blocking thread (the secret of the binary is a read of the database); a missing or invalid secret drops what was kept.
    async fn credentials(&self) -> Result<Arc<Credentials>, S3Error> {
        // The generation is read first: a secret that changes during the read is read again at the next request.
        let generation = self.secret.generation();
        if let Some((kept, credentials)) = &*self.credentials.lock().unwrap_or_else(PoisonError::into_inner)
            && *kept == generation
        {
            return Ok(Arc::clone(credentials));
        }
        let secret = Arc::clone(&self.secret);
        let read = ferrobase_spawn::spawn_blocking(move || secret.secret()).await;
        let valid = match read {
            Ok(Ok(Some(secret))) if secret_is_valid(&secret) => Some(secret),
            _ => None,
        };
        let mut kept = self.credentials.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(secret) = valid else {
            *kept = None;
            return Err(S3Error::NoCredentials);
        };
        let credentials = Arc::new(Credentials::new(self.config.access_key_id(), secret.as_str()));
        *kept = Some((generation, Arc::clone(&credentials)));
        Ok(credentials)
    }

    async fn request_permit(&self) -> Result<OwnedSemaphorePermit, S3Error> {
        if let Ok(permit) = Arc::clone(&self.requests).try_acquire_owned() {
            return Ok(permit);
        }
        #[cfg(feature = "test-support")]
        self.waits.send_modify(|count| *count += 1);
        Arc::clone(&self.requests).acquire_owned().await.map_err(|_| S3Error::Client)
    }

    /// One request: a permit, the signature at the time of the clock, the send and the status line, all inside `limit`.
    /// `backstop` is a limit of the client of reqwest for the whole request with its answer body (none for a download).
    async fn exchange(
        &self,
        method: Method,
        limit: Duration,
        backstop: Option<Duration>,
        extra: Extra,
        sign: impl FnOnce(&Bucket, &Credentials, Duration, &jiff::Timestamp) -> url::Url,
    ) -> Result<(reqwest::Response, OwnedSemaphorePermit), S3Error> {
        let started = async {
            let permit = self.request_permit().await?;
            let credentials = self.credentials().await?;
            let now = jiff::Timestamp::from_millisecond(self.clock.now_ms()).map_err(|_| S3Error::BadAnswer)?;
            let url = sign(&self.bucket, &credentials, whole_seconds(limit), &now);
            let mut request = self.client.request(method, url);
            if let Some(backstop) = backstop {
                request = request.timeout(backstop);
            }
            if let Some(length) = extra.length {
                request = request.header(CONTENT_LENGTH, length);
            }
            if extra.create_only {
                request = request.header(IF_NONE_MATCH, "*");
            }
            if let Some((first, last)) = extra.range {
                request = request.header(RANGE, format!("bytes={first}-{last}"));
            }
            if let Some(body) = extra.body {
                request = request.body(body);
            }
            let response = request.send().await.map_err(|error| S3Error::of_reqwest(&error))?;
            Ok((response, permit))
        };
        before(self.clock.as_ref(), limit, started).await.unwrap_or(Err(S3Error::Timeout))
    }

    /// Reads at most `REFUSAL_BYTES` of a body and drops it, so that a short body leaves a connection that can be reused.
    /// The body is never kept.
    async fn drain(&self, mut response: reqwest::Response) {
        let reading = async {
            let mut left = REFUSAL_BYTES;
            while left > 0 {
                match response.chunk().await {
                    Ok(Some(chunk)) => left = left.saturating_sub(chunk.len()),
                    Ok(None) | Err(_) => break,
                }
            }
        };
        let _ = before(self.clock.as_ref(), self.limits.idle, reading).await;
    }

    async fn refused(&self, response: reqwest::Response, object: bool) -> S3Error {
        let status = response.status();
        self.drain(response).await;
        status_error(status, object)
    }

    async fn checked(&self, response: reqwest::Response, object: bool) -> Result<reqwest::Response, S3Error> {
        if response.status().is_success() { Ok(response) } else { Err(self.refused(response, object).await) }
    }

    /// An XML answer, read into memory to `max_bytes` inside the deadline of a status line.
    async fn read_text(&self, mut response: reqwest::Response, limit: Duration, max_bytes: usize) -> Result<String, S3Error> {
        let reading = async {
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|error| S3Error::of_reqwest(&error))? {
                if body.len() + chunk.len() > max_bytes {
                    return Err(S3Error::BadAnswer);
                }
                body.extend_from_slice(&chunk);
            }
            String::from_utf8(body).map_err(|_| S3Error::BadAnswer)
        };
        before(self.clock.as_ref(), limit, reading).await.unwrap_or(Err(S3Error::Timeout))
    }

    /// A request with no body whose answer is a status only.
    async fn simple(
        &self,
        method: Method,
        sign: impl FnOnce(&Bucket, &Credentials, Duration, &jiff::Timestamp) -> url::Url,
    ) -> Result<(reqwest::Response, OwnedSemaphorePermit), S3Error> {
        let limit = self.limits.headers;
        self.exchange(method, limit, Some(limit.saturating_mul(2)), Extra::none(), sign).await
    }

    /// The size of the object, or `None` when it does not exist. An answer with no valid `Content-Length` gives
    /// `u64::MAX`, which is no size of a real blob.
    async fn head(&self, key: &str) -> Result<Option<u64>, S3Error> {
        let (response, _permit) = self
            .simple(Method::HEAD, |bucket, credentials, life, now| bucket.head_object(Some(credentials), key).sign_with_time(life, now))
            .await?;
        if response.status().is_success() {
            // `Response::content_length` is the size of the (empty) body of a HEAD, so the header is read.
            let length = response.headers().get(CONTENT_LENGTH).and_then(|value| value.to_str().ok()).and_then(|text| text.parse().ok());
            return Ok(Some(length.unwrap_or(u64::MAX)));
        }
        match self.refused(response, true).await {
            S3Error::NotFound => Ok(None),
            error => Err(error),
        }
    }

    async fn probe(&self) -> Result<(), S3Error> {
        let (response, _permit) = self
            .simple(Method::HEAD, |bucket, credentials, life, now| bucket.head_bucket(Some(credentials)).sign_with_time(life, now))
            .await?;
        self.checked(response, false).await.map(|_| ())
    }

    async fn exists(&self, hash: &str) -> std::io::Result<bool> {
        let key = self.key_of(hash)?;
        self.head(&key).await.map(|found| found.is_some()).map_err(S3Error::into_io)
    }

    async fn delete(&self, hash: &str) -> std::io::Result<bool> {
        let key = self.key_of(hash)?;
        self.delete_key(&key).await.map_err(S3Error::into_io)
    }

    /// DELETE of the object at `key`: `Ok(true)` for a 2xx and `Ok(false)` for a 404 (the object is gone either way).
    async fn delete_key(&self, key: &str) -> Result<bool, S3Error> {
        let deleted = async {
            let (response, _permit) = self
                .simple(Method::DELETE, |bucket, credentials, life, now| {
                    bucket.delete_object(Some(credentials), key).sign_with_time(life, now)
                })
                .await?;
            self.checked(response, true).await.map(|_| true)
        };
        match deleted.await {
            Ok(done) => Ok(done),
            // A service that answers 404 for a missing key: the blob is gone, as the local store says.
            Err(S3Error::NotFound) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn presign_get(&self, hash: &str, get: PresignGet<'_>) -> std::io::Result<Option<String>> {
        let key = self.key_of(hash)?;
        let credentials = self.credentials().await.map_err(S3Error::into_io)?;
        let now = jiff::Timestamp::from_millisecond(self.clock.now_ms()).map_err(|_| S3Error::BadAnswer.into_io())?;
        let mut action = self.bucket.get_object(Some(&credentials), &key);
        let query = action.query_mut();
        query.insert("response-content-type", get.content_type);
        query.insert("response-content-disposition", get.disposition);
        query.insert("response-cache-control", get.cache_control);
        // The bound of ruling 12 holds for each caller, not only for the download route.
        Ok(Some(action.sign_with_time(get.life.min(PRESIGN_MAX), &now).to_string()))
    }

    async fn put(self: &Arc<Self>, hash: &str, temp: TempBlob) -> std::io::Result<()> {
        let result = self.put_checked(hash, &temp).await;
        temp.discard().await;
        result
    }

    async fn put_checked(self: &Arc<Self>, hash: &str, temp: &TempBlob) -> std::io::Result<()> {
        let key = self.key_of(hash)?;
        let (path, size) = Self::stage(temp).await?;
        self.send(&key, path, size, None).await.map_err(S3Error::into_io)
    }

    /// The path and the size of the temp file.
    async fn stage(temp: &TempBlob) -> std::io::Result<(PathBuf, u64)> {
        let path = temp.path().ok_or_else(|| Error::other("the temp file is gone"))?;
        let size = tokio::fs::metadata(path).await?.len();
        Ok((path.to_path_buf(), size))
    }

    /// The bytes of the file at `path` as the object `key`. A set `stop` ends the upload between two chunks.
    async fn send(self: &Arc<Self>, key: &str, path: PathBuf, size: u64, stop: Option<&Arc<AtomicBool>>) -> Result<(), S3Error> {
        // Always a PUT, also when the object exists: a DELETE of the sweep that timed out can still be done by the
        // service later, so an object that exists now proves nothing about the row that this put will name.
        if size <= PART_BYTES { self.put_one(key, path, size, stop).await } else { self.put_multipart(key, path, size, stop).await }
    }

    /// One PUT with `Content-Length`, the body streamed from the file inside the `put` deadline.
    async fn put_one(&self, key: &str, path: PathBuf, size: u64, stop: Option<&Arc<AtomicBool>>) -> Result<(), S3Error> {
        let limit = self.limits.put;
        let extra = Extra { body: Some(file_body(path, 0, size, stop.cloned())), length: Some(size), range: None, create_only: false };
        let (response, _permit) = self
            .exchange(Method::PUT, limit, Some(limit.saturating_mul(2)), extra, |bucket, credentials, life, now| {
                bucket.put_object(Some(credentials), key).sign_with_time(life, now)
            })
            .await?;
        self.checked(response, true).await.map(|_| ())
    }

    /// One PUT that the service takes only when no object has the name: `If-None-Match: *`, a signed header.
    async fn put_new(&self, key: &str, path: PathBuf, size: u64) -> Result<(), S3Error> {
        let limit = self.limits.put;
        let extra = Extra { body: Some(file_body(path, 0, size, None)), length: Some(size), range: None, create_only: true };
        let (response, _permit) = self
            .exchange(Method::PUT, limit, Some(limit.saturating_mul(2)), extra, |bucket, credentials, life, now| {
                let mut action = bucket.put_object(Some(credentials), key);
                action.headers_mut().insert("if-none-match", "*");
                action.sign_with_time(life, now)
            })
            .await?;
        self.checked(response, true).await.map(|_| ())
    }

    async fn put_multipart(self: &Arc<Self>, key: &str, path: PathBuf, size: u64, stop: Option<&Arc<AtomicBool>>) -> Result<(), S3Error> {
        let parts = size.div_ceil(PART_BYTES);
        if parts > MAX_PARTS {
            return Err(S3Error::BadAnswer);
        }
        let id = self.create_upload(key).await?;
        let mut guard = AbortOnDrop { inner: Arc::clone(self), key: key.to_string(), id: id.clone(), armed: true };
        let result = match self.send_parts(key, &id, &path, size, parts, stop).await {
            Ok(etags) => self.complete_upload(key, &id, &etags).await,
            Err(error) => Err(error),
        };
        let error = match result {
            Ok(()) => {
                guard.armed = false;
                return Ok(());
            }
            Err(error) => error,
        };
        // A complete that timed out may have finished on the service: an abort would race it. An object of the right
        // size is the finished upload.
        if error == S3Error::Timeout && self.head(key).await == Ok(Some(size)) {
            guard.armed = false;
            return Ok(());
        }
        // Cleared before the inline abort: a cancel of the abort must not send a second one.
        guard.armed = false;
        self.abort_logged(key, &id).await;
        Err(error)
    }

    async fn send_parts(
        &self,
        key: &str,
        id: &str,
        path: &std::path::Path,
        size: u64,
        parts: u64,
        stop: Option<&Arc<AtomicBool>>,
    ) -> Result<Vec<String>, S3Error> {
        let mut etags = Vec::new();
        for number in 1..=parts {
            if stop.is_some_and(|stop| stop.load(Ordering::SeqCst)) {
                return Err(S3Error::Body);
            }
            let start = (number - 1) * PART_BYTES;
            let len = PART_BYTES.min(size - start);
            let number = u16::try_from(number).map_err(|_| S3Error::BadAnswer)?;
            let body = file_body(path.to_path_buf(), start, len, stop.cloned());
            etags.push(self.upload_part(key, id, number, body, len).await?);
        }
        Ok(etags)
    }

    async fn create_upload(&self, key: &str) -> Result<String, S3Error> {
        let (response, _permit) = self
            .simple(Method::POST, |bucket, credentials, life, now| {
                bucket.create_multipart_upload(Some(credentials), key).sign_with_time(life, now)
            })
            .await?;
        let response = self.checked(response, true).await?;
        let text = self.read_text(response, self.limits.headers, XML_BYTES).await?;
        let parsed = CreateMultipartUpload::parse_response(&text).map_err(|_| S3Error::BadAnswer)?;
        Ok(parsed.upload_id().to_string())
    }

    async fn upload_part(&self, key: &str, id: &str, number: u16, body: reqwest::Body, len: u64) -> Result<String, S3Error> {
        let limit = self.limits.put;
        let extra = Extra { body: Some(body), length: Some(len), range: None, create_only: false };
        let (response, _permit) = self
            .exchange(Method::PUT, limit, Some(limit.saturating_mul(2)), extra, |bucket, credentials, life, now| {
                bucket.upload_part(Some(credentials), key, number, id).sign_with_time(life, now)
            })
            .await?;
        let response = self.checked(response, true).await?;
        let etag = response.headers().get(ETAG).and_then(|value| value.to_str().ok()).ok_or(S3Error::BadAnswer)?;
        Ok(etag.to_string())
    }

    async fn complete_upload(&self, key: &str, id: &str, etags: &[String]) -> Result<(), S3Error> {
        let body = CompleteMultipartUpload::new(&self.bucket, None, key, id, etags.iter().map(String::as_str)).body();
        let limit = COMPLETE_LIMIT;
        let extra = Extra { body: Some(reqwest::Body::from(body)), length: None, range: None, create_only: false };
        // The status line and the body together have the one limit: a service that completes a large upload answers
        // at the end of the work, and pads the body while it works.
        let whole = async {
            let (response, _permit) = self
                .exchange(Method::POST, limit, Some(limit.saturating_mul(2)), extra, |bucket, credentials, life, now| {
                    CompleteMultipartUpload::new(bucket, Some(credentials), key, id, etags.iter().map(String::as_str))
                        .sign_with_time(life, now)
                })
                .await?;
            let response = self.checked(response, true).await?;
            // S3 can answer 200 and still fail: the body must be the success document.
            let text = self.read_text(response, limit, XML_BYTES).await?;
            CompleteMultipartUploadResponse::parse(&text).map(|_| ()).map_err(|_| S3Error::BadAnswer)
        };
        before(self.clock.as_ref(), limit, whole).await.unwrap_or(Err(S3Error::Timeout))
    }

    async fn abort_upload(&self, key: &str, id: &str) -> Result<(), S3Error> {
        let (response, _permit) = self
            .simple(Method::DELETE, |bucket, credentials, life, now| {
                bucket.abort_multipart_upload(Some(credentials), key, id).sign_with_time(life, now)
            })
            .await?;
        self.checked(response, true).await.map(|_| ())
    }

    /// One abort; its error is logged and dropped (the caller returns the first error).
    async fn abort_logged(&self, key: &str, id: &str) {
        if let Err(error) = self.abort_upload(key, id).await {
            let (kind, status) = kind_of(error);
            tracing::warn!(target: "ferrobase_s3", kind, status, "s3_abort_failed");
        }
    }

    async fn open(self: &Arc<Self>, hash: &str, range: Option<ByteRange>) -> std::io::Result<BlobStream> {
        let key = self.key_of(hash)?;
        Self::open_key(self, &key, range).await.map_err(S3Error::into_io)
    }

    /// One page of a list: the checks of [`S3Blobs::list`] on the answer. `prefix` and `after` are full keys.
    async fn list_page(&self, prefix: &str, after: Option<&str>, max: usize) -> Result<(Vec<(ObjectName, u64)>, bool), S3Error> {
        let limit = self.limits.headers;
        let whole = async {
            let (response, _permit) = self
                .simple(Method::GET, |bucket, credentials, life, now| {
                    let mut action = bucket.list_objects_v2(Some(credentials));
                    action.with_prefix(prefix);
                    if let Some(after) = after {
                        action.with_start_after(after);
                    }
                    action.with_max_keys(max);
                    action.sign_with_time(life, now)
                })
                .await?;
            let response = self.checked(response, false).await?;
            let text = self.read_text(response, limit, LIST_BYTES).await?;
            let parsed = ListObjectsV2::parse_response(&text).map_err(|_| S3Error::BadAnswer)?;
            if parsed.contents.len() > max {
                return Err(S3Error::BadAnswer);
            }
            let mut page = Vec::with_capacity(parsed.contents.len());
            // Each key is after the one before it and after the start: a service that repeats or turns back would
            // make a caller that pages with `start_after` loop for ever.
            let mut last = after;
            for content in &parsed.contents {
                let key = content.key.as_str();
                let in_order = last.is_none_or(|last| key > last);
                let name = self.config.name_of_key(key).filter(|_| key.starts_with(prefix) && in_order);
                let (Some(name), Some(size)) = (name, content.size) else {
                    return Err(S3Error::BadAnswer);
                };
                page.push((name, size));
                last = Some(key);
            }
            Ok((page, parsed.next_continuation_token.is_some()))
        };
        before(self.clock.as_ref(), limit, whole).await.unwrap_or(Err(S3Error::Timeout))
    }

    /// A GET of the object at `key` (the whole object, or `range`).
    async fn open_key(self: &Arc<Self>, key: &str, range: Option<ByteRange>) -> Result<BlobStream, S3Error> {
        if range.is_some_and(|range| range.len == 0) {
            // The sender is dropped, so the stream is empty at once.
            let (_sender, receiver) = mpsc::channel(1);
            return Ok(BlobStream::from_chunks(receiver, None));
        }
        let permit = Arc::clone(&self.downloads).try_acquire_owned().map_err(|_| S3Error::Busy)?;
        let bounds = range.map(|range| (range.start, range.start.saturating_add(range.len - 1)));
        let extra = Extra { body: None, length: None, range: bounds, create_only: false };
        let (response, _request_permit) = self
            .exchange(Method::GET, self.limits.headers, None, extra, |bucket, credentials, life, now| {
                bucket.get_object(Some(credentials), key).sign_with_time(life, now)
            })
            .await?;

        let status = response.status();
        let expected = if range.is_some() { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK };
        if status == expected {
            let (sender, receiver) = mpsc::channel(DOWNLOAD_CHUNKS);
            ferrobase_spawn::spawn(pump(response, sender, Arc::clone(&self.clock), self.limits.idle));
            return Ok(BlobStream::from_chunks(receiver, Some(permit)));
        }
        if range.is_some() && status == StatusCode::RANGE_NOT_SATISFIABLE {
            // A start at or past the end is an empty range, as in the local store.
            self.drain(response).await;
            let (_sender, receiver) = mpsc::channel(1);
            return Ok(BlobStream::from_chunks(receiver, None));
        }
        if status.is_success() {
            // A range that S3 did not honor (a 200 for a range, or a 206 for a whole blob).
            return Err(S3Error::BadAnswer);
        }
        Err(self.refused(response, true).await)
    }
}

/// An abort that a cancelled upload sends: the drop of the future of a `put` that is past the create sends the abort of
/// its upload in a task (no part is left in the bucket after a stop). An upload that ends by itself clears `armed`.
struct AbortOnDrop {
    inner: Arc<Inner>,
    key: String,
    id: String,
    armed: bool,
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // Outside a runtime the abort cannot be sent; the bucket's lifecycle rule removes the parts.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let inner = Arc::clone(&self.inner);
            let key = std::mem::take(&mut self.key);
            let id = std::mem::take(&mut self.id);
            ferrobase_spawn::spawn_on(&runtime, async move { inner.abort_logged(&key, &id).await });
        }
    }
}

/// The state of the body of an upload: a file, read in chunks of 64 KiB from `start` for `left` bytes.
struct Reading {
    path: PathBuf,
    start: u64,
    left: u64,
    file: Option<tokio::fs::File>,
    /// A flag that ends the body before its next chunk (`put_named_until`).
    stop: Option<Arc<AtomicBool>>,
}

async fn next_piece(mut state: Reading) -> Result<Option<(Bytes, Reading)>, Error> {
    if state.left == 0 {
        return Ok(None);
    }
    if state.stop.as_ref().is_some_and(|stop| stop.load(Ordering::SeqCst)) {
        // The request fails: an upload that was stopped never ends short as if it were whole.
        return Err(Error::from(ErrorKind::Interrupted));
    }
    let mut file = match state.file.take() {
        Some(file) => file,
        None => {
            let mut file = tokio::fs::File::open(&state.path).await?;
            file.seek(SeekFrom::Start(state.start)).await?;
            file
        }
    };
    let size = usize::try_from(state.left.min(UPLOAD_CHUNK)).unwrap_or(usize::MAX);
    let mut buffer = vec![0_u8; size];
    let read = file.read(&mut buffer).await?;
    if read == 0 {
        // The file is shorter than the length that was promised: the request must fail, not end short.
        return Err(Error::from(ErrorKind::UnexpectedEof));
    }
    buffer.truncate(read);
    state.left = state.left.saturating_sub(u64::try_from(read).unwrap_or(u64::MAX));
    state.file = Some(file);
    Ok(Some((Bytes::from(buffer), state)))
}

/// The body of an upload: `len` bytes of the file at `path` from `start`, in chunks of 64 KiB. No part is in memory.
fn file_body(path: PathBuf, start: u64, len: u64, stop: Option<Arc<AtomicBool>>) -> reqwest::Body {
    let state = Reading { path, start, left: len, file: None, stop };
    reqwest::Body::wrap_stream(futures_util::stream::try_unfold(state, next_piece))
}

/// Gives the chunks of a download to the stream. A chunk that does not come inside `idle`, a body that is cut and a
/// download below the floor of the speed give an `Err` and end the task; the task also ends when the stream is dropped,
/// at once, so a stop that drops its streams closes their connections.
async fn pump(mut response: reqwest::Response, sender: mpsc::Sender<std::io::Result<Bytes>>, clock: Arc<dyn Clock>, idle: Duration) {
    // The bytes and the waiting of the current window of the floor of the speed.
    let mut bytes = 0_u64;
    let mut waited_ms = 0_u64;
    loop {
        let began = clock.now_ms();
        let read = tokio::select! {
            biased;
            () = sender.closed() => return,
            read = before(clock.as_ref(), idle, response.chunk()) => read,
        };
        // Only the wait for the service counts: a slow reader of the stream does not make a download slow.
        waited_ms = waited_ms.saturating_add(u64::try_from(clock.now_ms().saturating_sub(began)).unwrap_or(0));
        let item = match read {
            None => Err(S3Error::Timeout.into_io()),
            Some(Err(_)) => Err(Error::new(ErrorKind::UnexpectedEof, S3Error::Body.to_string())),
            Some(Ok(None)) => return,
            Some(Ok(Some(chunk))) => {
                bytes = bytes.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
                if download_too_slow(bytes, waited_ms) {
                    Err(S3Error::Timeout.into_io())
                } else {
                    if waited_ms >= RATE_GRACE_MS {
                        // A window that passed starts again: a fast start must not hide a later drip.
                        bytes = 0;
                        waited_ms = 0;
                    }
                    Ok(chunk)
                }
            }
        };
        let last = item.is_err();
        if !deliver(&sender, item).await || last {
            return;
        }
    }
}

async fn deliver(sender: &mpsc::Sender<std::io::Result<Bytes>>, item: std::io::Result<Bytes>) -> bool {
    tokio::select! {
        biased;
        () = sender.closed() => false,
        sent = sender.send(item) => sent.is_ok(),
    }
}
