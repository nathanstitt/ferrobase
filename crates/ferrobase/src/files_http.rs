//! The files of the HTTP layer (part 1e-2): the MAC key of file URLs and the upload `POST /api/files`.
//!
//! An upload goes in this order: the throttle of the caller source, the plain HTTP rule, the bearer and its caller with
//! the scope `write`, the `Content-Length` against the limit, the name, a slot, and then the body, which a pump reads
//! frame by frame into a channel of the files service. Each body fault (a client that goes away, a read error, a wait
//! of 30 s for a frame, the limit) ends the channel with an error: a channel that closes with no error is a whole body,
//! and the service would store a body that was cut.
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, ORIGIN};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::Response;
use axum::routing::post;
use bytes::Bytes;
use ferrobase_auth::http::guard::{INSECURE_TRANSPORT, forwarded_for};
use ferrobase_auth::http::{PlainHttpPeers, TlsTransport};
use ferrobase_auth::secrets::MacLabel;
use ferrobase_auth::service::Auth;
use ferrobase_data::files::{FileUrlKey, Files, PutError, PutFile, check_name};
use ferrobase_data::{Clock, DbError};
use ferrobase_js::CHUNK_BYTES;
use futures_util::StreamExt;
use http_body_util::BodyStream;
use percent_encoding::percent_decode_str;
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

use crate::file_settings::FileSettings;
use crate::routes_http::{
    RouteCaller, bearer, before, busy, caller_with, closing, drain_later_with, drain_with, error_answer, master_mac, refuse, refused,
};

/// The chunks of an upload body that wait for the files service: the HTTP side reads ahead by at most this many.
const UPLOAD_CHUNKS: usize = 4;

/// The longest time between two frames of an upload body, on the clock of the service.
const IDLE: Duration = Duration::from_secs(30);

/// The most bytes that the layer reads and drops after it refused an upload, so that the client reads the answer and not
/// a reset.
const DRAIN_BYTES: u64 = 2 * 1024 * 1024;

/// The longest time of that read.
const DRAIN_WAIT: Duration = Duration::from_secs(5);

/// The name of a file whose upload has no `X-File-Name`.
const DEFAULT_NAME: &str = "file";

static NEXT_UPLOAD: AtomicU64 = AtomicU64::new(1);

/// The counts of the uploads that run: one for each user and one in all.
struct Slots {
    all: usize,
    per_user: usize,
    counts: Mutex<Counts>,
}

#[derive(Default)]
struct Counts {
    total: usize,
    users: HashMap<String, usize>,
}

/// One slot of an upload. The drop gives it back, also when the request is dropped.
struct SlotGuard {
    slots: Arc<Slots>,
    user: String,
}

impl Slots {
    fn new(all: usize, per_user: usize) -> Arc<Slots> {
        Arc::new(Slots { all, per_user, counts: Mutex::new(Counts::default()) })
    }

    /// A slot for `user`, or `None` when the user or the service has no more.
    fn take(self: &Arc<Slots>, user: &str) -> Option<SlotGuard> {
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        let mine = counts.users.get(user).copied().unwrap_or(0);
        if counts.total >= self.all || mine >= self.per_user {
            return None;
        }
        counts.total += 1;
        counts.users.insert(user.to_string(), mine + 1);
        Some(SlotGuard { slots: self.clone(), user: user.to_string() })
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        let mut counts = self.slots.counts.lock().unwrap_or_else(PoisonError::into_inner);
        counts.total = counts.total.saturating_sub(1);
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
    files: Box<dyn Fn() -> Option<Arc<Files>> + Send + Sync>,
    caller: Arc<dyn RouteCaller>,
    slots: Arc<Slots>,
    max_upload_bytes: u64,
    clock: Arc<dyn Clock>,
    plain_http: PlainHttpPeers,
}

impl FileService {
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
            slots: Slots::new(settings.uploads, settings.uploads_per_user),
            max_upload_bytes: settings.limits().max_upload_bytes,
            clock,
            plain_http: PlainHttpPeers::Any,
        }
    }

    /// The service with the rule of plain HTTP of `dev`: a request that carries a bearer needs a peer that the rule allows.
    #[must_use]
    pub fn with_plain_http(mut self, plain_http: PlainHttpPeers) -> FileService {
        self.plain_http = plain_http;
        self
    }
}

/// `POST /api/files`.
pub fn router(service: Arc<FileService>) -> Router {
    Router::new().route("/api/files", post(upload)).with_state(service).layer(axum::middleware::map_response(crate::routes_http::finish))
}

async fn upload(State(service): State<Arc<FileService>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let mut body = Some(body);
    let response = answer(&service, &parts, peer.ip(), &mut body).await;
    // A body that the answer did not read is read and dropped, and the connection closes after the answer: no unread
    // byte makes the kernel reset it.
    match body {
        Some(body) if !axum::body::HttpBody::is_end_stream(&body) => {
            drain_later_with(BodyStream::new(body), service.clock.clone(), DRAIN_BYTES, DRAIN_WAIT);
            closing(response)
        }
        _ => response,
    }
}

async fn answer(service: &Arc<FileService>, parts: &axum::http::request::Parts, peer: IpAddr, body: &mut Option<Body>) -> Response {
    let headers = &parts.headers;
    if let Err(refusal) = service.caller.admit(peer, forwarded_for(headers).as_deref()) {
        return refused(&refusal);
    }
    // A bearer must not cross a plain HTTP link from a peer that the rule of `dev` does not allow (as `/api/auth`). The
    // rule comes before the check of the token, so that the server does not read a token that crossed such a link.
    let tls = parts.extensions.get::<TlsTransport>().is_some();
    if headers.contains_key(AUTHORIZATION) && !service.plain_http.allows(peer, tls, headers.contains_key(ORIGIN)) {
        return refuse(403, "insecure_transport", INSECURE_TRANSPORT);
    }
    let token = match bearer(headers) {
        Err(refusal) => return *refusal,
        Ok(None) => return refuse(401, "invalid_token", "sign in to upload a file"),
        Ok(Some(token)) => token,
    };
    let identity = match caller_with(service.caller.as_ref(), &token, &parts.method).await {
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
    let Some(_slot) = service.slots.take(user.as_ref()) else {
        let error =
            json!({ "code": "too_many_uploads", "message": "too many uploads are running; send the upload again", "retryAfter": 1 });
        return error_answer(429, &error, Some(1));
    };
    let Some(body) = body.take() else { return refuse(400, "invalid_request", "the upload has no body") };
    let (sender, chunks) = mpsc::channel(UPLOAD_CHUNKS);
    let (idle_sender, mut idle) = oneshot::channel();
    tokio::spawn(pump(BodyStream::new(body), Pump { sender, idle: idle_sender, declared, clock: service.clock.clone() }));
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
                let gone = tokio::task::spawn_blocking(move || {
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
        Err(PutError::Storage(detail)) => {
            let request = format!("upload-{}", NEXT_UPLOAD.fetch_add(1, Ordering::Relaxed));
            tracing::error!(%request, %detail, "an upload could not be stored");
            let error = json!({ "code": "server_error", "message": "the server could not store the file", "requestId": request });
            error_answer(500, &error, None)
        }
    }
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
            () = sender.closed() => return drain_with(frames, clock.as_ref(), DRAIN_BYTES, DRAIN_WAIT).await,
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
                return drain_with(frames, clock.as_ref(), DRAIN_BYTES, DRAIN_WAIT).await;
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
