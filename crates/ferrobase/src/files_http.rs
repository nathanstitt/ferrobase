//! The files of the HTTP layer (part 1e-2): the MAC key of file URLs and the upload `POST /api/files`.
//!
//! An upload goes in this order: the throttle of the caller source, the plain HTTP rule, the bearer and its caller with
//! the scope `write`, the `Content-Length` against the limit, the name, a slot, and then the body, which a pump reads
//! frame by frame into a channel of the files service. Each body fault (a client that goes away, a read error, a wait
//! of 30 s for a frame, the limit) ends the channel with an error: a channel that closes with no error is a whole body,
//! and the service would store a body that was cut.
use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::header::{
    ACCEPT_RANGES, AUTHORIZATION, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_SECURITY_POLICY, CONTENT_TYPE,
    ETAG, IF_NONE_MATCH, LOCATION, ORIGIN, RANGE, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use bytes::Bytes;
use ferrobase_auth::http::guard::INSECURE_TRANSPORT;
use ferrobase_auth::http::{PlainHttpPeers, TlsTransport};
use ferrobase_auth::secrets::MacLabel;
use ferrobase_auth::service::Auth;
use ferrobase_data::files::{ByteRange, FileRecord, FileUrlKey, Files, PresignGet, PutError, PutFile, UrlRefusal, check_name, inline_type};
use ferrobase_data::{Clock, CollectionName, Database, DbError, QueryError, RowId, User, Value, is_ulid};
use ferrobase_js::{CHUNK_BYTES, ScopeNeed};
use futures_util::StreamExt;
use http_body_util::BodyStream;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

use ferrobase_packages::package_auth::BearerRefusal;

use crate::file_settings::FileSettings;
use crate::routes_http::{
    DrainLimits, RouteCaller, bearer, before, busy, caller_with, caller_with_id, closing, drain_later_with, drain_with, error_answer,
    master_mac, read_only, refuse, refused, request_client, streamed,
};
use crate::thumbs_http::ThumbWork;

/// The chunks of a download that wait for the connection.
const DOWNLOAD_CHUNKS: usize = 4;

/// The chunks of an upload body that wait for the files service: the HTTP side reads ahead by at most this many.
const UPLOAD_CHUNKS: usize = 4;

/// The longest time between two frames of an upload body, on the clock of the service.
const IDLE: Duration = Duration::from_secs(30);

/// The read and drop of the rest of a refused upload, so that the client reads the answer and not a reset (G53). A
/// browser reads no answer before it has sent its whole body, so a bound of bytes would reset each client whose body is
/// far over the limit. The bounds are of time only, as the lingering close of nginx (`lingering_time`,
/// `lingering_timeout`): 20 s in all, and 5 s with no frame. A slow client holds the connection at most 20 s, and the bytes
/// are dropped as they come, so the drain holds no memory.
const DRAIN: DrainLimits = DrainLimits { bytes: u64::MAX, wait: Duration::from_secs(20), idle: Duration::from_secs(5) };

/// The drain of a route whose body is small (at most 16 KiB for sign, a small JSON for push): 2 MiB or 5 s, the bounds of
/// the package routes. A throttled client of these routes does not hold its connection for the 20 s of an upload.
const SMALL_DRAIN: DrainLimits = DrainLimits { bytes: 2 * 1024 * 1024, wait: Duration::from_secs(5), idle: Duration::from_secs(5) };

/// The name of a file whose upload has no `X-File-Name`.
const DEFAULT_NAME: &str = "file";

/// The counts of the uploads that run for each user. The count in all is a slot of the files service (`Files::upload_slot`),
/// which `files.put` of server code takes too.
struct Slots {
    per_user: usize,
    counts: Mutex<Counts>,
}

#[derive(Default)]
struct Counts {
    users: HashMap<String, usize>,
}

/// One slot of an upload. The drop gives it back, also when the request is dropped.
struct SlotGuard {
    slots: Arc<Slots>,
    user: String,
    _all: tokio::sync::OwnedSemaphorePermit,
}

impl Slots {
    fn new(per_user: usize) -> Arc<Slots> {
        Arc::new(Slots { per_user, counts: Mutex::new(Counts::default()) })
    }

    /// A slot for `user`, or `None` when the user or the service (`files`) has no more.
    fn take(self: &Arc<Slots>, files: &Files, user: &str) -> Option<SlotGuard> {
        let all = files.upload_slot()?;
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        let mine = counts.users.get(user).copied().unwrap_or(0);
        if mine >= self.per_user {
            return None;
        }
        counts.users.insert(user.to_string(), mine + 1);
        Some(SlotGuard { slots: self.clone(), user: user.to_string(), _all: all })
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        let mut counts = self.slots.counts.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(mine) = counts.users.get_mut(&self.user) {
            *mine = mine.saturating_sub(1);
            if *mine == 0 {
                counts.users.remove(&self.user);
            }
        }
    }
}

/// The files routes: the files service of now, the caller source, the limits and the clock.
pub struct FileService {
    pub(crate) files: Box<dyn Fn() -> Option<Arc<Files>> + Send + Sync>,
    pub(crate) caller: Arc<dyn RouteCaller>,
    slots: Arc<Slots>,
    max_upload_bytes: u64,
    /// The life of a signed URL in milliseconds, never over `MAX_URL_MS`.
    url_ms: i64,
    pub(crate) clock: Arc<dyn Clock>,
    plain_http: PlainHttpPeers,
    /// Whether a download from a store with presigned URLs is a 302 (ruling 12).
    pub(crate) redirect: bool,
    /// The decode permits and the work in flight of the thumbnail route.
    thumbs: Arc<ThumbWork>,
    /// The count of the request ids that a 500 of a file route gives and logs.
    next_request: AtomicU64,
}

impl FileService {
    /// The id of a request of this service for the route `route`, as `upload-1`: the answer of a 500 and its log line have
    /// it.
    pub(crate) fn request_id(&self, route: &str) -> String {
        format!("{route}-{}", self.next_request.fetch_add(1, Ordering::Relaxed))
    }

    /// The id of a request: `given`, the id of the v1 data API request that the answer serves (ruling 20: one id for each
    /// request, so the body and the `X-Request-Id` agree), else [`FileService::request_id`] for `route` (a path of
    /// `/api/files`).
    pub(crate) fn request_id_or(&self, given: Option<&str>, route: &str) -> String {
        given.map_or_else(|| self.request_id(route), str::to_owned)
    }

    /// A service. `files` gives the files service of now; `clock` times the idle limit of an upload.
    #[must_use]
    pub fn new(
        files: Box<dyn Fn() -> Option<Arc<Files>> + Send + Sync>,
        caller: Arc<dyn RouteCaller>,
        settings: &FileSettings,
        clock: Arc<dyn Clock>,
    ) -> FileService {
        FileService {
            files,
            caller,
            slots: Slots::new(settings.uploads_per_user),
            max_upload_bytes: settings.limits().max_upload_bytes,
            url_ms: i64::try_from(settings.limits().url_life.as_millis()).unwrap_or(MAX_URL_MS).min(MAX_URL_MS),
            clock,
            plain_http: PlainHttpPeers::loopback_only(),
            redirect: false,
            thumbs: Arc::new(ThumbWork::new()),
            next_request: AtomicU64::new(1),
        }
    }

    /// The thumbnail work of the service (a test reads its counters and holds its decodes).
    #[must_use]
    pub fn thumb_work(&self) -> &Arc<ThumbWork> {
        &self.thumbs
    }

    /// The service with the thumbnail work that the server code of the app shares (default: a work of its own).
    #[must_use]
    pub(crate) fn with_thumbs(mut self, thumbs: Arc<ThumbWork>) -> FileService {
        self.thumbs = thumbs;
        self
    }

    /// (feature `test-support`) The thumbnail service that server code gets, on the work and the clock of this service.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn app_thumbs(&self) -> Arc<dyn ferrobase_js::AppThumbs> {
        Arc::new(crate::thumbs_bridge::AppThumbService { work: self.thumbs.clone(), clock: self.clock.clone() })
    }

    /// The service that answers a download of a store with presigned URLs with a 302 (ruling 12). Default: no.
    #[must_use]
    pub fn with_redirect(mut self, redirect: bool) -> FileService {
        self.redirect = redirect;
        self
    }

    /// The service with the rule of plain HTTP of the server (`serve` or `dev`): a request that carries a bearer needs a peer that the rule allows.
    #[must_use]
    pub fn with_plain_http(mut self, plain_http: PlainHttpPeers) -> FileService {
        self.plain_http = plain_http;
        self
    }
}

