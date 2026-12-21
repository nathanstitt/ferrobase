//! An S3 service in the process, for the tests (feature `test-support`; never in a release build).
//!
//! The server is path style only. It keeps its objects in memory, checks each request with
//! [`verify_presigned`](crate::sigv4::verify_presigned) (the key, the current secret, the region and the clock of the
//! test), and has the tools of a test: held steps, failures, a stalled body and a record of each request. The record
//! holds the names of the query and never its values, so a test cannot print a signature by mistake.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use bytes::Bytes;
use data_encoding::HEXLOWER;
use percent_encoding::percent_decode_str;
use sha2::{Digest as _, Sha256};
use tokio::sync::{Notify, watch};

use crate::sigv4::{EXPIRED, verify_presigned};

/// The most bytes that the server keeps (objects and parts). A write past it is a 507: a fault of the test.
const MAX_STORED_BYTES: usize = 512 * 1024 * 1024;
/// The largest body of one request that the server reads.
const MAX_REQUEST_BYTES: usize = 64 * 1024 * 1024;
/// The size under which a part that is not the last is refused at the complete (the 5 MiB of S3).
const MIN_PART_BYTES: usize = 5 * 1024 * 1024;
const XML_NAMESPACE: &str = "http://s3.amazonaws.com/doc/2006-03-01/";

/// One request that the server saw: the method, the object key (or `""` for the bucket), the query names (no values),
/// and the status of the answer (0 while the request waits at a hold or is not answered yet).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// The HTTP method.
    pub method: String,
    /// The object key, or `""` for the bucket.
    pub key: String,
    /// The names of the query parameters, with no values.
    pub query: Vec<String>,
    /// The status of the answer.
    pub status: u16,
}

struct HoldShared {
    method: String,
    reached: Notify,
    release: Notify,
    released: AtomicBool,
    taken: AtomicBool,
}

/// A held step: the next request of a method waits at the server until `release` or the drop.
pub struct Hold {
    shared: Arc<HoldShared>,
}

impl Hold {
    /// Returns when the request waits at the server (after its signature check).
    pub async fn reached(&self) {
        self.shared.reached.notified().await;
    }

    /// Lets the request go on.
    pub fn release(self) {
        drop(self);
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.shared.released.store(true, Ordering::SeqCst);
        self.shared.release.notify_one();
    }
}

struct Failure {
    method: String,
    status: u16,
    times: usize,
    marker: String,
}

struct Upload {
    key: String,
    parts: BTreeMap<u16, Bytes>,
}

#[derive(Default)]
struct Book {
    objects: BTreeMap<String, Bytes>,
    seen: Vec<Seen>,
    last_query: Option<String>,
    holds: Vec<Arc<HoldShared>>,
    failures: Vec<Failure>,
    uploads: BTreeMap<String, Upload>,
    next_upload: u32,
    created: Vec<String>,
    completed: Vec<String>,
    aborted: Vec<String>,
    failing_part: Option<(u16, u16)>,
    stall_bytes: Option<usize>,
    ignore_range: bool,
    list_extra: Option<String>,
    /// The key of the n-th object of an endless list, and the next n.
    endless: Option<(EndlessKeys, u64)>,
}

/// The key (with the prefix of the deployment) of the n-th object of an endless list: it must grow with n.
type EndlessKeys = Arc<dyn Fn(u64) -> String + Send + Sync>;

impl Book {
    fn stored_bytes(&self) -> usize {
        let objects: usize = self.objects.values().map(Bytes::len).sum();
        let parts: usize = self.uploads.values().flat_map(|upload| upload.parts.values()).map(Bytes::len).sum();
        objects + parts
    }
}

