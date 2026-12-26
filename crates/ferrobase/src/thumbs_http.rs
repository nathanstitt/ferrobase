//! The thumbnail route `GET` and `HEAD /api/files/<id>/thumb/<size>` (part 1e-5, Task 10).
//!
//! The access of a thumbnail is the access of its file (`files_http::access_of`), and the size must be one of the sizes of
//! the field that holds the file. Both checks come before any read of a blob or any decode. A thumbnail is made at the
//! first request: at most `THUMB_DECODES` decodes run at one time, two requests for one thumbnail share one decode, and
//! a source that cannot be decoded is recorded, so it is not decoded again. A fault of the store or of the disk is not a
//! property of the bytes: it answers 500 (or 503) and records nothing.
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::Method;
use axum::http::request::Parts;
use axum::response::Response;
use ferrobase_data::files::{FilePlace, FileRecord, Files, SourceCopy, SourceError};
use ferrobase_data::{Clock, FieldType, is_ulid};
use ferrobase_thumbs::{SOURCE_MAX_BYTES, SourceFormat, ThumbError, ThumbSize, make_thumb};
use tokio::sync::{OwnedMutexGuard, OwnedSemaphorePermit, Semaphore, TryAcquireError};

use ferrobase_js::ScopeNeed;

use crate::files_http::{Admit, FileService, Served, access_of, not_found, send_served};
use crate::routes_http::{before, busy, error_answer, refuse, refused, request_client};
use serde_json::json;

/// The decodes at one time (ruling 15).
pub const THUMB_DECODES: usize = 2;

/// The source copies at one time: each copy is a temp file of at most 64 MiB, so the temp disk of thumbnails is bounded
/// by 4 × 64 MiB.
pub const THUMB_COPIES: usize = 4;

/// The longest time, on the clock, of the wait for the key of a thumbnail, the copy of its source and the wait for a
/// decode permit together.
pub const THUMB_WAIT: Duration = Duration::from_secs(30);

/// The most requests that make or wait for a thumbnail at one time: a request counts from its first wait to the store of
/// its WebP (the work of another request, the copy of the source, a permit, the decode and the store).
pub const THUMB_WAITING: usize = 64;

/// The `Content-Disposition` of a thumbnail.
const DISPOSITION: &str = "inline; filename=\"thumb.webp\"";

/// The thumbnail work of a file service: the decode permits and the work in flight by (hash, size).
pub struct ThumbWork {
    permits: Arc<Semaphore>,
    /// The copy permits (`THUMB_COPIES`): one lives with its temp copy until the decode ends.
    copies: Arc<Semaphore>,
    keys: Mutex<HashMap<(String, String), InFlight>>,
    /// The requests that make or wait for a thumbnail now (at most `THUMB_WAITING`).
    waiting: AtomicUsize,
    /// The counts of the decodes and of the waits, and (in the tests) the holds of decodes.
    hooks: hooks::Hooks,
}

/// The lock of one thumbnail and the count of the requests that hold or wait for it.
struct InFlight {
    cell: Arc<tokio::sync::Mutex<()>>,
    users: usize,
}

/// The place of a request in the work of one thumbnail: it holds the lock of the key until it drops. The drop, also of a
/// request that is dropped while it waits, gives the place back, and the last one removes the key from the map.
struct KeyLease {
    work: Arc<ThumbWork>,
    key: (String, String),
    guard: Option<OwnedMutexGuard<()>>,
}

/// A place among the requests that wait; the drop gives it back.
struct Waiting(Arc<ThumbWork>);

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Drop for KeyLease {
    fn drop(&mut self) {
        // The lock goes before the count, so a request that waits goes on at once.
        drop(self.guard.take());
        let mut keys = self.work.keys.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(flight) = keys.get_mut(&self.key) {
            flight.users = flight.users.saturating_sub(1);
            if flight.users == 0 {
                keys.remove(&self.key);
            }
        }
    }
}

impl Default for ThumbWork {
    fn default() -> ThumbWork {
        ThumbWork::new()
    }
}