/// Starts the trim of `files`: one time each hour of `clock` (plan 1e-2, ruling 26) it deletes the unattached files that
/// are too old and sweeps the trash. The counts go to the log at `debug`, a failure at `warn`; the next hour tries
/// again. The task holds the service weakly and ends at the first hour after the service is gone.
pub fn start_trim(files: &Arc<Files>, clock: Arc<dyn Clock>) -> tokio::task::JoinHandle<()> {
    let files = Arc::downgrade(files);
    ferrobase_log::spawn(async move {
        loop {
            let hour = i64::try_from(ferrobase_data::TRIM_INTERVAL.as_millis()).unwrap_or(i64::MAX);
            clock.sleep_until(clock.now_ms().saturating_add(hour)).await;
            let Some(files) = files.upgrade() else { return };
            match files.trim().await {
                Ok(trimmed) => tracing::debug!(rows = trimmed.rows, blobs = trimmed.blobs, "the files were trimmed"),
                Err(error) => tracing::warn!(error = %error.message, "the trim of the files failed"),
            }
        }
    })
}

/// The trim task of a backend: it ends when this value ends or drops, so a stop does not leave a task that sleeps until
/// its next hour.
pub struct TrimGuard(Option<tokio::task::JoinHandle<()>>);

impl TrimGuard {
    /// The guard of `handle`.
    #[must_use]
    pub fn new(handle: tokio::task::JoinHandle<()>) -> TrimGuard {
        TrimGuard(Some(handle))
    }

    /// Cancels the task and waits until it is gone: the task is finished when this returns.
    pub async fn end(mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
            // A cancelled task answers with its cancellation.
            let _ = handle.await;
        }
    }
}

impl Drop for TrimGuard {
    fn drop(&mut self) {
        if let Some(handle) = &self.0 {
            handle.abort();
        }
    }
}

/// The file routes: the upload `POST /api/files`, `POST /api/files/sign`, `GET /api/files/limits`, the download and the
/// thumbnail. The two file paths of the v1 data API (plan remote-cli-1, ruling 26) are routes of `data_http`, which runs
/// the same answers (`v1_upload_answer`, `v1_download_answer`) with the scope of ruling 30.
pub fn router(service: Arc<FileService>) -> Router {
    Router::new()
        .route("/api/files", post(upload))
        .route("/api/files/sign", post(sign))
        .route("/api/files/limits", get(limits))
        .route("/api/files/{id}", get(download))
        .route("/api/files/{id}/thumb/{size}", get(crate::thumbs_http::thumb))
        .with_state(service)
        .layer(axum::middleware::map_response(crate::routes_http::finish))
}

/// How a download path takes its caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admit {
    /// The paths of `/api/files`: a signed URL; a bearer with this scope; or no bearer, for a public file only.
    Any(ScopeNeed),
    /// The path of the v1 data API: a bearer with this scope only. A request with no bearer is `401 unauthenticated`, as
    /// each v1 path answers, and a signature in the query gives no access.
    Bearer(ScopeNeed),
}

impl Admit {
    fn need(self) -> ScopeNeed {
        match self {
            Admit::Any(need) | Admit::Bearer(need) => need,
        }
    }
}

/// The answer of `POST /api/ferrobase/v1/files` (ruling 26): the answer of `/api/files` with the scope `write` (ruling
/// 30). Its answer is only the id, name, size and type of the bytes that the same request sent, which is no data of the
/// store. `data_http` routes the path: it gives the request id `request_id` (of each error body here), the limit of the
/// credential and the log line.
pub(crate) async fn v1_upload_answer(
    service: &Arc<FileService>,
    (parts, request_id): (&axum::http::request::Parts, &str),
    peer: IpAddr,
    body: Option<Body>,
) -> Response {
    let mut body = body;
    let response = answer(service, parts, peer, &mut body, (ScopeNeed::Write, Some(request_id))).await;
    finish_unread_with(&service.clock, body, response, DRAIN)
}

/// The answer of `GET` and `HEAD /api/ferrobase/v1/files/{id}` (ruling 26): the download of `/api/files/{id}` with a
/// bearer that has the scope `read` (ruling 30). `data_http` routes the path and gives `request_id`, as for
/// [`v1_upload_answer`].
pub(crate) async fn v1_download_answer(
    service: &Arc<FileService>,
    (parts, request_id): (&axum::http::request::Parts, &str),
    peer: IpAddr,
    id: &str,
) -> Response {
    let head = parts.method == Method::HEAD;
    let mut response = serve(service, parts, peer, id, head, (Admit::Bearer(ScopeNeed::Read), Some(request_id))).await;
    if head {
        *response.body_mut() = Body::empty();
    }
    response
}

/// `GET /api/files/limits` (G53): the upload limit, so that a client can refuse a large file before it sends it. A file
/// id is a ULID, so the path never names a file. The limit is no secret, but only a signed-in caller reads it, as the
/// other settings that a client reads (`/api/packages/help-values`).
async fn limits(State(service): State<Arc<FileService>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let response = limits_answer(&service, &parts, peer.ip()).await;
    finish_unread(&service.clock, Some(body), response)
}