struct Shared {
    clock: Mutex<Arc<dyn ferrobase_data::Clock>>,
    bucket: String,
    region: String,
    key: String,
    secret: Mutex<String>,
    state: Mutex<Book>,
    shutdown: watch::Receiver<()>,
    stall_dropped: Arc<watch::Sender<u64>>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, Book> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// An S3 service in the process for the tests (path style only): objects in memory, the checks of `verify_presigned`
/// on each request, and the tools of a test (held steps, failures, a record of each request).
pub struct S3Server {
    shared: Arc<Shared>,
    port: u16,
    task: tokio::task::JoinHandle<()>,
    // Dropped with the server: a stalled body ends then.
    _shutdown: watch::Sender<()>,
}

impl Drop for S3Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl S3Server {
    /// Binds `127.0.0.1:0`; `clock` checks the life of each URL.
    ///
    /// # Panics
    /// When the loopback address cannot be bound (a fault of the test machine).
    pub async fn start(clock: Arc<dyn ferrobase_data::Clock>, bucket: &str, region: &str, key: &str, secret: &str) -> S3Server {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a loopback port");
        let port = listener.local_addr().expect("the address of the listener").port();
        let (shutdown, receiver) = watch::channel(());
        let shared = Arc::new(Shared {
            clock: Mutex::new(clock),
            bucket: bucket.to_string(),
            region: region.to_string(),
            key: key.to_string(),
            secret: Mutex::new(secret.to_string()),
            state: Mutex::new(Book::default()),
            shutdown: receiver,
            stall_dropped: Arc::new(watch::Sender::new(0)),
        });
        let router = Router::new().fallback(handle).with_state(Arc::clone(&shared));
        let task = ferrobase_spawn::spawn(async move {
            // The server ends only when the task is aborted; an accept error of a test machine is not an event of a test.
            let _ = axum::serve(listener, router).await;
        });
        S3Server { shared, port, task, _shutdown: shutdown }
    }