impl ThumbWork {
    /// The work of a service: `THUMB_DECODES` permits and no work in flight.
    #[must_use]
    pub fn new() -> ThumbWork {
        ThumbWork {
            permits: Arc::new(Semaphore::new(THUMB_DECODES)),
            copies: Arc::new(Semaphore::new(THUMB_COPIES)),
            keys: Mutex::new(HashMap::new()),
            waiting: AtomicUsize::new(0),
            hooks: hooks::Hooks::default(),
        }
    }

    /// The lease of the thumbnail (`hash`, `size`): it waits while another request holds the thumbnail.
    async fn lock_key(self: &Arc<ThumbWork>, hash: &str, size: &str) -> KeyLease {
        let key = (hash.to_string(), size.to_string());
        let cell = {
            let mut keys = self.keys.lock().unwrap_or_else(PoisonError::into_inner);
            let flight = keys.entry(key.clone()).or_insert_with(|| InFlight { cell: Arc::new(tokio::sync::Mutex::new(())), users: 0 });
            flight.users += 1;
            flight.cell.clone()
        };
        // The lease exists before the wait, so a request that is dropped in the wait still gives its place back.
        let mut lease = KeyLease { work: self.clone(), key, guard: None };
        let guard = match cell.clone().try_lock_owned() {
            Ok(guard) => guard,
            Err(_) => {
                self.note_key_wait();
                cell.lock_owned().await
            }
        };
        lease.guard = Some(guard);
        lease
    }

    /// A place among the requests that wait, or `None` when `THUMB_WAITING` wait already.
    fn waiting(self: &Arc<ThumbWork>) -> Option<Waiting> {
        if self.waiting.fetch_add(1, Ordering::SeqCst) >= THUMB_WAITING {
            self.waiting.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Waiting(self.clone()))
    }

    /// A decode permit, or `None` when the semaphore is closed (it never is).
    async fn permit(&self) -> Option<OwnedSemaphorePermit> {
        match self.permits.clone().try_acquire_owned() {
            Ok(permit) => Some(permit),
            Err(TryAcquireError::NoPermits) => {
                self.note_permit_wait();
                self.permits.clone().acquire_owned().await.ok()
            }
            Err(TryAcquireError::Closed) => None,
        }
    }

    /// A copy permit, or `None` when the semaphore is closed (it never is).
    async fn copy_permit(&self) -> Option<OwnedSemaphorePermit> {
        match self.copies.clone().try_acquire_owned() {
            Ok(permit) => Some(permit),
            Err(TryAcquireError::NoPermits) => {
                self.hooks.copy_waits.send_modify(|count| *count += 1);
                self.copies.clone().acquire_owned().await.ok()
            }
            Err(TryAcquireError::Closed) => None,
        }
    }

    fn note_key_wait(&self) {
        self.hooks.key_waits.send_modify(|count| *count += 1);
    }

    fn note_permit_wait(&self) {
        self.hooks.permit_waits.send_modify(|count| *count += 1);
    }

    /// The start of a decode: it is counted, and a held decode waits here (no hold exists outside the tests).
    async fn decode_starts(&self) {
        self.hooks.starts().await;
    }

    /// (feature `test-support`) The next decode panics inside its blocking thread.
    #[cfg(feature = "test-support")]
    pub fn panic_next_decode(&self) {
        self.hooks.panic_next.store(true, Ordering::SeqCst);
    }

    /// (feature `test-support`) The count of decodes that started.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn decodes(&self) -> usize {
        self.hooks.decodes.load(Ordering::SeqCst)
    }

    /// (feature `test-support`) The next decode waits before it starts until the hold is released.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn hold_decode(&self) -> DecodeHold {
        self.hooks.hold()
    }

    /// (feature `test-support`) The count of requests that waited for a decode permit, counted before the wait.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn permit_waits(&self) -> tokio::sync::watch::Receiver<u64> {
        self.hooks.permit_waits.subscribe()
    }

    /// (feature `test-support`) The count of requests that waited for a copy permit, counted before the wait.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn copy_waits(&self) -> tokio::sync::watch::Receiver<u64> {
        self.hooks.copy_waits.subscribe()
    }

    /// (feature `test-support`) The count of requests that count in `THUMB_WAITING` now.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn waiting_now(&self) -> usize {
        self.waiting.load(Ordering::SeqCst)
    }

    /// (feature `test-support`) The count of requests that waited for the work of another request on the same thumbnail.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn key_waits(&self) -> tokio::sync::watch::Receiver<u64> {
        self.hooks.key_waits.subscribe()
    }
}