async fn limits_answer(service: &FileService, parts: &axum::http::request::Parts, peer: IpAddr) -> Response {
    let headers = &parts.headers;
    if let Err(refusal) = service.caller.admit(request_client(service.caller.as_ref(), headers, peer)) {
        return refused(&refusal);
    }
    if insecure_bearer(&service.plain_http, parts, peer) {
        return refuse(403, "insecure_transport", INSECURE_TRANSPORT);
    }
    let token = match bearer(headers) {
        Err(refusal) => return *refusal,
        Ok(None) => return refuse(401, "invalid_token", "sign in to read the upload limit"),
        Ok(Some(token)) => token,
    };
    // The answer carries a setting: the token needs the scope `read`. An impersonation session may read it.
    if let Err(refusal) = caller_with(service.caller.as_ref(), &token, ScopeNeed::Read).await {
        return *refusal;
    }
    let bytes = service.max_upload_bytes;
    let body = json!({ "maxUploadMb": bytes / (1024 * 1024), "maxUploadBytes": bytes });
    let mut response = Response::new(Body::from(body.to_string()));
    response.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

async fn upload(State(service): State<Arc<FileService>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let mut body = Some(body);
    // An upload needs `write` only: its answer `{id, size, type, name}` is the receipt of the caller's own bytes, as a
    // `writeResult` gives `seq` (fix H ruling R5).
    let response = answer(&service, &parts, peer.ip(), &mut body, (ScopeNeed::Write, None)).await;
    finish_unread_with(&service.clock, body, response, DRAIN)
}

/// A body that the answer did not read is read and dropped, and the connection closes after the answer: no unread byte
/// makes the kernel reset it. The bounds are those of a small body, [`SMALL_DRAIN`]: the routes of small bodies use it
/// (sign, limits, the push routes, the refusals of a Rust package route). Only the upload drains with [`DRAIN`].
pub(crate) fn finish_unread(clock: &Arc<dyn Clock>, body: Option<Body>, response: Response) -> Response {
    finish_unread_with(clock, body, response, SMALL_DRAIN)
}

fn finish_unread_with(clock: &Arc<dyn Clock>, body: Option<Body>, response: Response, limits: DrainLimits) -> Response {
    match body {
        Some(body) if !axum::body::HttpBody::is_end_stream(&body) => {
            drain_later_with(BodyStream::new(body), clock.clone(), limits);
            closing(response)
        }
        _ => response,
    }
}

/// Whether the request carries a bearer across a plain HTTP link from a peer that the rule of the server does not allow (as
/// `/api/auth`). The rule comes before the check of the token, so that the server does not read a token that crossed such
/// a link. The push routes use it too.
pub(crate) fn insecure_bearer(plain_http: &PlainHttpPeers, parts: &axum::http::request::Parts, peer: IpAddr) -> bool {
    let headers = &parts.headers;
    let tls = parts.extensions.get::<TlsTransport>().is_some();
    headers.contains_key(AUTHORIZATION) && !plain_http.allows(peer, tls, headers.contains_key(ORIGIN))
}

/// The answer of an upload whose caller needs the scope `need` (the path states it). `given` is the request id of a v1
/// path, for a 500 body; with none the service counts its own (`upload-N`).
async fn answer(
    service: &Arc<FileService>,
    parts: &axum::http::request::Parts,
    peer: IpAddr,
    body: &mut Option<Body>,
    (need, given): (ScopeNeed, Option<&str>),
) -> Response {
    let headers = &parts.headers;
    if let Err(refusal) = service.caller.admit(request_client(service.caller.as_ref(), headers, peer)) {
        return refused(&refusal);
    }
    if insecure_bearer(&service.plain_http, parts, peer) {
        return refuse(403, "insecure_transport", INSECURE_TRANSPORT);
    }
    let token = match bearer(headers) {
        Err(refusal) => return *refusal,
        Ok(None) => return refuse(401, "invalid_token", "sign in to upload a file"),
        Ok(Some(token)) => token,
    };
    let identity = match caller_with_id(service.caller.as_ref(), &token, need, given).await {
        Ok(identity) => identity,
        Err(refusal) => return *refusal,
    };
    // An impersonation session may not upload: the row would be owned by the target with no mark of the actor (spec 21),
    // and the bytes would use the target's slots and disk. The refusal comes before the body is read.
    if identity.mark.is_some() {
        return refuse(403, "not_allowed", "an impersonation session cannot upload files");
    }
    let recheck = identity.recheck;
    let Some(files) = (service.files)() else { return busy() };
    // Before the body: in read-only mode the writer would refuse the row, so the bytes are not read or stored. A mode that
    // comes on during the body is the `PutError::ReadOnly` below.
    if files.database().read_only().is_on() {
        return read_only();
    }
    let limit = service.max_upload_bytes;
    let declared = headers.get(CONTENT_LENGTH).and_then(|value| value.to_str().ok()).and_then(|text| text.parse::<u64>().ok());
    if declared.is_some_and(|length| length > limit) {
        return closing(too_large(limit));
    }
    let name = match file_name(headers) {
        Ok(name) => name,
        Err(message) => return refuse(400, "invalid_request", &message),
    };
    let user = identity.user.id;
    let Some(_slot) = service.slots.take(&files, user.as_ref()) else {
        let error =
            json!({ "code": "too_many_uploads", "message": "too many uploads are running; send the upload again", "retryAfter": 1 });
        return error_answer(429, &error, Some(1));
    };
    let Some(body) = body.take() else { return refuse(400, "invalid_request", "the upload has no body") };
    let (sender, chunks) = mpsc::channel(UPLOAD_CHUNKS);
    let (idle_sender, mut idle) = oneshot::channel();
    ferrobase_log::spawn(pump(BodyStream::new(body), Pump { sender, idle: idle_sender, declared, clock: service.clock.clone() }));
    let claimed = headers.get(CONTENT_TYPE).and_then(|value| value.to_str().ok());
    let put = PutFile { owner: Some(&user), name: &name, claimed_type: claimed };
    match files.put(put, chunks).await {
        Ok(record) => {
            // The upload can be long: the caller is read again now that the body is whole, as a route does before a write.
            // `Files::put` has no hook between the body and the row, so a caller that is gone loses the row it just made.
            if let Some(recheck) = recheck {
                // One blocking task does the check and the delete: a task that started runs to its end, so a dropped
                // request cannot leave the row between the two.
                let id = record.id.clone();
                let files = files.clone();
                let gone = ferrobase_log::spawn_blocking(move || {
                    if recheck.0.check().is_ok() {
                        return false;
                    }
                    if let Err(error) = files.delete_unattached(&id) {
                        tracing::warn!(file = %id, code = error.code, "the row of a refused upload could not be deleted; the trim removes it");
                    }
                    true
                })
                .await
                .unwrap_or(true);
                if gone {
                    return refuse(401, "session_ended", "the session ended during the upload");
                }
            }
            let body = json!({ "id": record.id, "size": record.size, "type": record.file_type, "name": record.name });
            let mut response = Response::new(Body::from(body.to_string()));
            response.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            response
        }
        Err(PutError::TooLarge { limit }) => closing(too_large(limit)),
        Err(PutError::Cut) if idle.try_recv().is_ok() => {
            closing(refuse(408, "upload_idle", "the upload sent no data for 30 seconds and was ended"))
        }
        Err(PutError::Cut) => closing(refuse(400, "upload_cut", "the upload was cut before its end")),
        Err(PutError::Invalid(message)) => refuse(400, "invalid_request", &message),
        Err(PutError::NoSpace) => refuse(507, "no_space", "the file store has no space left"),
        Err(PutError::ReadOnly) => read_only(),
        Err(PutError::Storage(detail)) => {
            let request = service.request_id_or(given, "upload");
            tracing::error!(%request, %detail, "an upload could not be stored");
            let error = json!({ "code": "server_error", "message": "the server could not store the file", "requestId": request });
            error_answer(500, &error, None)
        }
    }
}

/// The longest life of a signed URL: 7 days (plan ruling 25). The check of a URL has no upper bound on its end, so this
/// route is the bound.
const MAX_URL_MS: i64 = 10_080 * 60_000;

/// The largest body of a sign request.
const SIGN_BODY_BYTES: usize = 16 * 1024;

/// The most ids of one sign request.
const SIGN_IDS: usize = 100;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SignRequest {
    ids: Vec<String>,
}

/// `POST /api/files/sign`: a signed URL for each file that the caller may read.
async fn sign(State(service): State<Arc<FileService>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let mut body = Some(body);
    let response = sign_answer(&service, &parts, peer.ip(), &mut body).await;
    finish_unread(&service.clock, body, response)
}

async fn sign_answer(service: &Arc<FileService>, parts: &axum::http::request::Parts, peer: IpAddr, body: &mut Option<Body>) -> Response {
    let headers = &parts.headers;
    if let Err(refusal) = service.caller.admit(request_client(service.caller.as_ref(), headers, peer)) {
        return refused(&refusal);
    }
    if insecure_bearer(&service.plain_http, parts, peer) {
        return refuse(403, "insecure_transport", INSECURE_TRANSPORT);
    }
    let token = match bearer(headers) {
        Err(refusal) => return *refusal,
        Ok(None) => return refuse(401, "invalid_token", "sign in to sign file URLs"),
        Ok(Some(token)) => token,
    };
    // Signing reads: the token needs the scope `read`. An impersonation session may sign: it reads under the read rules of
    // the target.
    let identity = match caller_with(service.caller.as_ref(), &token, ScopeNeed::Read).await {
        Ok(identity) => identity,
        Err(refusal) => return *refusal,
    };
    // A declared length over the limit is refused with the body still in `body`, so that `finish_unread` drains it.
    let declared = headers.get(CONTENT_LENGTH).and_then(|value| value.to_str().ok()).and_then(|text| text.parse::<u64>().ok());
    if declared.is_some_and(|length| length > SIGN_BODY_BYTES as u64) {
        return refuse(400, "invalid_request", "the request body is too large");
    }
    let Some(body) = body.take() else { return refuse(400, "invalid_request", "the request has no body") };
    // A client that stops sending holds a connection: the read has the time limit of a frame of an upload.
    let bytes = match before(service.clock.as_ref(), IDLE, axum::body::to_bytes(body, SIGN_BODY_BYTES)).await {
        None => return closing(refuse(408, "request_timeout", "the body did not arrive in time")),
        Some(Err(_)) => return closing(refuse(400, "invalid_request", "the request body is too large or cannot be read")),
        Some(Ok(bytes)) => bytes,
    };
    // The files service is taken after the body, so that a slow body does not hold an old service.
    let Some(files) = (service.files)() else { return busy() };
    let ids = match ferrobase_json::from_slice::<SignRequest>(&bytes) {
        Ok(request) if (1..=SIGN_IDS).contains(&request.ids.len()) => request.ids,
        Ok(_) => return refuse(400, "invalid_request", "send 1 to 100 ids"),
        Err(_) => return refuse(400, "invalid_request", "the body must be {\"ids\": [...]} with texts"),
    };
    let end = files.now_ms().saturating_add(service.url_ms);
    let user = identity.user;
    let signed = ferrobase_log::spawn_blocking({
        let files = files.clone();
        move || signed_urls(&files, &user, &ids, end)
    })
    .await;
    match signed {
        Ok(Ok(urls)) => {
            let mut response = Response::new(Body::from(json!({ "urls": urls, "expiresAt": end }).to_string()));
            response.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            response
        }
        Ok(Err(cause)) => sign_fault(service, &cause),
        Err(_) => sign_fault(service, "the task panicked or was cancelled"),
    }
}

/// `500 server_error` for a sign request, with the request id in the answer and in the one log line.
fn sign_fault(service: &FileService, cause: &str) -> Response {
    route_fault(service.request_id("sign"), "sign", "a sign request failed", "the server could not sign the files", cause)
}

/// `500 server_error` for the route `route`: the answer has `message` and the request id `request` (a count of the
/// service of the route), and the one log line has the text `log`, the same id and `cause` (an id, a code: no value of
/// the request). The push routes use it too.
pub(crate) fn route_fault(request: String, route: &str, log: &str, message: &str, cause: &str) -> Response {
    tracing::error!(%request, %route, %cause, "{log}");
    let error = json!({ "code": "server_error", "message": message, "requestId": request });
    error_answer(500, &error, None)
}

/// A file that waits for the read of its record.
struct Held {
    file: String,
    record: String,
    field: String,
}

/// The signed URL of each file among `ids` that `user` may read (plan ruling 19), by file id. An id that is no ULID, a
/// missing file and a file that the user may not read are all left out, so the answer does not tell them apart. The
/// records are read for each collection in one `query_ids`.
fn signed_urls(files: &Files, user: &User, ids: &[String], end: i64) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    let mut signed: HashMap<String, serde_json::Value> = HashMap::new();
    let mut pending: HashMap<CollectionName, Vec<Held>> = HashMap::new();
    let mut seen = HashSet::new();
    let mut order = Vec::new();
    for id in ids.iter().filter(|id| is_ulid(id) && seen.insert(id.as_str())) {
        order.push(id.as_str());
        let record = files.get(id).map_err(|error| format!("the row of a file could not be read: {}", error.code))?;
        let Some(record) = record else { continue };
        let Some(place) = record.place.as_ref() else {
            if record.owner.as_ref() == Some(&user.id) {
                signed.insert(record.id.clone(), url_of(files, &record.id, Some(end))?);
            }
            continue;
        };
        if record.is_public_and_held() {
            signed.insert(record.id.clone(), url_of(files, &record.id, None)?);
            continue;
        }
        if place.is_mark() {
            continue;
        }
        let held = Held { file: record.id.clone(), record: place.record.to_string(), field: place.field.clone() };
        pending.entry(place.collection.clone()).or_default().push(held);
    }
    for (collection, held) in pending {
        let records: Vec<RowId> = held.iter().map(|held| RowId::from(held.record.clone())).collect();
        let snapshot = match files.database().query_ids(user, &collection, None, &records) {
            Ok(snapshot) => snapshot,
            // A place in a collection that no longer exists cannot be read: its files are left out, as hidden files are.
            Err(QueryError::UnknownCollection(_)) => continue,
            Err(error) => return Err(format!("the records that hold files could not be read: {error}")),
        };
        let rows: HashMap<String, &ferrobase_data::Row> =
            snapshot.rows.iter().filter_map(|row| Some((text_of(row.get("id")?)?, row))).collect();
        for held in held {
            if rows.get(&held.record).is_some_and(|row| holds(row, &held.field, &held.file)) {
                signed.insert(held.file.clone(), url_of(files, &held.file, Some(end))?);
            }
        }
    }
    // The keys follow the request, so the answer is the same in each run.
    Ok(order.into_iter().filter_map(|id| signed.remove(id).map(|url| (id.to_string(), url))).collect())
}