    /// `http://127.0.0.1:<port>`.
    #[must_use]
    pub fn endpoint(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// From now on `clock` checks the life of each URL (a server that is made before the clock of its test exists).
    pub fn set_clock(&self, clock: Arc<dyn ferrobase_data::Clock>) {
        *self.shared.clock.lock().unwrap_or_else(PoisonError::into_inner) = clock;
    }

    /// From now on the server takes only `secret`.
    pub fn set_secret(&self, secret: &str) {
        *self.shared.secret.lock().unwrap_or_else(PoisonError::into_inner) = secret.to_string();
    }

    /// The bytes of an object.
    #[must_use]
    pub fn object(&self, key: &str) -> Option<Bytes> {
        self.shared.state().objects.get(key).cloned()
    }

    /// The keys of the objects, in order.
    #[must_use]
    pub fn keys(&self) -> Vec<String> {
        self.shared.state().objects.keys().cloned().collect()
    }

    /// Each request so far, in order.
    #[must_use]
    pub fn seen(&self) -> Vec<Seen> {
        self.shared.state().seen.clone()
    }

    /// The requests of a method so far (the count of `seen` with that method).
    #[must_use]
    pub fn count(&self, method: &str) -> usize {
        self.shared.state().seen.iter().filter(|seen| seen.method == method).count()
    }

    /// The next request of `method` waits at the server (after its check) until the hold is released or dropped.
    #[must_use]
    pub fn hold(&self, method: &str) -> Hold {
        let shared = Arc::new(HoldShared {
            method: method.to_string(),
            reached: Notify::new(),
            release: Notify::new(),
            released: AtomicBool::new(false),
            taken: AtomicBool::new(false),
        });
        self.shared.state().holds.push(Arc::clone(&shared));
        Hold { shared }
    }

    /// The next `times` requests of `method` answer `status` with the XML body
    /// `<Error><Code>X</Code><Message>{body_marker}</Message></Error>`. The answer is before the read of the body.
    pub fn fail_next(&self, method: &str, status: u16, times: usize, body_marker: &str) {
        self.shared.state().failures.push(Failure { method: method.to_string(), status, times, marker: body_marker.to_string() });
    }

    /// The upload ids that were created, completed and aborted.
    #[must_use]
    pub fn multipart(&self) -> (Vec<String>, Vec<String>, Vec<String>) {
        let state = self.shared.state();
        (state.created.clone(), state.completed.clone(), state.aborted.clone())
    }

    /// Puts an object as a test fixture (no request).
    pub fn insert(&self, key: &str, bytes: Bytes) {
        self.shared.state().objects.insert(key.to_string(), bytes);
    }

    /// The PUT of part `part` of the next multipart upload answers `status`.
    pub fn fail_part(&self, part: u16, status: u16) {
        self.shared.state().failing_part = Some((part, status));
    }

    /// The next GET sends its first `bytes` bytes and then sends nothing more until the server drops.
    pub fn stall_next_body(&self, bytes: usize) {
        self.shared.state().stall_bytes = Some(bytes);
    }

    /// The count of stalled bodies that the server has dropped: a body is dropped when its client closes the connection,
    /// so a test sees that a client gave up a download.
    #[must_use]
    pub fn stalled_bodies_dropped(&self) -> watch::Receiver<u64> {
        self.shared.stall_dropped.subscribe()
    }

    /// The next ranged GET answers 200 with the whole object (a service that ignores a range).
    pub fn ignore_next_range(&self) {
        self.shared.state().ignore_range = true;
    }

    /// The next list answers with one more `Contents` for `key` (a service that gives a key it should not).
    pub fn answer_list_with_key(&self, key: &str) {
        self.shared.state().list_extra = Some(key.to_string());
    }

    /// Every list answers a page of new keys `keys(0)`, `keys(1)`, … and says that more follow, for ever (a hostile
    /// service). `keys` gives the whole key and must grow with its argument.
    pub fn endless_list(&self, keys: impl Fn(u64) -> String + Send + Sync + 'static) {
        self.shared.state().endless = Some((Arc::new(keys), 0));
    }

    /// The query text of the last request (the test reads the credential and the signature on the wire).
    #[must_use]
    pub fn last_query(&self) -> Option<String> {
        self.shared.state().last_query.clone()
    }
}

/// A body that sends its first bytes and then waits until the server drops.
struct Stalled {
    first: Option<Bytes>,
    end: Pin<Box<dyn Future<Output = ()> + Send>>,
    dropped: Arc<watch::Sender<u64>>,
}

impl Drop for Stalled {
    fn drop(&mut self) {
        self.dropped.send_modify(|count| *count += 1);
    }
}

impl http_body::Body for Stalled {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Result<http_body::Frame<Bytes>, Infallible>>> {
        if let Some(first) = self.first.take() {
            return Poll::Ready(Some(Ok(http_body::Frame::data(first))));
        }
        match self.end.as_mut().poll(context) {
            Poll::Ready(()) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// What the request is, after the split of its URL.
struct Call {
    method: Method,
    /// The name of the request for `Seen`, the holds and the failures: the method, or `LIST` for a ListObjectsV2.
    label: String,
    host: String,
    path: String,
    raw_query: String,
    key: String,
    right_bucket: bool,
    query: Vec<(String, String)>,
    headers: HeaderMap,
}

async fn handle(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path().to_string();
    let raw_query = parts.uri.query().unwrap_or("").to_string();
    let host = parts.headers.get(header::HOST).and_then(|value| value.to_str().ok()).unwrap_or("").to_string();
    let (right_bucket, key) = split_path(&shared.bucket, &path);
    let query: Vec<(String, String)> = raw_query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(name), decode(value))
        })
        .collect();
    let is_list = parts.method == Method::GET
        && right_bucket
        && key.is_empty()
        && query.iter().any(|(name, value)| name == "list-type" && value == "2");
    let label = if is_list { "LIST".to_string() } else { parts.method.as_str().to_string() };
    let call = Call { method: parts.method, label, host, path, raw_query, key, right_bucket, query, headers: parts.headers };