/// (feature `test-support`) A held decode: `reached` returns when a decode waits at the hold.
#[cfg(feature = "test-support")]
pub struct DecodeHold {
    reached: Arc<tokio::sync::Notify>,
    release: tokio::sync::oneshot::Sender<()>,
}

#[cfg(feature = "test-support")]
impl DecodeHold {
    /// Returns when a decode waits at this hold.
    pub async fn reached(&self) {
        self.reached.notified().await;
    }

    /// Lets the decode that waits at this hold (or the one that comes to it) go on.
    pub fn release(self) {
        // The decode is gone when the receiver is: nothing to release.
        let _ = self.release.send(());
    }
}

mod hooks {
    use std::collections::VecDeque;
    #[cfg(feature = "test-support")]
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};

    use tokio::sync::{Notify, oneshot, watch};

    #[cfg(feature = "test-support")]
    use super::DecodeHold;

    /// The side of a hold that the decode sees.
    struct Slot {
        reached: Arc<Notify>,
        release: oneshot::Receiver<()>,
    }

    /// The counts of the decodes and of the waits, and the holds that a test sets (none outside the tests).
    pub(super) struct Hooks {
        pub(super) decodes: AtomicUsize,
        pub(super) permit_waits: watch::Sender<u64>,
        pub(super) key_waits: watch::Sender<u64>,
        pub(super) copy_waits: watch::Sender<u64>,
        holds: Mutex<VecDeque<Slot>>,
        #[cfg(feature = "test-support")]
        pub(super) panic_next: AtomicBool,
    }

    impl Default for Hooks {
        fn default() -> Hooks {
            Hooks {
                decodes: AtomicUsize::new(0),
                permit_waits: watch::channel(0).0,
                key_waits: watch::channel(0).0,
                copy_waits: watch::channel(0).0,
                holds: Mutex::new(VecDeque::new()),
                #[cfg(feature = "test-support")]
                panic_next: AtomicBool::new(false),
            }
        }
    }

    /// The step that runs on the blocking thread before the decode: a test makes it panic, as a decoder fault does.
    #[cfg(feature = "test-support")]
    pub(super) fn before_decode(hooks: &Hooks) -> impl FnOnce() + Send + 'static {
        let boom = hooks.panic_next.swap(false, Ordering::SeqCst);
        move || {
            assert!(!boom, "a test decoder panic");
        }
    }

    /// The step that runs on the blocking thread before the decode: none outside the tests.
    #[cfg(not(feature = "test-support"))]
    pub(super) fn before_decode(_hooks: &Hooks) -> impl FnOnce() + Send + 'static {
        || {}
    }

    impl Hooks {
        #[cfg(feature = "test-support")]
        pub(super) fn hold(&self) -> DecodeHold {
            let reached = Arc::new(Notify::new());
            let (release, wait) = oneshot::channel();
            self.holds.lock().unwrap_or_else(PoisonError::into_inner).push_back(Slot { reached: reached.clone(), release: wait });
            DecodeHold { reached, release }
        }

        /// Counts a decode and waits at the oldest hold, if there is one. A dropped hold releases.
        pub(super) async fn starts(&self) {
            self.decodes.fetch_add(1, Ordering::SeqCst);
            let slot = self.holds.lock().unwrap_or_else(PoisonError::into_inner).pop_front();
            if let Some(slot) = slot {
                slot.reached.notify_one();
                let _ = slot.release.await;
            }
        }
    }
}

/// `GET` and `HEAD /api/files/{id}/thumb/{size}`.
pub(crate) async fn thumb(
    State(service): State<Arc<FileService>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path((id, size)): Path<(String, String)>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let head = parts.method == Method::HEAD;
    let mut response = serve(&service, &parts, peer.ip(), &id, &size, head).await;
    if head {
        *response.body_mut() = Body::empty();
    }
    response
}