/// Whether the row of a record holds `file` in `field`: a field that the caller may not read is not in the row.
fn holds(row: &ferrobase_data::Row, field: &str, file: &str) -> bool {
    matches!(row.get(field), Some(Value::Text(text)) if text == file)
}

fn text_of(value: &Value) -> Option<String> {
    match value {
        Value::Text(text) => Some(text.clone()),
        _ => None,
    }
}

fn url_of(files: &Files, id: &str, end: Option<i64>) -> Result<serde_json::Value, String> {
    files.url(id, end).map(serde_json::Value::String).map_err(|error| format!("a file URL could not be made: {}", error.code))
}

/// The one answer for a file that does not exist, a file the caller may not read, and an id that is no id.
pub(crate) fn not_found() -> Response {
    refuse(404, "not_found", "no such file")
}

/// `500 server_error` for a download. The one log line has the request id that the answer gives (`given`, the id of a v1
/// request, or a count of the service), the file and the cause (an id, a hash, a code: no byte of a file).
pub(crate) fn server_error(service: &FileService, given: Option<&str>, file: &str, cause: &str) -> Response {
    let request = service.request_id_or(given, "download");
    tracing::error!(%request, %file, %cause, "a download failed");
    let error = json!({ "code": "server_error", "message": "the server could not read the file", "requestId": request });
    error_answer(500, &error, None)
}