    let index = {
        let mut state = shared.state();
        state.seen.push(Seen {
            method: call.label.clone(),
            key: if call.right_bucket { call.key.clone() } else { String::new() },
            query: call.query.iter().map(|(name, _)| name.clone()).collect(),
            status: 0,
        });
        state.last_query = Some(call.raw_query.clone());
        state.seen.len() - 1
    };
    let response = answer(&shared, &call, body).await;
    if let Some(seen) = shared.state().seen.get_mut(index) {
        seen.status = response.status().as_u16();
    }
    response
}

/// The check of the signature, the hold, the failure, and then the S3 call.
async fn answer(shared: &Shared, call: &Call, body: Body) -> Response {
    let secret = shared.secret.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let clock = shared.clock.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let now_ms = clock.now_ms();
    let checked = verify_presigned(
        call.method.as_str(),
        &call.host,
        &call.path,
        &call.raw_query,
        &call.headers,
        &shared.key,
        &secret,
        &shared.region,
        now_ms,
    );
    match checked {
        Ok(()) => {}
        Err(EXPIRED) => return error_xml(StatusCode::FORBIDDEN, "AccessDenied", "Request has expired"),
        Err(_) => return error_xml(StatusCode::FORBIDDEN, "SignatureDoesNotMatch", "The request signature does not match"),
    }
    if !call.right_bucket {
        return error_xml(StatusCode::NOT_FOUND, "NoSuchBucket", "The specified bucket does not exist");
    }

    let held = {
        let state = shared.state();
        state
            .holds
            .iter()
            .find(|hold| hold.method == call.label && !hold.released.load(Ordering::SeqCst) && !hold.taken.load(Ordering::SeqCst))
            .map(|hold| {
                hold.taken.store(true, Ordering::SeqCst);
                Arc::clone(hold)
            })
    };
    if let Some(hold) = held {
        hold.reached.notify_one();
        hold.release.notified().await;
    }

    if let Some(failed) = take_failure(shared, &call.label) {
        return failed;
    }

    let needs_body = matches!(call.method, Method::PUT | Method::POST);
    let bytes = if needs_body {
        match axum::body::to_bytes(body, MAX_REQUEST_BYTES).await {
            Ok(bytes) => bytes,
            Err(_) => return error_xml(StatusCode::PAYLOAD_TOO_LARGE, "EntityTooLarge", "The body is too large"),
        }
    } else {
        Bytes::new()
    };
    dispatch(shared, call, bytes)
}

fn take_failure(shared: &Shared, method: &str) -> Option<Response> {
    let mut state = shared.state();
    let at = state.failures.iter().position(|failure| failure.method == method && failure.times > 0)?;
    let failure = &mut state.failures[at];
    failure.times -= 1;
    let status = StatusCode::from_u16(failure.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let code = match status {
        StatusCode::SERVICE_UNAVAILABLE => "SlowDown",
        StatusCode::INTERNAL_SERVER_ERROR => "InternalError",
        _ => "Failure",
    };
    let response = error_xml(status, code, &failure.marker);
    if failure.times == 0 {
        state.failures.remove(at);
    }
    Some(response)
}

fn dispatch(shared: &Shared, call: &Call, body: Bytes) -> Response {
    let has = |name: &str| call.query.iter().any(|(found, _)| found == name);
    let value = |name: &str| call.query.iter().find(|(found, _)| found == name).map(|(_, value)| value.as_str());
    if call.key.is_empty() {
        return match call.method {
            Method::HEAD => empty(StatusCode::OK),
            Method::GET if call.label == "LIST" => list_objects(shared, call),
            _ => error_xml(StatusCode::METHOD_NOT_ALLOWED, "MethodNotAllowed", "The method is not allowed on the bucket"),
        };
    }
    match call.method {
        Method::POST if has("uploads") => create_upload(shared, &call.key),
        Method::POST => match value("uploadId") {
            Some(id) => complete_upload(shared, &call.key, id, &body),
            None => error_xml(StatusCode::BAD_REQUEST, "InvalidRequest", "A POST needs uploads or uploadId"),
        },
        Method::PUT => match (value("uploadId"), value("partNumber")) {
            (Some(id), Some(number)) => put_part(shared, &call.key, id, number, body),
            (None, None) => {
                let create_only = call.headers.get(header::IF_NONE_MATCH).is_some_and(|value| value.as_bytes() == b"*");
                put_object(shared, &call.key, body, create_only)
            }
            _ => error_xml(StatusCode::BAD_REQUEST, "InvalidRequest", "A part needs partNumber and uploadId"),
        },
        Method::DELETE => match value("uploadId") {
            Some(id) => abort_upload(shared, &call.key, id),
            None => {
                shared.state().objects.remove(&call.key);
                empty(StatusCode::NO_CONTENT)
            }
        },
        Method::GET | Method::HEAD => get_object(shared, call),
        _ => error_xml(StatusCode::METHOD_NOT_ALLOWED, "MethodNotAllowed", "The method is not allowed"),
    }
}

/// ListObjectsV2 (path style): the keys in byte order that start with `prefix`, after `start-after` and after the
/// `continuation-token` (the last key of the page before), at most `max-keys` (1 000 by default). No `EncodingType`, so
/// a key comes back as it was put. A test can add one `Contents` with `answer_list_with_key`.
fn list_objects(shared: &Shared, call: &Call) -> Response {
    let value = |name: &str| call.query.iter().find(|(found, _)| found == name).map(|(_, value)| value.as_str());
    let prefix = value("prefix").unwrap_or("");
    let max: usize = value("max-keys").and_then(|text| text.parse().ok()).unwrap_or(1000).min(1000);
    let after = [value("start-after"), value("continuation-token")].into_iter().flatten().max().unwrap_or("").to_string();
    let (mut listed, more, extra) = {
        let mut state = shared.state();
        if let Some((keys, next)) = state.endless.as_mut() {
            // A service that never ends its list: each page is `max` new keys, and there is always more.
            let page: Vec<(String, usize, String)> = (*next..*next + max as u64).map(|n| (keys(n), 1, etag_of(b"x"))).collect();
            *next += max as u64;
            (page, true, None)
        } else {
            let mut matching = state.objects.iter().filter(|(key, _)| key.starts_with(prefix) && key.as_str() > after.as_str());
            let listed: Vec<(String, usize, String)> =
                matching.by_ref().take(max).map(|(key, bytes)| (key.clone(), bytes.len(), etag_of(bytes))).collect();
            let more = matching.next().is_some();
            (listed, more, state.list_extra.take())
        }
    };
    let token = listed.last().map(|(key, _, _)| key.clone());
    if let Some(extra) = extra {
        listed.push((extra, 1, etag_of(b"x")));
    }
    let mut body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListBucketResult xmlns=\"{XML_NAMESPACE}\"><Name>{}</Name><Prefix>{}</Prefix><KeyCount>{}</KeyCount><MaxKeys>{max}</MaxKeys><IsTruncated>{more}</IsTruncated>",
        xml_escape(&shared.bucket),
        xml_escape(prefix),
        listed.len(),
    );
    for (key, size, etag) in &listed {
        body.push_str(&format!(
            "<Contents><Key>{}</Key><LastModified>2026-12-14T00:00:00.000Z</LastModified><ETag>{}</ETag><Size>{size}</Size><StorageClass>STANDARD</StorageClass></Contents>",
            xml_escape(key),
            xml_escape(etag),
        ));
    }
    if let (true, Some(token)) = (more, token) {
        body.push_str(&format!("<NextContinuationToken>{}</NextContinuationToken>", xml_escape(&token)));
    }
    body.push_str("</ListBucketResult>");
    xml(StatusCode::OK, body)
}

fn put_object(shared: &Shared, key: &str, body: Bytes, create_only: bool) -> Response {
    let mut state = shared.state();
    // `If-None-Match: *` is checked and the object is stored under one lock, as the service does.
    if create_only && state.objects.contains_key(key) {
        return error_xml(
            StatusCode::PRECONDITION_FAILED,
            "PreconditionFailed",
            "At least one of the pre-conditions you specified did not hold",
        );
    }
    let replaced = state.objects.get(key).map_or(0, Bytes::len);
    if state.stored_bytes() - replaced + body.len() > MAX_STORED_BYTES {
        return error_xml(StatusCode::INSUFFICIENT_STORAGE, "InsufficientStorage", "The test server is full");
    }
    let etag = etag_of(&body);
    state.objects.insert(key.to_string(), body);
    with_header(empty(StatusCode::OK), header::ETAG, &etag)
}

fn get_object(shared: &Shared, call: &Call) -> Response {
    let (object, ignore, stall) = {
        let mut state = shared.state();
        let object = state.objects.get(&call.key).cloned();
        let ranged = call.headers.contains_key(header::RANGE);
        let ignore = ranged && std::mem::take(&mut state.ignore_range);
        let stall = if call.method == Method::GET && object.is_some() { state.stall_bytes.take() } else { None };
        (object, ignore, stall)
    };
    let Some(object) = object else {
        return error_xml(StatusCode::NOT_FOUND, "NoSuchKey", "The specified key does not exist");
    };
    let total = object.len();
    let range = if ignore { None } else { call.headers.get(header::RANGE).and_then(|value| value.to_str().ok()) };
    let (status, slice, content_range) = match range.map(|text| parse_range(text, total)) {
        None => (StatusCode::OK, object.clone(), None),
        Some(Some((start, end))) => (StatusCode::PARTIAL_CONTENT, object.slice(start..=end), Some(format!("bytes {start}-{end}/{total}"))),
        Some(None) => return error_xml(StatusCode::RANGE_NOT_SATISFIABLE, "InvalidRange", "The requested range is not satisfiable"),
    };

    let mut headers: Vec<(HeaderName, String)> = vec![
        (header::CONTENT_LENGTH, slice.len().to_string()),
        (header::ETAG, etag_of(&object)),
        (header::ACCEPT_RANGES, "bytes".to_string()),
        (header::CONTENT_TYPE, "binary/octet-stream".to_string()),
    ];
    if let Some(content_range) = content_range {
        headers.push((header::CONTENT_RANGE, content_range));
    }
    // The answer of S3 carries each `response-*` parameter of the query as a header.
    for (parameter, name) in [
        ("response-content-type", header::CONTENT_TYPE),
        ("response-content-disposition", header::CONTENT_DISPOSITION),
        ("response-cache-control", header::CACHE_CONTROL),
    ] {
        if let Some((_, value)) = call.query.iter().find(|(found, _)| found == parameter) {
            headers.retain(|(existing, _)| *existing != name);
            headers.push((name, value.clone()));
        }
    }

    let body = if call.method == Method::HEAD {
        Body::empty()
    } else if let Some(first) = stall {
        let first = slice.slice(..first.min(slice.len()));
        let mut shutdown = shared.shutdown.clone();
        let end = Box::pin(async move { while shutdown.changed().await.is_ok() {} });
        Body::new(Stalled { first: Some(first), end, dropped: Arc::clone(&shared.stall_dropped) })
    } else {
        Body::from(slice)
    };
    let mut response = Response::new(body);
    *response.status_mut() = status;
    for (name, value) in headers {
        match HeaderValue::from_str(&value) {
            Ok(value) => {
                response.headers_mut().insert(name, value);
            }
            Err(_) => return error_xml(StatusCode::BAD_REQUEST, "InvalidArgument", "A response header is not valid"),
        }
    }
    response
}

fn create_upload(shared: &Shared, key: &str) -> Response {
    let mut state = shared.state();
    state.next_upload += 1;
    let id = format!("u{}", state.next_upload);
    state.uploads.insert(id.clone(), Upload { key: key.to_string(), parts: BTreeMap::new() });
    state.created.push(id.clone());
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><InitiateMultipartUploadResult xmlns=\"{XML_NAMESPACE}\"><Bucket>{}</Bucket><Key>{}</Key><UploadId>{id}</UploadId></InitiateMultipartUploadResult>",
        xml_escape(&shared.bucket),
        xml_escape(key),
    );
    xml(StatusCode::OK, body)
}

fn put_part(shared: &Shared, key: &str, id: &str, number: &str, body: Bytes) -> Response {
    let Ok(number) = number.parse::<u16>() else {
        return error_xml(StatusCode::BAD_REQUEST, "InvalidArgument", "The part number is not valid");
    };
    if !(1..=10_000).contains(&number) {
        return error_xml(StatusCode::BAD_REQUEST, "InvalidArgument", "The part number is not valid");
    }
    let mut state = shared.state();
    if state.uploads.get(id).is_none_or(|upload| upload.key != key) {
        return error_xml(StatusCode::NOT_FOUND, "NoSuchUpload", "The upload does not exist");
    }
    if let Some((part, status)) = state.failing_part
        && part == number
    {
        state.failing_part = None;
        let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        return error_xml(status, "InternalError", "The part failed (a fault of the test)");
    }
    let replaced = state.uploads.get(id).and_then(|upload| upload.parts.get(&number)).map_or(0, Bytes::len);
    if state.stored_bytes() - replaced + body.len() > MAX_STORED_BYTES {
        return error_xml(StatusCode::INSUFFICIENT_STORAGE, "InsufficientStorage", "The test server is full");
    }
    if let Some(upload) = state.uploads.get_mut(id) {
        upload.parts.insert(number, body);
    }
    with_header(empty(StatusCode::OK), header::ETAG, &format!("\"p{number}\""))
}

fn complete_upload(shared: &Shared, key: &str, id: &str, body: &[u8]) -> Response {
    let mut state = shared.state();
    if state.uploads.get(id).is_none_or(|upload| upload.key != key) {
        return error_xml(StatusCode::NOT_FOUND, "NoSuchUpload", "The upload does not exist");
    }
    let Some(listed) = parse_complete_body(&String::from_utf8_lossy(body)) else {
        return error_xml(StatusCode::BAD_REQUEST, "MalformedXML", "The body of the complete is not valid");
    };
    let Some(upload) = state.uploads.get(id) else {
        return error_xml(StatusCode::NOT_FOUND, "NoSuchUpload", "The upload does not exist");
    };
    let mut joined = Vec::new();
    let mut last_number = 0;
    for (position, (number, etag)) in listed.iter().enumerate() {
        if *number <= last_number {
            return error_xml(StatusCode::BAD_REQUEST, "InvalidPartOrder", "The parts are not in order");
        }
        last_number = *number;
        let Some(part) = upload.parts.get(number) else {
            return error_xml(StatusCode::BAD_REQUEST, "InvalidPart", "A part was not uploaded");
        };
        if *etag != format!("\"p{number}\"") {
            return error_xml(StatusCode::BAD_REQUEST, "InvalidPart", "The ETag of a part does not match");
        }
        let is_last = position + 1 == listed.len();
        if !is_last && part.len() < MIN_PART_BYTES {
            return error_xml(StatusCode::BAD_REQUEST, "EntityTooSmall", "A part that is not the last is under 5 MiB");
        }
        joined.extend_from_slice(part);
    }
    // The parts leave with the upload, so they do not count with the new object.
    let parts_total: usize = upload.parts.values().map(Bytes::len).sum();
    let object = Bytes::from(joined);
    let replaced = state.objects.get(key).map_or(0, Bytes::len);
    if state.stored_bytes() - parts_total - replaced + object.len() > MAX_STORED_BYTES {
        return error_xml(StatusCode::INSUFFICIENT_STORAGE, "InsufficientStorage", "The test server is full");
    }
    let etag = etag_of(&object);
    state.objects.insert(key.to_string(), object);
    state.uploads.remove(id);
    state.completed.push(id.to_string());
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><CompleteMultipartUploadResult xmlns=\"{XML_NAMESPACE}\"><Location>{}</Location><Bucket>{}</Bucket><Key>{}</Key><ETag>{}</ETag></CompleteMultipartUploadResult>",
        xml_escape(key),
        xml_escape(&shared.bucket),
        xml_escape(key),
        xml_escape(&etag),
    );
    xml(StatusCode::OK, body)
}