/// `415 thumb_unsupported`.
fn unsupported(message: &str) -> Response {
    refuse(415, "thumb_unsupported", message)
}

async fn serve(service: &Arc<FileService>, parts: &Parts, peer: IpAddr, id: &str, size_text: &str, head: bool) -> Response {
    let headers = &parts.headers;
    if let Err(refusal) = service.caller.admit(request_client(service.caller.as_ref(), headers, peer)) {
        return refused(&refusal);
    }
    // A size that is no size gives the answer of a file that is not there: nothing is read for it.
    if ThumbSize::parse(size_text).is_none() || !is_ulid(id) {
        return not_found();
    }
    let Some(files) = (service.files)() else { return busy() };
    // A thumbnail shows the file, so it has the access of its file: a bearer needs the scope `read` (fix H).
    let (record, access) = match access_of(service, parts, peer, (&files, id), (Admit::Any(ScopeNeed::Read), None)).await {
        Ok(found) => found,
        Err(response) => return *response,
    };
    let (hash, bytes) = match thumb_blob(service.thumb_work(), &service.clock, &files, &record, size_text).await {
        Ok(thumb) => thumb,
        Err(failure) => return answer_of(service, &record.id, failure),
    };
    let served = Served {
        file: &record.id,
        hash: &hash,
        size: bytes,
        file_type: "image/webp",
        disposition: DISPOSITION.to_string(),
        public: record.is_public_and_held(),
        request_id: None,
    };
    send_served(&files, &served, access, headers, head, service).await
}

/// Whether `size` (as text) is one of the `thumbs` of the file field at `place`.
fn field_has_size(files: &Files, place: &FilePlace, size: &str) -> bool {
    let schema = files.database().schema();
    let Some(field) = schema.collections.get(&place.collection).and_then(|collection| collection.fields.get(&place.field)) else {
        return false;
    };
    matches!(&field.field_type, FieldType::File(options) if options.thumbs.iter().any(|entry| entry == size))
}