/// Whether `user` may read the file of `record` (plan ruling 19): an unattached file is read by its owner only. An
/// attached file is read by a caller for whom the read rule of the record gives the record, with the field that holds
/// the file (a field whose read rule is not true for the caller is dropped from the row, so it hides the file).
///
/// A reference whose field starts with `!` is the mark of a replaced file, never a holder.
///
/// # Errors
/// The read of the record failed.
pub(crate) async fn can_read(database: &Arc<Database>, user: &User, record: &FileRecord) -> Result<bool, ReadFault> {
    let Some(place) = record.place.as_ref() else {
        return Ok(record.owner.as_ref() == Some(&user.id));
    };
    if place.is_mark() {
        return Ok(false);
    }
    let (database, user, place, file) = (database.clone(), user.clone(), place.clone(), record.id.clone());
    let held = ferrobase_log::spawn_blocking(move || {
        let snapshot = match database.query_ids(&user, &place.collection, None, std::slice::from_ref(&place.record)) {
            Ok(snapshot) => snapshot,
            // A reference that the start sweep kept names a collection that the schema no longer has: no record of the
            // schema holds the file, so it is hidden, as in `signed_urls`.
            Err(QueryError::UnknownCollection(_)) => return Ok(false),
            Err(error) => return Err(error),
        };
        Ok(snapshot.rows.first().is_some_and(|row| holds(row, &place.field, &file)))
    })
    .await;
    // A task that panicked or was cancelled is a fault (500), never a grant and never a silent 404.
    held.map_err(|_| ReadFault::Task)?.map_err(ReadFault::Query)
}

/// Why the read of the record that holds a file failed.
pub(crate) enum ReadFault {
    /// The query failed.
    Query(QueryError),
    /// The blocking task panicked or was cancelled.
    Task,
}

impl std::fmt::Display for ReadFault {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadFault::Query(error) => write!(formatter, "the query failed: {error}"),
            ReadFault::Task => formatter.write_str("the task panicked or was cancelled"),
        }
    }
}

/// How the caller got to the file.
pub(crate) enum Access {
    /// A bearer that may read the file, or any bearer for a public file.
    Bearer,
    /// A signed URL with its end in milliseconds.
    Signed(i64),
    /// No bearer and no signature.
    Anonymous,
}

/// The `exp` and `sig` of a query, when it has both.
fn signature_of(query: Option<&str>) -> Option<(String, String)> {
    let (mut exp, mut sig) = (None, None);
    for pair in query?.split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let decoded = || percent_decode_str(value).decode_utf8_lossy().into_owned();
        match name {
            "exp" if exp.is_none() => exp = Some(decoded()),
            "sig" if sig.is_none() => sig = Some(decoded()),
            _ => {}
        }
    }
    exp.zip(sig)
}

/// `GET` and `HEAD /api/files/{id}`.
async fn download(
    State(service): State<Arc<FileService>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let head = parts.method == Method::HEAD;
    // The answer carries the bytes of a file: a bearer needs the scope `read` (fix H).
    let mut response = serve(&service, &parts, peer.ip(), &id, head, (Admit::Any(ScopeNeed::Read), None)).await;
    if head {
        *response.body_mut() = Body::empty();
    }
    response
}

/// The answer of a download whose path takes its caller as `admit` says. `given` is the request id of a v1 path, for a
/// 500 body.
async fn serve(
    service: &Arc<FileService>,
    parts: &axum::http::request::Parts,
    peer: IpAddr,
    id: &str,
    head: bool,
    (admit, given): (Admit, Option<&str>),
) -> Response {
    let headers = &parts.headers;
    if let Err(refusal) = service.caller.admit(request_client(service.caller.as_ref(), headers, peer)) {
        return refused(&refusal);
    }
    if !is_ulid(id) {
        return not_found();
    }
    let Some(files) = (service.files)() else { return busy() };
    let (record, access) = match access_of(service, parts, peer, (&files, id), (admit, given)).await {
        Ok(found) => found,
        Err(response) => return *response,
    };
    let disposition = disposition(&record);
    let served = Served {
        file: &record.id,
        hash: &record.hash,
        size: record.size,
        file_type: &record.file_type,
        disposition,
        public: record.is_public_and_held(),
        request_id: given,
    };
    send_served(&files, &served, access, headers, head, service).await
}

/// The access of a download: the record and how the caller got to it, or the refusal (a bad or ended signature is a 403;
/// each other case of no access is the one 404 of a file that cannot be read). The download and the thumbnail route use
/// it, so a thumbnail has the access of its file. The rule of plain HTTP comes first and reads the header, not the
/// branch: a bearer next to a signature crossed the same link. `admit` says which ways the path takes and the scope of
/// a bearer; `given` is the request id of a v1 path, for a 500 body.
pub(crate) async fn access_of(
    service: &Arc<FileService>,
    parts: &axum::http::request::Parts,
    peer: IpAddr,
    (files, id): (&Arc<Files>, &str),
    (admit, given): (Admit, Option<&str>),
) -> Result<(FileRecord, Access), Box<Response>> {
    if insecure_bearer(&service.plain_http, parts, peer) {
        return Err(Box::new(refuse(403, "insecure_transport", INSECURE_TRANSPORT)));
    }
    let signature = match admit {
        Admit::Any(_) => signature_of(parts.uri.query()),
        Admit::Bearer(_) => None,
    };
    let Some((exp, sig)) = signature else {
        return bearer_read(service, files, parts, id, (admit, given)).await;
    };
    let end = match files.check_signature(id, &exp, &sig) {
        Ok(end) => end,
        Err(UrlRefusal::Expired) => return Err(Box::new(refuse(403, "url_expired", "the signed URL has ended"))),
        Err(UrlRefusal::Invalid) => return Err(Box::new(refuse(403, "invalid_signature", "the signed URL is not valid"))),
    };
    match row_of(service, files, id, given).await? {
        Some(record) => Ok((record, Access::Signed(end))),
        None => Err(Box::new(not_found())),
    }
}