fn abort_upload(shared: &Shared, key: &str, id: &str) -> Response {
    let mut state = shared.state();
    if state.uploads.get(id).is_none_or(|upload| upload.key != key) {
        return error_xml(StatusCode::NOT_FOUND, "NoSuchUpload", "The upload does not exist");
    }
    state.uploads.remove(id);
    state.aborted.push(id.to_string());
    empty(StatusCode::NO_CONTENT)
}

/// The `(part number, ETag)` of each `<Part>` of the body of a complete, in the order of the body. `None` when the list
/// is empty or a part is not valid.
fn parse_complete_body(body: &str) -> Option<Vec<(u16, String)>> {
    let mut listed = Vec::new();
    let mut rest = body;
    while let Some((_, after)) = rest.split_once("<Part>") {
        let (part, remaining) = after.split_once("</Part>")?;
        let number = between(part, "<PartNumber>", "</PartNumber>")?.trim().parse().ok()?;
        let etag = between(part, "<ETag>", "</ETag>")?.trim().replace("&quot;", "\"");
        listed.push((number, etag));
        rest = remaining;
    }
    if listed.is_empty() { None } else { Some(listed) }
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let (_, after) = text.split_once(open)?;
    after.split_once(close).map(|(inside, _)| inside)
}

/// `bytes=a-b` or `bytes=a-` as an inclusive range inside `total`; `None` for another form or a range that holds no byte.
fn parse_range(text: &str, total: usize) -> Option<(usize, usize)> {
    let spec = text.strip_prefix("bytes=")?;
    let (start, end) = spec.split_once('-')?;
    let start: usize = start.parse().ok()?;
    let last = total.checked_sub(1)?;
    let end = if end.is_empty() { last } else { end.parse::<usize>().ok()?.min(last) };
    if start > end { None } else { Some((start, end)) }
}

/// `(whether the bucket is the right one, the object key)` of a path style path: `/<bucket>/<key...>`.
fn split_path(bucket: &str, path: &str) -> (bool, String) {
    let trimmed = path.strip_prefix('/').unwrap_or(path);
    let (name, key) = trimmed.split_once('/').unwrap_or((trimmed, ""));
    (decode(name) == bucket, decode(key))
}

fn decode(text: &str) -> String {
    percent_decode_str(text).decode_utf8_lossy().into_owned()
}

fn etag_of(bytes: &[u8]) -> String {
    format!("\"{}\"", HEXLOWER.encode(&Sha256::digest(bytes)))
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn error_xml(status: StatusCode, code: &str, message: &str) -> Response {
    xml(
        status,
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>{code}</Code><Message>{}</Message></Error>", xml_escape(message)),
    )
}

fn xml(status: StatusCode, body: String) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/xml"));
    response
}

fn empty(status: StatusCode) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    response
}

fn with_header(mut response: Response, name: HeaderName, value: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(value) {
        response.headers_mut().insert(name, value);
    }
    response
}