/// Why there is no thumbnail. The route and server code each give it their own answer.
#[derive(Debug)]
pub(crate) enum ThumbFailure {
    /// No such thumbnail: the file has no such size, or it went.
    NotFound,
    /// A limit of the thumbnail work, or the store has all its streams in use.
    Busy,
    /// The thumbnail cannot be stored now.
    ReadOnly,
    /// The bytes or the type give no thumbnail, with the message of the answer.
    Unsupported(&'static str),
    /// A fault of the store or of the disk, with the cause for the one log line. No byte and no name of a file.
    Fault(String),
}

/// The message of a source that cannot be decoded.
const UNDECODABLE: &str = "the image cannot be made into a thumbnail";

/// The answer of the route for `failure` of the file `file`.
fn answer_of(service: &FileService, file: &str, failure: ThumbFailure) -> Response {
    match failure {
        ThumbFailure::NotFound => not_found(),
        ThumbFailure::Busy => busy(),
        ThumbFailure::ReadOnly => crate::routes_http::read_only(),
        ThumbFailure::Unsupported(message) => unsupported(message),
        ThumbFailure::Fault(cause) => thumb_fault(service, file, &cause),
    }
}

/// The hash and the length of the thumbnail `size_text` of `record`, made now if no request made it before. It checks no
/// access: the caller does that first.
pub(crate) async fn thumb_blob(
    work: &Arc<ThumbWork>,
    clock: &Arc<dyn Clock>,
    files: &Arc<Files>,
    record: &FileRecord,
    size_text: &str,
) -> Result<(String, u64), ThumbFailure> {
    let Some(size) = ThumbSize::parse(size_text) else { return Err(ThumbFailure::NotFound) };
    // An unattached file and the mark of a replace have no field, so they have no sizes.
    let Some(place) = record.place.as_ref().filter(|place| !place.is_mark()) else { return Err(ThumbFailure::NotFound) };
    if !field_has_size(files, place, size_text) {
        return Err(ThumbFailure::NotFound);
    }
    let Some(format) = SourceFormat::of_type(&record.file_type) else {
        return Err(ThumbFailure::Unsupported("no thumbnail for this type"));
    };
    if let Some(found) = recorded(files, record, size_text).await? {
        return Ok(found);
    }
    // The place lives to the end of the request: the copy of the source, the decode and the store of the WebP all count
    // in `THUMB_WAITING`, so the temp copies and the encoded thumbnails in memory are bounded too.
    let Some(_place) = work.waiting() else { return Err(ThumbFailure::Busy) };
    // One deadline from here covers the wait for the thumbnail of another request, the copy of the source and the wait
    // for a permit.
    let turn = before(clock.as_ref(), THUMB_WAIT, wait_for_turn(work, files, record, size_text)).await;
    let (_lease, copy, permit) = match turn {
        None => return Err(ThumbFailure::Busy),
        Some(Err(failure)) => return Err(failure),
        Some(Ok(Turn::Made(thumb))) => return Ok(thumb),
        Some(Ok(Turn::Decode { lease, copy, permit })) => (lease, copy, permit),
    };
    work.decode_starts().await;
    let before_decode = hooks::before_decode(&work.hooks);
    let made = decode(permit, copy, format, size, before_decode).await;
    match made {
        // A decoder that panics does so on these bytes each time: a property of the bytes, so it is recorded.
        Err(error) if error.is_panic() => Err(failed(files, record, size_text, ThumbError::Undecodable).await),
        Err(_) => Err(ThumbFailure::Fault("the task that makes the thumbnail was cancelled".to_string())),
        Ok(Ok(thumb)) => match files.put_thumb(&record.hash, size_text, thumb.webp).await {
            Ok(Some(stored)) => Ok(stored),
            // No file row names the blob any more: the file went while the thumbnail was made.
            Ok(None) => Err(ThumbFailure::NotFound),
            // Read-only mode (plan 9-1, ruling 14): the thumbnail is not stored, and the client asks again later.
            Err(ferrobase_data::files::PutError::ReadOnly) => Err(ThumbFailure::ReadOnly),
            Err(error) => Err(ThumbFailure::Fault(format!("the thumbnail could not be stored: {error:?}"))),
        },
        Ok(Err(error)) if error.is_permanent() => Err(failed(files, record, size_text, error).await),
        Ok(Err(error)) => Err(ThumbFailure::Fault(format!("the source of the thumbnail could not be read: {error}"))),
    }
}

/// What a request has after its wait.
enum Turn {
    /// A request that came before made the thumbnail (or its failure is recorded: that is the `Err` of the wait).
    Made((String, u64)),
    /// This request makes the thumbnail: it holds the key, the copy of the source and a decode permit.
    Decode { lease: KeyLease, copy: HeldCopy, permit: OwnedSemaphorePermit },
}

/// The copy of a source with its copy permit: the permit goes only with the temp file, so at most `THUMB_COPIES` temp
/// copies exist at one time.
struct HeldCopy {
    copy: SourceCopy,
    permit: OwnedSemaphorePermit,
}

/// The wait of a request: for the key of the thumbnail, then (when no request made it meanwhile) a copy permit and the
/// copy of the source, then a decode permit. The copy comes before the decode permit, so a slow store holds no decode
/// permit: that permit covers only the decode and the encode.
async fn wait_for_turn(work: &Arc<ThumbWork>, files: &Arc<Files>, record: &FileRecord, size: &str) -> Result<Turn, ThumbFailure> {
    let lease = work.lock_key(&record.hash, size).await;
    // The request that held the key has made the thumbnail or recorded its failure: read its result.
    if let Some(found) = recorded(files, record, size).await? {
        return Ok(Turn::Made(found));
    }
    let Some(copy_permit) = work.copy_permit().await else { return Err(ThumbFailure::Busy) };
    let copy = match files.source_copy(record, SOURCE_MAX_BYTES).await {
        Ok(copy) => copy,
        // The row says the file is too large: a property of the file, so it is recorded.
        Err(SourceError::TooLarge) => return Err(failed(files, record, size, ThumbError::SourceTooLarge).await),
        // A blob that is gone and a fault of the store are not a property of the bytes: no record, and the next request tries again.
        Err(SourceError::Missing) => return Err(source_fault(files, record, io::ErrorKind::NotFound).await),
        Err(SourceError::Store(kind)) => return Err(source_fault(files, record, kind).await),
    };
    match work.permit().await {
        Some(permit) => Ok(Turn::Decode { lease, copy: HeldCopy { copy, permit: copy_permit }, permit }),
        None => Err(ThumbFailure::Busy),
    }
}

/// `500 server_error` for a thumbnail, with the request id in the answer and in the one log line.
fn thumb_fault(service: &FileService, file: &str, cause: &str) -> Response {
    let request = service.request_id("thumb");
    tracing::error!(%request, %file, %cause, "a thumbnail request failed");
    error_answer(500, &json!({ "code": "server_error", "message": "the server could not make the thumbnail", "requestId": request }), None)
}

/// The decode on a blocking thread. The permits and the copy live in the closure until the decode ends, also when the
/// request is dropped: the bounds of the decodes and of the copies at one time and the temp file of the copy do not
/// depend on the request.
async fn decode(
    permit: OwnedSemaphorePermit,
    held: HeldCopy,
    format: SourceFormat,
    size: ThumbSize,
    before_decode: impl FnOnce() + Send + 'static,
) -> Result<Result<ferrobase_thumbs::Thumb, ThumbError>, tokio::task::JoinError> {
    ferrobase_log::spawn_blocking(move || {
        let _permit = permit;
        // The whole copy and its permit move in, so the temp file and the permit go with the closure, not the request.
        let HeldCopy { copy, permit: _copy_permit } = held;
        before_decode();
        make_thumb(copy.file, format, size)
    })
    .await
}

/// The thumbnail of a request that came before: `Some` for a recorded thumbnail, the 415 for a recorded failure, `None`
/// for no record.
async fn recorded(files: &Arc<Files>, record: &FileRecord, size: &str) -> Result<Option<(String, u64)>, ThumbFailure> {
    match files.thumb(&record.hash, size).await {
        Ok(None) => Ok(None),
        Ok(Some(Some(thumb))) => Ok(Some(thumb)),
        Ok(Some(None)) => Err(ThumbFailure::Unsupported(UNDECODABLE)),
        Err(error) => Err(ThumbFailure::Fault(format!("the row of the thumbnail could not be read: {}", error.code))),
    }
}

/// The record of a decode that failed by a property of the bytes, and the 415. The log line has the fixed text of the
/// error, the first 12 characters of the hash and the size; no byte of the image.
async fn failed(files: &Arc<Files>, record: &FileRecord, size: &str, error: ThumbError) -> ThumbFailure {
    tracing::warn!(error = %error, hash = record.hash.get(..12).unwrap_or_default(), size, "thumb_failed");
    if let Err(fault) = files.thumb_failed(&record.hash, size).await {
        // The answer is the same; the next request decodes again, and the limits hold for that too.
        tracing::warn!(code = fault.code, "the failed decode of a thumbnail could not be recorded");
    }
    ThumbFailure::Unsupported(UNDECODABLE)
}

/// The answer for a source that cannot be copied: the path of a blob that cannot be opened.
/// A store with all its streams in use asks the client to come again; a blob that is gone with its row (a delete that
/// raced the request) is a 404; each other fault is a 500.
async fn source_fault(files: &Arc<Files>, record: &FileRecord, kind: io::ErrorKind) -> ThumbFailure {
    if kind == io::ErrorKind::WouldBlock {
        return ThumbFailure::Busy;
    }
    if kind == io::ErrorKind::NotFound {
        let (files, id) = (files.clone(), record.id.clone());
        if matches!(ferrobase_log::spawn_blocking(move || files.get(&id)).await, Ok(Ok(None))) {
            return ThumbFailure::NotFound;
        }
    }
    ThumbFailure::Fault(format!("the blob {} of the file row cannot be read: {kind:?}", record.hash))
}