/// The row of the file for a caller with a bearer or with none, after the rule of plain HTTP. The bearer needs the scope
/// of `admit`; a path that takes only a bearer refuses a request with none. The refusals are the answers.
async fn bearer_read(
    service: &Arc<FileService>,
    files: &Arc<Files>,
    parts: &axum::http::request::Parts,
    id: &str,
    (admit, given): (Admit, Option<&str>),
) -> Result<(FileRecord, Access), Box<Response>> {
    let headers = &parts.headers;
    let Some(token) = bearer(headers)? else {
        if let Admit::Bearer(_) = admit {
            let missing = BearerRefusal::Missing;
            return Err(Box::new(refuse(missing.status(), missing.code(), missing.message())));
        }
        let record = row_of(service, files, id, given).await?.ok_or_else(|| Box::new(not_found()))?;
        // No bearer and no signature: only a file that a public field holds.
        return if record.is_public_and_held() { Ok((record, Access::Anonymous)) } else { Err(Box::new(not_found())) };
    };
    let identity = caller_with_id(service.caller.as_ref(), &token, admit.need(), given).await?;
    let record = row_of(service, files, id, given).await?.ok_or_else(|| Box::new(not_found()))?;
    if record.is_public_and_held() {
        return Ok((record, Access::Bearer));
    }
    match can_read(files.database(), &identity.user, &record).await {
        Ok(true) => Ok((record, Access::Bearer)),
        Ok(false) => Err(Box::new(not_found())),
        Err(fault) => {
            let cause = format!("the record that holds the file could not be read: {fault}");
            Err(Box::new(server_error(service, given, id, &cause)))
        }
    }
}

/// The row of a file, read on a blocking thread. `given` is the request id of a v1 path, for a 500 body.
async fn row_of(service: &FileService, files: &Arc<Files>, id: &str, given: Option<&str>) -> Result<Option<FileRecord>, Box<Response>> {
    let (files, file) = (files.clone(), id.to_string());
    match ferrobase_log::spawn_blocking(move || files.get(&file)).await {
        Ok(Ok(record)) => Ok(record),
        Ok(Err(error)) => {
            let cause = format!("the row of the file could not be read: {}", error.code);
            Err(Box::new(server_error(service, given, id, &cause)))
        }
        Err(_) => Err(Box::new(server_error(service, given, id, "the task that reads the row of the file panicked or was cancelled"))),
    }
}

/// The most seconds of a cache life: one year.
const YEAR_SECONDS: i64 = 31_536_000;

fn cache_control(public: bool, access: &Access, now_ms: i64) -> String {
    if public {
        return format!("public, max-age={YEAR_SECONDS}, immutable");
    }
    match access {
        // The end has no upper bound in the check, so the math saturates and the life is capped.
        Access::Signed(end) => format!("private, max-age={}", (end.saturating_sub(now_ms).max(0) / 1000).min(YEAR_SECONDS)),
        Access::Bearer | Access::Anonymous => "private, no-cache".to_string(),
    }
}

/// The characters of a name that `filename*` keeps as they are.
const NAME_SET: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

/// `Content-Disposition` (plan rulings 15 and 16): the list of inline types decides, and the name goes as `filename*`
/// with an ASCII `filename` whose other bytes are `_`.
fn disposition(record: &FileRecord) -> String {
    let kind = if inline_type(&record.file_type) { "inline" } else { "attachment" };
    let ascii: String = record
        .name
        .bytes()
        .map(|byte| if byte.is_ascii_alphanumeric() || b" .-_".contains(&byte) { char::from(byte) } else { '_' })
        .collect();
    format!("{kind}; filename=\"{ascii}\"; filename*=UTF-8''{}", utf8_percent_encode(&record.name, NAME_SET))
}

/// What a `Range` header asks.
#[derive(Debug, PartialEq, Eq)]
enum Asked {
    /// No range, a list of ranges, or a text that does not parse: the whole file.
    Whole,
    /// One range in the file: first and last byte.
    One(u64, u64),
    /// A range that starts at or after the end.
    Unsatisfiable,
}

/// A decimal number of digits only; a number too large for `u64` is the largest.
fn number(text: &str) -> Option<u64> {
    (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())).then(|| text.parse().unwrap_or(u64::MAX))
}

fn asked(header: Option<&str>, size: u64) -> Asked {
    let Some(spec) = header.and_then(|text| text.trim().strip_prefix("bytes=")) else { return Asked::Whole };
    // RFC 9110 lets a server ignore a list of ranges.
    if spec.contains(',') {
        return Asked::Whole;
    }
    let Some((first, last)) = spec.split_once('-') else { return Asked::Whole };
    let (first, last) = (first.trim(), last.trim());
    match (number(first), number(last)) {
        (None, Some(count)) if first.is_empty() => {
            if count == 0 || size == 0 {
                Asked::Unsatisfiable
            } else {
                Asked::One(size.saturating_sub(count), size - 1)
            }
        }
        (Some(start), None) if last.is_empty() => {
            if start >= size {
                Asked::Unsatisfiable
            } else {
                Asked::One(start, size - 1)
            }
        }
        (Some(start), Some(end)) if start <= end => {
            if start >= size {
                Asked::Unsatisfiable
            } else {
                Asked::One(start, end.min(size - 1))
            }
        }
        _ => Asked::Whole,
    }
}

/// Whether `If-None-Match` holds the tag (a weak tag matches too, RFC 9110 13.1.2).
fn tag_matches(header: Option<&str>, etag: &str) -> bool {
    header.is_some_and(|text| text.split(',').map(str::trim).any(|tag| tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag))
}

/// A header value; `fallback` (a safe value for that header) when the text is no header value.
fn header_value(text: &str, fallback: &'static str) -> HeaderValue {
    HeaderValue::from_str(text).unwrap_or_else(|_| HeaderValue::from_static(fallback))
}

/// The answer for a blob that cannot be opened. A blob that is gone while its row is gone too (a delete that raced the
/// download) is a 404; a blob that is gone under a row is a fault of the store.
pub(crate) async fn blob_fault(service: &FileService, files: &Arc<Files>, served: &Served<'_>, error: &std::io::Error) -> Response {
    match error.kind() {
        std::io::ErrorKind::NotFound => match row_of(service, files, served.file, served.request_id).await {
            Ok(None) => return not_found(),
            Ok(Some(_)) => {}
            Err(response) => return *response,
        },
        // A store with all its download streams in use (ruling 8): the client asks again.
        std::io::ErrorKind::WouldBlock => return busy(),
        _ => {}
    }
    let cause = format!("the blob {} of the file row cannot be opened: {:?}", served.hash, error.kind());
    server_error(service, served.request_id, served.file, &cause)
}

/// What a download answers with: a file or a thumbnail.
pub(crate) struct Served<'a> {
    /// The id of the file row (for a thumbnail, the file it belongs to): the key of a log line and of the row check.
    pub file: &'a str,
    /// The hash of the blob.
    pub hash: &'a str,
    /// The length of the blob: the `size` of a `_files` row, or the `bytes` of a `_file_thumbs` row.
    pub size: u64,
    /// The `Content-Type` of the answer.
    pub file_type: &'a str,
    /// The `Content-Disposition` value.
    pub disposition: String,
    /// True for a file of a public field that a record holds.
    pub public: bool,
    /// The request id of the v1 data API request that the answer serves (the id of a 500 body), or `None` for a path of
    /// `/api/files`, whose 500 counts its own id.
    pub request_id: Option<&'a str>,
}

/// The longest life of a presigned URL (ruling 12).
const PRESIGN_SECONDS: i64 = 300;

/// The life of the presigned URL for `access`: 300 s, or the rest of a signed URL when that is shorter, in whole seconds
/// rounded up and at least one.
fn presign_life(access: &Access, now_ms: i64) -> Duration {
    let seconds = match access {
        Access::Signed(end) => end.saturating_sub(now_ms).max(0).saturating_add(999) / 1000,
        Access::Bearer | Access::Anonymous => PRESIGN_SECONDS,
    };
    Duration::from_secs(seconds.clamp(1, PRESIGN_SECONDS).unsigned_abs())
}

/// The 302 for a blob of a store with presigned URLs, or `None` for a store that has none (the local store). It runs
/// only after the access check, which is the caller's. The URL holds a signature and the key id: it leaves in the
/// `Location` and nowhere else (no log line, no error text).
///
/// An S3 answer cannot carry `Content-Security-Policy: sandbox`, so the browser would run an HTML file of the bucket on
/// the bucket's origin. That is why the start refuses a bucket origin that is the origin of the app, and why the URL
/// forces the stored type and the disposition of the local answer (`attachment` for each type that is not inline).
async fn redirect_answer(service: &FileService, files: &Arc<Files>, served: &Served<'_>, access: &Access) -> Option<Response> {
    let life = presign_life(access, files.now_ms());
    let cache = format!("private, max-age={}", life.as_secs());
    // The S3 answer cannot carry `nosniff`, and the stored type of a text that `infer` did not detect is the client's
    // claim: a browser could sniff `text/plain` as HTML. So plain text is an attachment on this path. The other inline
    // types (image, pdf, audio, video) are not sniffed to HTML.
    let sniffable = served.file_type == "text/plain";
    let forced = match served.disposition.strip_prefix("inline") {
        Some(rest) if sniffable => format!("attachment{rest}"),
        _ => served.disposition.clone(),
    };
    let get = PresignGet { life, content_type: served.file_type, disposition: &forced, cache_control: &cache };
    let url = match files.store().presign_get(served.hash, get).await {
        Ok(Some(url)) => url,
        Ok(None) => return None,
        Err(error) => {
            let cause = format!("the presigned URL could not be made: {error}");
            return Some(server_error(service, served.request_id, served.file, &cause));
        }
    };
    let Ok(location) = HeaderValue::from_str(&url) else {
        return Some(server_error(service, served.request_id, served.file, "the presigned URL is not a header value"));
    };
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::FOUND;
    let out = response.headers_mut();
    out.insert(LOCATION, location);
    out.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    out.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    out.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    Some(response)
}

/// The answer for a readable blob: 304, 416, the 302 of ruling 12, or the bytes (206 or 200), with the headers that stop
/// a browser from running the content.
pub(crate) async fn send_served(
    files: &Arc<Files>,
    served: &Served<'_>,
    access: Access,
    headers: &HeaderMap,
    head: bool,
    service: &FileService,
) -> Response {
    let etag = format!("\"{}\"", served.hash);
    let cache = cache_control(served.public, &access, files.now_ms());
    let mut response = Response::new(Body::empty());
    let out = response.headers_mut();
    out.insert(ETAG, header_value(&etag, "\"unknown\""));
    out.insert(CACHE_CONTROL, header_value(&cache, "no-store"));
    out.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    if tag_matches(headers.get(IF_NONE_MATCH).and_then(|value| value.to_str().ok()), &etag) {
        *response.status_mut() = StatusCode::NOT_MODIFIED;
        return response;
    }
    // The redirect comes after the 304 and before the range: a ranged GET is redirected too, and the client sends the
    // `Range` again to the bucket. A HEAD is not: the presigned URL is signed for a GET, so a HEAD that follows it gets
    // 403. This function runs only after the access check of `serve`.
    if service.redirect
        && !head
        && let Some(answer) = redirect_answer(service, files, served, &access).await
    {
        return answer;
    }
    let size = served.size;
    let range = headers.get(RANGE).and_then(|value| value.to_str().ok());
    let (status, first, length) = match asked(range, size) {
        // The 416 comes before any open of the blob.
        Asked::Unsatisfiable => {
            let mut refusal = refuse(416, "range_not_satisfiable", "the range starts after the end of the file");
            refusal.headers_mut().insert(CONTENT_RANGE, header_value(&format!("bytes */{size}"), "bytes */*"));
            return refusal;
        }
        Asked::One(start, end) => {
            out.insert(CONTENT_RANGE, header_value(&format!("bytes {start}-{end}/{size}"), "bytes */*"));
            (StatusCode::PARTIAL_CONTENT, start, end - start + 1)
        }
        Asked::Whole => (StatusCode::OK, 0, size),
    };
    out.insert(CONTENT_TYPE, header_value(served.file_type, "application/octet-stream"));
    out.insert(CONTENT_LENGTH, HeaderValue::from(length));
    out.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    out.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static("sandbox; default-src 'none'"));
    out.insert(CONTENT_DISPOSITION, header_value(&served.disposition, "attachment"));
    *response.status_mut() = status;
    // A HEAD is answered from the row (the `size` of a file, the `bytes` of a thumbnail): no open of the blob, so no S3
    // request on the S3 store.
    if head {
        return response;
    }
    let byte_range = (status == StatusCode::PARTIAL_CONTENT).then_some(ByteRange { start: first, len: length });
    let mut stream = match files.store().open(served.hash, byte_range).await {
        Ok(stream) => stream,
        Err(error) => return blob_fault(service, files, served, &error).await,
    };
    let (sender, chunks) = mpsc::channel(DOWNLOAD_CHUNKS);
    ferrobase_log::spawn(async move {
        loop {
            match stream.next_chunk().await {
                Ok(Some(chunk)) => {
                    // The reader is gone: stop.
                    if sender.send(Ok(chunk)).await.is_err() {
                        return;
                    }
                }
                Ok(None) => return,
                Err(error) => {
                    let _ = sender.send(Err(error)).await;
                    return;
                }
            }
        }
    });
    *response.body_mut() = streamed(chunks);
    response
}

fn too_large(limit: u64) -> Response {
    let error = json!({ "code": "too_large", "message": "the file is larger than the limit of an upload", "limit": limit });
    error_answer(413, &error, None)
}

/// The name of the upload: the percent-decoded `X-File-Name`, or `file` with no header.
fn file_name(headers: &HeaderMap) -> Result<String, String> {
    let Some(value) = headers.get("x-file-name") else { return Ok(DEFAULT_NAME.to_string()) };
    let decoded = value
        .to_str()
        .ok()
        .and_then(|text| percent_decode_str(text).decode_utf8().ok())
        .ok_or_else(|| "the file name is not valid text".to_string())?;
    check_name(&decoded)?;
    Ok(decoded.into_owned())
}

/// What the pump needs besides the frames.
struct Pump {
    sender: mpsc::Sender<Result<Bytes, io::Error>>,
    /// Told when the body ends because no frame came in time, so that the answer is 408 and not 400.
    idle: oneshot::Sender<()>,
    declared: Option<u64>,
    clock: Arc<dyn Clock>,
}

/// Reads the frames of `frames` into the channel of the files service, in chunks of at most `CHUNK_BYTES`. A body that
/// ends is a closed channel; each fault (a read error, 30 s with no frame, a body that ends short of its `Content-Length`)
/// first sends an error. A service that drops the receiver (the limit, a stop, a dropped request) ends the pump with a
/// drain of the rest.
async fn pump(mut frames: BodyStream<Body>, pump: Pump) {
    let Pump { sender, idle, declared, clock } = pump;
    let mut read = 0_u64;
    loop {
        let next = tokio::select! {
            biased;
            () = sender.closed() => return drain_with(frames, clock.as_ref(), DRAIN).await,
            next = before(clock.as_ref(), IDLE, frames.next()) => next,
        };
        let frame = match next {
            None => {
                let _ = idle.send(());
                let _ = sender.send(Err(io::Error::new(io::ErrorKind::TimedOut, "the upload sent no data in time"))).await;
                return;
            }
            Some(None) => {
                if declared.is_some_and(|length| length != read) {
                    let _ = sender.send(Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the body ended short"))).await;
                }
                return;
            }
            Some(Some(Err(_))) => {
                let _ = sender.send(Err(io::Error::new(io::ErrorKind::ConnectionAborted, "the body was cut"))).await;
                return;
            }
            Some(Some(Ok(frame))) => frame,
        };
        // A trailer is no part of the body.
        let Ok(mut data) = frame.into_data() else { continue };
        read = read.saturating_add(data.len() as u64);
        while !data.is_empty() {
            let chunk = data.split_to(data.len().min(CHUNK_BYTES));
            if sender.send(Ok(chunk)).await.is_err() {
                return drain_with(frames, clock.as_ref(), DRAIN).await;
            }
        }
    }
}

/// The key of signed file URLs (plan 1e-2, ruling 17) from the master key of 1c: the sub-key `FileUrl`. The master key
/// is read at each use, so a rotation applies at once: each signed URL of before it is invalid.
///
/// The key holds the service weakly, so the files service does not keep it alive after its stop. A use when the
/// service is gone is refused with `server_busy`. The key and the MACs are never in a log or a message.
pub struct MasterFileKey(Weak<Auth>);

impl MasterFileKey {
    /// The key of the auth service `auth`.
    #[must_use]
    pub fn of(auth: &Arc<Auth>) -> MasterFileKey {
        MasterFileKey(Arc::downgrade(auth))
    }
}

impl FileUrlKey for MasterFileKey {
    fn file_url_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        master_mac(&self.0, MacLabel::FileUrl, parts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes_http::NoCallers;

    fn service() -> FileService {
        FileService::new(Box::new(|| None), Arc::new(NoCallers), &FileSettings::default(), Arc::new(ferrobase_data::SystemClock))
    }

    /// Two services of one process each count their own ids: the first id of each is `upload-1`.
    #[test]
    fn each_service_counts_its_own_request_ids() {
        let (first, second) = (service(), service());
        assert_eq!(first.request_id("upload"), "upload-1");
        assert_eq!(second.request_id("upload"), "upload-1");
        assert_eq!(first.request_id("upload"), "upload-2");
        assert_eq!(first.request_id_or(Some("api-9"), "upload"), "api-9", "a v1 request gives its own id");
        assert_eq!(first.request_id_or(None, "upload"), "upload-3", "a path of /api/files counts");
    }

    /// A body that the test feeds, and the sender of its frames.
    fn fed() -> (mpsc::Sender<Result<Bytes, io::Error>>, BodyStream<Body>) {
        let (sender, mut receiver) = mpsc::channel(4);
        let frames = futures_util::stream::poll_fn(move |context| receiver.poll_recv(context));
        (sender, BodyStream::new(Body::from_stream(frames)))
    }

    /// The time that passed on the paused clock is `limit`, up to the millisecond that the clock rounds to.
    fn assert_took(start: tokio::time::Instant, limit: Duration) {
        let took = start.elapsed();
        assert!(took >= limit - Duration::from_millis(5) && took < limit + Duration::from_secs(1), "took {took:?}, the limit is {limit:?}");
    }

    /// G53: the drain of a refused upload whose client sends nothing more ends at the idle limit, not at the limit in all.
    #[tokio::test(start_paused = true)]
    async fn the_drain_of_a_quiet_client_ends_at_the_idle_limit() {
        let (sender, frames) = fed();
        let start = tokio::time::Instant::now();
        drain_with(frames, &ferrobase_data::SystemClock, DRAIN).await;
        assert_took(start, DRAIN.idle);
        assert!(sender.is_closed(), "the body is dropped after the drain");
    }

    /// The refusal of a route of a small body (sign, limits, push, a Rust package route) keeps the short drain: a client
    /// that sends a frame each second is dropped after 5 s in all, not after the 20 s of an upload.
    #[tokio::test(start_paused = true)]
    async fn a_refusal_of_a_small_body_route_keeps_the_short_drain() {
        let (sender, mut receiver) = mpsc::channel::<Result<Bytes, io::Error>>(4);
        let body = Body::from_stream(futures_util::stream::poll_fn(move |context| receiver.poll_recv(context)));
        let start = tokio::time::Instant::now();
        let clock: Arc<dyn Clock> = Arc::new(ferrobase_data::SystemClock);
        let response = finish_unread(&clock, Some(body), Response::new(Body::empty()));
        assert_eq!(response.headers().get(axum::http::header::CONNECTION).map(HeaderValue::as_bytes), Some(&b"close"[..]));
        let client = async {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if sender.send(Ok(Bytes::from_static(b"x"))).await.is_err() {
                    return;
                }
            }
        };
        let dropped = tokio::time::timeout(DRAIN.wait * 2, client).await;
        assert!(dropped.is_ok(), "the body is dropped");
        let took = start.elapsed();
        assert!(took <= SMALL_DRAIN.wait + Duration::from_secs(1), "took {took:?}, the limit is {:?}", SMALL_DRAIN.wait);
    }

    /// G53 (a security bound): a slow client that sends a frame just before each idle limit cannot hold the connection
    /// past the limit in all.
    #[tokio::test(start_paused = true)]
    async fn a_slow_client_cannot_hold_the_drain_past_its_limit() {
        let (sender, frames) = fed();
        let start = tokio::time::Instant::now();
        let client = ferrobase_log::spawn(async move {
            loop {
                tokio::time::sleep(DRAIN.idle - Duration::from_secs(1)).await;
                if sender.send(Ok(Bytes::from_static(b"x"))).await.is_err() {
                    return;
                }
            }
        });
        // The guard turns a drain with no bound in all into a failed assertion: the paused clock gets to it.
        let ended = tokio::time::timeout(DRAIN.wait * 2, drain_with(frames, &ferrobase_data::SystemClock, DRAIN)).await;
        assert!(ended.is_ok(), "the drain ends at its limit in all");
        assert_took(start, DRAIN.wait);
        client.await.unwrap();
    }

    /// G53: the drain has no bound of bytes, only bounds of time: a body far over the upload limit is read to its end.
    #[tokio::test(start_paused = true)]
    async fn the_drain_reads_a_large_body_to_its_end() {
        let (sender, frames) = fed();
        let start = tokio::time::Instant::now();
        let drain = ferrobase_log::spawn(drain_with(frames, &ferrobase_data::SystemClock, DRAIN));
        let chunk = Bytes::from(vec![b'x'; 1024 * 1024]);
        for _ in 0..64 {
            sender.send(Ok(chunk.clone())).await.unwrap_or_else(|_| panic!("the drain dropped the body before its end"));
        }
        drop(sender);
        drain.await.unwrap();
        assert!(start.elapsed() < DRAIN.idle, "the end of the body ended the drain, not a time limit");
    }
}
