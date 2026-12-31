//! The v1 data API below `/api/ferrobase/v1/` (plan remote-cli-1, Tasks 13 to 15; spec 2c): the record reads, the
//! record write, the call of a function and the two file paths of the remote command line. The name `ferrobase` is
//! reserved for packages, so no package loses a path. A file path runs the answer of `files_http` (ruling 26) after the
//! checks below, so it has the limit, the request id and the log line of each v1 path.
//!
//! Each request runs in this order (rulings 21, 23 and 30): the throttle of 1c and the rule of plain HTTP
//! (`admit_request`); the caller check with the route's own scope need (`api_caller`; the method never sets it); the
//! limit of the credential, whose place is held until both the answer and the work have ended; the body (at most 1 MiB); the work on a
//! blocking thread (a call: in a task of its own); and one log line. Each answer has `X-Request-Id` and the headers of `routes_http::finish`. An
//! unknown path below the prefix is the 404 JSON `not_found`, after the caller check.
pub mod call;
pub mod cursor;
pub mod errors;
pub mod limit;
pub mod records;
pub mod write;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::HeaderValue;
use axum::http::header::{ALLOW, CONTENT_LENGTH, CONTENT_TYPE};
use axum::response::Response;
use axum::routing::{any, get, post};
use bytes::{Bytes, BytesMut};
use ferrobase_auth::http::PlainHttpPeers;
use ferrobase_data::{BuildIdentity, Clock, CollectionName, Database, ServerCode, User};
use ferrobase_js::{RouteScopes, ScopeNeed};
use ferrobase_sync::auth::{Binding, Identity};
use ferrobase_sync::calls::Calls;
use futures_util::StreamExt;
use http_body_util::{BodyExt as _, BodyStream};
use percent_encoding::percent_decode_str;
use serde_json::Value;

use self::errors::ApiError;
use self::limit::{CredentialLimits, InFlight, LimitSettings, LimitTime, SinceStart};
use ferrobase_packages::package_auth::BearerRefusal;
use zeroize::Zeroizing;

use crate::files_http::FileService;
use crate::operator_http::OperatorService;
use crate::routes_http::{
    AnswerCode, DrainLimits, RouteCaller, admit_request, api_caller, bearer, before, busy, closing, drain_later_with, finish, refuse,
    refused_in,
};

/// The path below which the v1 data API is.
pub const PREFIX: &str = "/api/ferrobase/v1";

/// The most bytes of the body of a v1 request (1 MiB, the body limit of a route: fact M32).
pub const BODY_LIMIT: u64 = 1024 * 1024;

/// The longest time to read a whole body (the body wait of a route).
const BODY_WAIT: Duration = Duration::from_secs(60);

/// The bounds of the drain of a body that the API did not read (as a route: 2 MiB, 5 s).
const DRAIN: DrainLimits = DrainLimits { bytes: 2 * 1024 * 1024, wait: Duration::from_secs(5), idle: Duration::from_secs(5) };

/// The name of the header of the request id.
pub(crate) const REQUEST_ID: &str = "x-request-id";

/// What a request of the API works on: the values of the backend of now.
#[derive(Clone)]
pub struct ApiBackend {
    /// The database.
    pub database: Arc<Database>,
    /// The server code of a write: its guards and hooks.
    pub code: Arc<dyn ServerCode>,
    /// The functions of the server code.
    pub calls: Arc<dyn Calls>,
    /// The build of the server code.
    pub build: BuildIdentity,
}

/// Where a request reads the backend of now: the live generation of `serve`, or the backend that runs in `dev`; `None`
/// while no backend runs (the answer is `503 server_busy`).
pub type BackendSource = Arc<dyn Fn() -> Option<ApiBackend> + Send + Sync>;

/// The v1 data API of one server.
pub struct DataApi {
    backend: BackendSource,
    pub(crate) caller: Arc<dyn RouteCaller>,
    pub(crate) plain_http: PlainHttpPeers,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) limits: CredentialLimits,
    /// The time of the limits: monotonic, not the clock of the database.
    limit_time: Arc<dyn LimitTime>,
    next_request: AtomicU64,
    /// The file service of the two file paths; with none, each file path is `503 server_busy`.
    files: Option<Arc<FileService>>,
    /// The operator functions; with none, each operator path is `404 not_found`.
    pub(crate) operator: Option<Arc<OperatorService>>,
}

impl DataApi {
    /// The API on `backend`, with the caller source `caller`, the rule of plain HTTP `plain_http` and the clock of the
    /// body waits `clock`. The limits read the time since this call (`Instant`), not `clock`.
    #[must_use]
    pub fn new(backend: BackendSource, caller: Arc<dyn RouteCaller>, plain_http: PlainHttpPeers, clock: Arc<dyn Clock>) -> DataApi {
        DataApi {
            backend,
            caller,
            plain_http,
            clock,
            limits: CredentialLimits::new(LimitSettings::STANDARD),
            limit_time: Arc::new(SinceStart::now()),
            next_request: AtomicU64::new(1),
            files: None,
            operator: None,
        }
    }

    /// The backend of now; `None` while no backend runs.
    pub(crate) fn backend(&self) -> Option<ApiBackend> {
        (self.backend)()
    }

    /// The API with the file service `files` for the two file paths (the service of the routes of `/api/files`).
    #[must_use]
    pub fn with_files(mut self, files: Arc<FileService>) -> DataApi {
        self.files = Some(files);
        self
    }

    /// The API with the operator functions `operator` below `operator/`.
    #[must_use]
    pub fn with_operator(mut self, operator: Arc<OperatorService>) -> DataApi {
        self.operator = Some(operator);
        self
    }

    /// The API with the limit numbers `settings` in place of those of ruling 21 (for a test of the limit wiring).
    #[must_use]
    pub fn with_limits(mut self, settings: LimitSettings) -> DataApi {
        self.limits = CredentialLimits::new(settings);
        self
    }

    /// The API with the time source `time` for the limits in place of the time since the start (for a test).
    #[must_use]
    pub fn with_limit_time(mut self, time: Arc<dyn LimitTime>) -> DataApi {
        self.limit_time = time;
        self
    }

    /// The id of the next request, as `api-1`.
    pub(crate) fn request_id(&self) -> String {
        format!("api-{}", self.next_request.fetch_add(1, Ordering::Relaxed))
    }

    /// The monotonic time, for the bucket of a credential.
    pub(crate) fn now(&self) -> Duration {
        self.limit_time.elapsed()
    }
}

/// The router of the v1 data API.
pub fn router(api: Arc<DataApi>) -> Router {
    let rest = format!("{PREFIX}/{{*rest}}");
    Router::new()
        .route(&format!("{PREFIX}/records/query"), post(query).fallback(other_method_post))
        .route(&format!("{PREFIX}/records/aggregate"), post(aggregate).fallback(other_method_post))
        .route(&format!("{PREFIX}/records/write"), post(write_records).fallback(other_method_post))
        .route(&format!("{PREFIX}/call/{{name}}"), post(call_function).fallback(other_method_post))
        .route(&format!("{PREFIX}/files"), post(upload_file).fallback(other_method_post))
        .route(&format!("{PREFIX}/files/{{id}}"), get(download_file).fallback(other_method_get))
        .route(&format!("{PREFIX}/records/{{a}}/{{id}}"), get(get_record).fallback(other_method_get))
        .route(&format!("{PREFIX}/records/{{a}}/{{b}}/{{id}}"), get(get_record).fallback(other_method_get))
        .merge(crate::operator_http::routes())
        .route(PREFIX, any(unknown))
        .route(&format!("{PREFIX}/"), any(unknown))
        .route(&rest, any(unknown))
        .with_state(api)
        .layer(axum::middleware::map_response(finish))
}

/// The fixed name of each route, for the log line.
#[derive(Debug, Clone, Copy)]
enum Route {
    Query,
    Get,
    Aggregate,
    Write,
    Call,
    Upload,
    Download,
    /// A path that the API does not have.
    Unknown,
    /// A path of the API with another method; the value is the `Allow` header.
    Method(&'static str),
}

impl Route {
    fn name(self) -> &'static str {
        match self {
            Route::Query => "records.query",
            Route::Get => "records.get",
            Route::Aggregate => "records.aggregate",
            Route::Write => "records.write",
            Route::Call => "call",
            Route::Upload => "files.upload",
            Route::Download => "files.download",
            Route::Unknown => "unknown",
            Route::Method(_) => "method",
        }
    }

    /// The scope that the route needs (ruling 30): each answer that gives data needs `read`. A write needs `write`; its
    /// dry run needs `read` too, which the route checks after it reads the body. A call needs `read` before the name is
    /// looked up, and then the need of its function. An upload needs `write` and a download `read` (the answer of
    /// `files_http` checks the same need again). An unknown path and a wrong method give no data, so each credential gets
    /// their refusal; they still need a credential.
    fn need(self) -> Option<ScopeNeed> {
        match self {
            Route::Query | Route::Get | Route::Aggregate | Route::Call | Route::Download => Some(ScopeNeed::Read),
            Route::Write | Route::Upload => Some(ScopeNeed::Write),
            Route::Unknown | Route::Method(_) => None,
        }
    }
}

/// The answer of a path with no work: 404 `not_found`, or the JSON 405 with `Allow`.
fn no_route(route: Route) -> Response {
    match route {
        Route::Method(allow) => {
            let mut response = refuse(405, "method_not_allowed", "this path has no route for this method");
            response.headers_mut().insert(ALLOW, HeaderValue::from_static(allow));
            response
        }
        _ => ApiError::not_found("no such path below /api/ferrobase/v1").response(),
    }
}

/// What the log line of a request holds. No body, filter, argument or record (ruling 23).
#[derive(Default)]
struct Logged {
    user: Option<String>,
    credential: Option<String>,
    collection: Option<String>,
    /// The name of a function that the server code has (a name that the client chose and no function has is not logged).
    function: Option<String>,
}

/// The work of a route after the checks: it gets the backend and the user, and runs on a blocking thread.
type Work = Box<dyn FnOnce(&ApiBackend, &User) -> records::Read + Send>;

async fn query(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, Route::Query, peer, request).await
}

async fn aggregate(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, Route::Aggregate, peer, request).await
}

/// `GET records/{a}/{id}` and `GET records/{a}/{b}/{id}`: `serve` decodes the path after the caller check, so a path
/// that does not decode is a JSON answer with a request id, as each other answer.
async fn get_record(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, Route::Get, peer, request).await
}

async fn write_records(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, Route::Write, peer, request).await
}

async fn call_function(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, Route::Call, peer, request).await
}

async fn upload_file(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, Route::Upload, peer, request).await
}

/// `GET` and `HEAD files/{id}`.
async fn download_file(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, Route::Download, peer, request).await
}

async fn unknown(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, Route::Unknown, peer, request).await
}

async fn other_method_post(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, Route::Method("POST"), peer, request).await
}

async fn other_method_get(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, Route::Method("GET, HEAD"), peer, request).await
}

/// The address and the id of a `GET records/...` path, each segment percent-decoded.
///
/// # Errors
///
/// `invalid_request` for a segment that is not UTF-8 after the decode, and for a path of another form.
fn record_target(path: &str) -> Result<(String, String), ApiError> {
    let invalid = || ApiError::invalid_request("the path is not records/<address>/<id> in UTF-8");
    let rest = path.strip_prefix(PREFIX).and_then(|rest| rest.strip_prefix("/records/")).ok_or_else(invalid)?;
    let segments = rest
        .split('/')
        .map(|segment| percent_decode_str(segment).decode_utf8().map(std::borrow::Cow::into_owned).map_err(|_| invalid()))
        .collect::<Result<Vec<String>, ApiError>>()?;
    match segments.as_slice() {
        [address, id] => Ok((address.clone(), id.clone())),
        [package, short, id] => Ok((format!("{package}/{short}"), id.clone())),
        _ => Err(invalid()),
    }
}

/// Runs `job` on a blocking thread and holds `place` until the job ends: an answer that the client drops (a closed
/// connection drops the handler) does not give the place back while the work still runs (ruling 21).
pub(crate) async fn run_held<T: Send + 'static>(
    place: InFlight,
    job: impl FnOnce() -> T + Send + 'static,
) -> Result<T, tokio::task::JoinError> {
    ferrobase_log::spawn_blocking(move || {
        let _held = place;
        job()
    })
    .await
}

/// One request: the checks in order, the work, the request id and the log line.
async fn serve(api: &Arc<DataApi>, route: Route, peer: SocketAddr, request: Request) -> Response {
    let started = Instant::now();
    let request_id = api.request_id();
    let mut logged = Logged::default();
    let (parts, body) = request.into_parts();
    let mut body = Some(body);
    let response = checked(api, (route, &request_id), &parts, peer, &mut body, &mut logged).await.unwrap_or_else(|refusal| *refusal);
    let mut response = finish_unread(api, body, response);
    if let Ok(value) = HeaderValue::from_str(&request_id) {
        response.headers_mut().insert(REQUEST_ID, value);
    }
    log_line(&request_id, route, &logged, &response, started);
    response
}

/// The caller of a request: with the scope of the route, or any credential for a path that gives no data. A 500 refusal
/// has `request_id` in its body.
pub(crate) async fn caller_of(
    api: &DataApi,
    headers: &axum::http::HeaderMap,
    need: Option<ScopeNeed>,
    request_id: &str,
) -> Result<Identity, Refusal> {
    if let Some(need) = need {
        return api_caller(api.caller.as_ref(), headers, need, request_id).await;
    }
    let Some(token) = bearer(headers)?.map(Zeroizing::new) else {
        let missing = BearerRefusal::Missing;
        return Err(Box::new(refuse(missing.status(), missing.code(), missing.message())));
    };
    api.caller.identity(&token).await.map_err(|refusal| Box::new(refused_in(&refusal, request_id)))
}

/// An answer that ends a request before its work (boxed: an answer is large).
pub(crate) type Refusal = Box<Response>;

/// The checks of rulings 21, 23 and 30 in order, then the work.
async fn checked(
    api: &Arc<DataApi>,
    (route, request_id): (Route, &str),
    parts: &axum::http::request::Parts,
    peer: SocketAddr,
    body: &mut Option<Body>,
    logged: &mut Logged,
) -> Result<Response, Refusal> {
    let client = admit_request(api.caller.as_ref(), &api.plain_http, &parts.headers, &parts.extensions, peer.ip())?;
    let identity = caller_of(api, &parts.headers, route.need(), request_id).await?;
    let credential = credential_of(&identity);
    logged.user = Some(identity.user.id.as_str().to_owned());
    logged.credential = Some(credential.clone());
    let place = api.limits.admit(&credential, api.now()).map_err(|_| Box::new(rate_limited()))?;
    let (work, named): (Work, Option<CollectionName>) = match route {
        Route::Query | Route::Aggregate => {
            let bytes = read_body(api, &parts.headers, body).await?;
            let named = records::collection_of(&bytes);
            let read: fn(&Database, &User, &Bytes) -> records::Read =
                if matches!(route, Route::Query) { records::query } else { records::aggregate };
            (Box::new(move |backend, user| read(&backend.database, user, &bytes)), named)
        }
        Route::Get => {
            let (address, id) = record_target(parts.uri.path()).map_err(|error| Box::new(error.response()))?;
            let named = records::address_name(&address);
            (Box::new(move |backend, user| records::get(&backend.database, user, &address, &id)), named)
        }
        Route::Write => {
            let bytes = read_body(api, &parts.headers, body).await?;
            let prepared = write::prepare(&bytes, &parts.headers).map_err(|error| Box::new(error.response()))?;
            let scopes = identity.scopes.map(|scopes| RouteScopes { read: scopes.read, write: scopes.write });
            // A dry run gives records only, so it needs `read` as well as `write` (ruling 30).
            if prepared.mode == write::Mode::DryRun
                && let Some(scope) = RouteScopes::lacking(scopes, ScopeNeed::ReadWrite)
            {
                return Err(Box::new(refuse(403, "insufficient_scope", &format!("the token has no scope {scope}"))));
            }
            // The records of a real write are read only for a credential with `read`, or a session (ruling 30).
            let reads = RouteScopes::lacking(scopes, ScopeNeed::Read).is_none();
            let named = prepared.collection();
            let (mark, request_id) = (identity.mark.clone(), request_id.to_owned());
            (Box::new(move |backend, user| write::write(backend, (user, mark), prepared, reads, request_id)), named)
        }
        Route::Call => return called(api, request_id, parts, body, (identity, place), client, logged).await,
        Route::Upload | Route::Download => return filed(api, (route, request_id), parts, peer, body, place).await,
        Route::Unknown | Route::Method(_) => return Err(Box::new(no_route(route))),
    };
    let Some(backend) = (api.backend)() else { return Err(Box::new(busy())) };
    // The log line names only a collection of the schema: a name that parses has no length limit, and the client
    // chooses it, so no other text of a request reaches the log (ruling 23).
    logged.collection = named.filter(|name| backend.database.schema().collections.contains_key(name)).map(|name| name.to_string());
    let user = identity.user;
    let joined = run_held(place, move || work(&backend, &user)).await;
    match joined {
        Ok(Ok(answer)) => Ok(json_answer(&answer)),
        Ok(Err(error)) => Ok(error.response_of(request_id)),
        Err(error) => {
            tracing::error!(target: "ferrobase::data_api", %error, request_id, "the work of a data API request stopped");
            Ok(ApiError::storage().response_of(request_id))
        }
    }
}

/// The rest of `POST call/{name}` after the caller check with `read` and the limit (ruling 30): the name, the body, the
/// function (none: `404 unknown_function`), the need of its scope, then the call, which holds `place` until it ends.
/// `client` is the address of the client that `admit_request` computed for this request.
async fn called(
    api: &Arc<DataApi>,
    request_id: &str,
    parts: &axum::http::request::Parts,
    body: &mut Option<Body>,
    (identity, place): (Identity, InFlight),
    client: IpAddr,
    logged: &mut Logged,
) -> Result<Response, Refusal> {
    let name = call::name_of(parts.uri.path()).map_err(|error| Box::new(error.response()))?;
    let bytes = read_body(api, &parts.headers, body).await?;
    let args = call::args_of(&bytes).map_err(|error| Box::new(error.response()))?;
    let Some(backend) = (api.backend)() else { return Err(Box::new(busy())) };
    let Some(scope) = backend.calls.function(&name) else {
        return Err(Box::new(ApiError::new(404, "unknown_function", "this server has no function with that name").response()));
    };
    logged.function = Some(name.clone());
    let scopes = identity.scopes.map(|scopes| RouteScopes { read: scopes.read, write: scopes.write });
    if let Some(scope) = RouteScopes::lacking(scopes, call::need_of(scope)) {
        return Err(Box::new(refuse(403, "insufficient_scope", &format!("the token has no scope {scope}"))));
    }
    let request = call::request_of(name, args, request_id, identity, client);
    let commits = request.commits.clone();
    Ok(call::run(place, backend.calls.call(request), commits, request_id).await)
}

/// The rest of a file path after the caller check and the limit (ruling 26): the answer of `files_http`, which does its
/// own checks of the caller, the owner and the transport again. `place` is held until the answer ends: an upload reads
/// its whole body before it answers, and a download holds the place in its body until the last byte or the drop.
async fn filed(
    api: &Arc<DataApi>,
    (route, request_id): (Route, &str),
    parts: &axum::http::request::Parts,
    peer: SocketAddr,
    body: &mut Option<Body>,
    place: InFlight,
) -> Result<Response, Refusal> {
    use crate::files_http::{v1_download_answer, v1_upload_answer};
    let Some(files) = api.files.clone() else { return Err(Box::new(busy())) };
    // An error body of the file service has the id of this request, as its `X-Request-Id` (ruling 20).
    if matches!(route, Route::Upload) {
        let response = v1_upload_answer(&files, (parts, request_id), peer.ip(), body.take()).await;
        drop(place);
        return Ok(response);
    }
    let Some(id) = file_id(parts.uri.path()) else { return Err(Box::new(crate::files_http::not_found())) };
    let response = v1_download_answer(&files, (parts, request_id), peer.ip(), &id).await;
    Ok(held_to_end(response, place))
}

/// The id of a `files/{id}` path, percent-decoded; `None` for a path that does not decode to UTF-8.
fn file_id(path: &str) -> Option<String> {
    let id = path.strip_prefix(PREFIX)?.strip_prefix("/files/")?;
    percent_decode_str(id).decode_utf8().ok().map(std::borrow::Cow::into_owned)
}

/// `response` with `place` in its body: the place goes back when the body ends or is dropped (ruling 21).
fn held_to_end(response: Response, place: InFlight) -> Response {
    let (head, body) = response.into_parts();
    let body = body.map_frame(move |frame| {
        let _held = &place;
        frame
    });
    Response::from_parts(head, Body::new(body))
}

/// The key of the limit of a credential: its kind and the binding id (never the token text).
pub(crate) fn credential_of(identity: &Identity) -> String {
    match &identity.binding {
        Binding::Session { id, .. } => format!("session:{id}"),
        Binding::ApiToken(id) => format!("token:{id}"),
    }
}

/// `429 rate_limited` with `Retry-After: 1` (ruling 21).
pub(crate) fn rate_limited() -> Response {
    let mut error = ApiError::new(429, "rate_limited", "this credential sends too many requests; send the request again later");
    error.retry_after = Some(1);
    error.response()
}

/// The whole body, at most [`BODY_LIMIT`] bytes, read before [`BODY_WAIT`] ends.
///
/// # Errors
///
/// `413 too_large` (the connection closes) for a larger body, `408 request_timeout` for a body that does not arrive in
/// time, `400 invalid_request` for a cut body.
pub(crate) async fn read_body(api: &DataApi, headers: &axum::http::HeaderMap, body: &mut Option<Body>) -> Result<Bytes, Refusal> {
    let Some(taken) = body.take() else { return Ok(Bytes::new()) };
    let too_large = || Box::new(closing(refuse(413, "too_large", "the body is larger than the limit of this route")));
    let declared = headers.get(CONTENT_LENGTH).and_then(|value| value.to_str().ok()).and_then(|text| text.parse::<u64>().ok());
    let mut frames = BodyStream::new(taken);
    if declared.is_some_and(|length| length > BODY_LIMIT) {
        drain_later_with(frames, api.clock.clone(), DRAIN);
        return Err(too_large());
    }
    let gathered = before(api.clock.as_ref(), BODY_WAIT, async {
        let mut bytes = BytesMut::new();
        while let Some(frame) = frames.next().await {
            let Ok(frame) = frame else { return Err(false) };
            let Ok(data) = frame.into_data() else { continue };
            if bytes.len() as u64 + data.len() as u64 > BODY_LIMIT {
                return Err(true);
            }
            bytes.extend_from_slice(&data);
        }
        Ok(bytes.freeze())
    })
    .await;
    match gathered {
        Some(Ok(bytes)) => Ok(bytes),
        Some(Err(true)) => {
            drain_later_with(frames, api.clock.clone(), DRAIN);
            Err(too_large())
        }
        Some(Err(false)) => Err(Box::new(closing(refuse(400, "invalid_request", "the body was cut")))),
        None => Err(Box::new(closing(refuse(408, "request_timeout", "the body did not arrive in time")))),
    }
}

/// A body that the answer did not read is read and dropped, and the connection closes after the answer.
pub(crate) fn finish_unread(api: &DataApi, body: Option<Body>, response: Response) -> Response {
    match body {
        Some(body) if !axum::body::HttpBody::is_end_stream(&body) => {
            drain_later_with(BodyStream::new(body), api.clock.clone(), DRAIN);
            closing(response)
        }
        _ => response,
    }
}

pub(crate) fn json_answer(answer: &Value) -> Response {
    let mut response = Response::new(Body::from(answer.to_string()));
    response.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

/// The one log line of a request (ruling 23): the ids, the route, the collection or the function, the status, the code
/// and the time.
fn log_line(request_id: &str, route: Route, logged: &Logged, response: &Response, started: Instant) {
    let status = response.status().as_u16();
    let code = if status >= 400 { error_code(response) } else { None };
    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    tracing::info!(
        target: "ferrobase::data_api",
        event = "data_api",
        request_id,
        user = logged.user.as_deref().unwrap_or(""),
        credential = logged.credential.as_deref().unwrap_or(""),
        route = route.name(),
        collection = logged.collection.as_deref().unwrap_or(""),
        function = logged.function.as_deref().unwrap_or(""),
        status,
        code = code.unwrap_or(""),
        ms,
        "data_api"
    );
}

/// The code of an error answer, which `routes_http::error_answer` keeps on the answer (a code of the server).
pub(crate) fn error_code(response: &Response) -> Option<&str> {
    response.extensions().get::<AnswerCode>().map(|code| code.0.as_str())
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::task::Poll;

    use axum::http::header::{AUTHORIZATION, RETRY_AFTER};
    use ferrobase_data::TestClock;
    use ferrobase_sync::auth::{Scopes, SessionKind, session_user};
    use ferrobase_sync::test_support::HANG_GUARD;
    use tower::ServiceExt as _;

    use super::limit::LimitRefusal;
    use super::*;
    use ferrobase_js::RouteIdentity;

    use crate::routes_http::{CallerRefusal, NoCallers};

    /// A caller source that gives one API token with the scope `read` (and `write` when the field is true) for each
    /// bearer.
    struct OneToken {
        write: bool,
    }

    impl RouteCaller for OneToken {
        fn caller<'a>(&'a self, token: &'a str) -> Pin<Box<dyn Future<Output = Result<RouteIdentity, CallerRefusal>> + Send + 'a>> {
            NoCallers.caller(token)
        }

        fn identity<'a>(&'a self, _token: &'a str) -> Pin<Box<dyn Future<Output = Result<Identity, CallerRefusal>> + Send + 'a>> {
            let kind = SessionKind::ApiToken;
            let user = session_user(ferrobase_data::test_id("ann").into(), "member".to_owned(), kind, false, None, None);
            let scopes = Some(Scopes { read: true, write: self.write, admin: false });
            let binding = Binding::ApiToken("t1".to_owned());
            Box::pin(async move { Ok(Identity { user, kind, mfa: false, scopes, binding, expires_at: None, mark: None, user_tag: None }) })
        }
    }

    /// An API with no backend (each request that passes the checks is `503 server_busy`), the limit `settings` and `clock`.
    fn api_of(settings: LimitSettings, clock: TestClock) -> Arc<DataApi> {
        let backend: BackendSource = Arc::new(|| None);
        let caller = Arc::new(OneToken { write: false });
        Arc::new(DataApi::new(backend, caller, PlainHttpPeers::loopback_only(), Arc::new(clock)).with_limits(settings))
    }

    /// An API with no backend and the standard limits, for a token that also has the scope `write`.
    fn write_api() -> Arc<DataApi> {
        let backend: BackendSource = Arc::new(|| None);
        let caller = Arc::new(OneToken { write: true });
        Arc::new(
            DataApi::new(backend, caller, PlainHttpPeers::loopback_only(), Arc::new(TestClock::at(0))).with_limits(LimitSettings::STANDARD),
        )
    }

    /// A request from a loopback peer with a bearer.
    fn request(method: &str, path: &str, body: Body) -> Request {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(AUTHORIZATION, "Bearer any")
            .header(CONTENT_TYPE, "application/json")
            .body(body)
            .unwrap();
        request.extensions_mut().insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40_000))));
        request
    }

    /// The status, the error code and the `Retry-After` of an answer; the answer has `X-Request-Id`.
    async fn answer_of(api: &Arc<DataApi>, request: Request) -> (u16, Option<String>, Option<String>) {
        let response = tokio::time::timeout(HANG_GUARD, router(api.clone()).oneshot(request)).await.unwrap().unwrap();
        assert!(response.headers().contains_key(REQUEST_ID), "the answer has X-Request-Id");
        let status = response.status().as_u16();
        let retry = response.headers().get(RETRY_AFTER).and_then(|value| value.to_str().ok()).map(str::to_owned);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, body["error"]["code"].as_str().map(str::to_owned), retry)
    }

    fn query() -> Request {
        request("POST", "/api/ferrobase/v1/records/query", Body::from(r#"{"collection": "users"}"#))
    }

    /// I3: the router counts each request in the limit of its credential. With a burst of 1 and no refill, the first
    /// request passes the limit (503: no backend) and the second is 429 `rate_limited` with `Retry-After: 1`; with no
    /// place in flight, the first is 429. The time never moves, so the result does not depend on it.
    #[tokio::test]
    async fn the_router_counts_each_request_in_the_limit() {
        let one = LimitSettings { rate_per_second: 0, burst: 1, ..LimitSettings::STANDARD };
        let api = api_of(one, TestClock::at(0));
        assert_eq!(answer_of(&api, query()).await, (503, Some("server_busy".to_owned()), Some("1".to_owned())));
        assert_eq!(answer_of(&api, query()).await, (429, Some("rate_limited".to_owned()), Some("1".to_owned())));

        let none = LimitSettings { in_flight: 0, ..LimitSettings::STANDARD };
        let api = api_of(none, TestClock::at(0));
        assert_eq!(answer_of(&api, query()).await, (429, Some("rate_limited".to_owned()), Some("1".to_owned())));
    }

    /// A limit time that moves only when the test moves it.
    #[derive(Clone, Default)]
    struct StepTime(Arc<std::sync::Mutex<Duration>>);

    impl StepTime {
        fn advance(&self, by: Duration) {
            *self.0.lock().unwrap() += by;
        }
    }

    impl LimitTime for StepTime {
        fn elapsed(&self) -> Duration {
            *self.0.lock().unwrap()
        }
    }

    /// M1: the limit reads the monotonic time of the API, not the clock of the database. With 1 request a second and
    /// a burst of 1: a step of the clock of one hour forward gives no refill; one second of the monotonic time gives
    /// one (the twin).
    #[tokio::test]
    async fn the_limit_reads_the_monotonic_time() {
        let one = LimitSettings { rate_per_second: 1, burst: 1, ..LimitSettings::STANDARD };
        let clock = TestClock::at(1_000_000);
        let time = StepTime::default();
        let backend: BackendSource = Arc::new(|| None);
        let api = DataApi::new(backend, Arc::new(OneToken { write: false }), PlainHttpPeers::loopback_only(), Arc::new(clock.clone()))
            .with_limits(one)
            .with_limit_time(Arc::new(time.clone()));
        let api = Arc::new(api);
        assert_eq!(answer_of(&api, query()).await.0, 503, "the burst");
        assert_eq!(answer_of(&api, query()).await.0, 429, "the bucket is empty");
        clock.advance(Duration::from_secs(3600));
        assert_eq!(answer_of(&api, query()).await.0, 429, "a step of the clock gives no refill");
        time.advance(Duration::from_secs(1));
        assert_eq!(answer_of(&api, query()).await.0, 503, "one second of the monotonic time gives one request");
    }

    /// The JSON text of `levels` objects with serde_json's `RawValue` token key, each under `inner` arrays. With the
    /// `raw_value` feature on, a `Value` parse reads the string of a token key as JSON again, with a new depth limit.
    fn token_nested(levels: usize, inner: usize) -> String {
        (0..levels).fold("1".to_owned(), |text, _| {
            let quoted = Value::String(text).to_string();
            format!("{}{{\"$serde_json::private::RawValue\":{quoted}}}{}", "[".repeat(inner), "]".repeat(inner))
        })
    }

    /// The answer of `POST call/notes.x` with `body`, on a thread with the stack of a tokio worker (2 MiB), as in the
    /// binary.
    fn call_answer_on_worker_stack(body: String) -> (u16, Option<String>, Option<String>) {
        std::thread::scope(|scope| {
            let worker = ferrobase_spawn::thread("token-call").stack_size(2 * 1024 * 1024).spawn_scoped(scope, move || {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                let api = api_of(LimitSettings::STANDARD, TestClock::at(0));
                runtime.block_on(answer_of(&api, request("POST", "/api/ferrobase/v1/call/notes.x", Body::from(body))))
            });
            worker.unwrap().join().unwrap()
        })
    }

    /// A call body nested deeper than serde_json's limit of 128 through the `RawValue` token key is `400
    /// invalid_request`, as a body nested 130 deep is (no backend: a body that parses is `503 server_busy`).
    #[test]
    fn a_call_body_nested_through_the_raw_value_token_is_invalid_request() {
        let refused = (400, Some("invalid_request".to_owned()), None);
        let plain = format!("{}1{}", "[".repeat(130), "]".repeat(130));
        assert_eq!(call_answer_on_worker_stack(plain), refused, "the twin: 130 plain levels");
        let body = token_nested(17, 126);
        assert!(body.len() as u64 <= BODY_LIMIT, "{} bytes", body.len());
        assert_eq!(call_answer_on_worker_stack(body), refused, "17 token levels, about 2 150 deep");
    }

    /// A call body that is one `RawValue` token object is `400 invalid_request`: the parse must not put the JSON of
    /// its string in its place.
    #[test]
    fn a_call_body_with_the_raw_value_token_key_is_invalid_request() {
        let body = r#"{"$serde_json::private::RawValue":"{\"a\":1}"}"#.to_owned();
        assert_eq!(call_answer_on_worker_stack(body), (400, Some("invalid_request".to_owned()), None));
    }

    /// A keyed `records/write` of one insert whose row field `body` is `field`.
    fn write_of(field: &str) -> Request {
        let body = format!(r#"{{"ops":[{{"op":"insert","collection":"notes","row":{{"id":"r1","body":{field}}}}}]}}"#);
        let mut request = request("POST", "/api/ferrobase/v1/records/write", Body::from(body));
        request.headers_mut().insert(write::IDEMPOTENCY_KEY, HeaderValue::from_static("key-0000000000001"));
        request
    }

    /// A write whose row field holds the `RawValue` token object is `400 invalid_request`: the parse must not put the
    /// JSON of its string in its place. A key that only looks like the token passes the parse (no backend: `503`).
    #[tokio::test]
    async fn a_write_row_field_with_the_raw_value_token_key_is_invalid_request() {
        let api = write_api();
        let answer = answer_of(&api, write_of(r#"{"$serde_json::private::RawValue":"{\"a\":1}"}"#)).await;
        assert_eq!((answer.0, answer.1.as_deref()), (400, Some("invalid_request")), "the token key");
        let answer = answer_of(&api, write_of(r#"{"$serde_json::private::RawValue ":"{\"a\":1}"}"#)).await;
        assert_eq!((answer.0, answer.1.as_deref()), (503, Some("server_busy")), "a key that only looks like the token");
    }

    /// M2: a GET path that does not decode to UTF-8 is the JSON `invalid_request`, after the caller check.
    #[tokio::test]
    async fn a_path_that_does_not_decode_is_invalid_request() {
        let api = api_of(LimitSettings::STANDARD, TestClock::at(0));
        let answer = answer_of(&api, request("GET", "/api/ferrobase/v1/records/%FF/x", Body::empty())).await;
        assert_eq!((answer.0, answer.1.as_deref()), (400, Some("invalid_request")));
        let answer = answer_of(&api, request("GET", "/api/ferrobase/v1/records/users/x", Body::empty())).await;
        assert_eq!((answer.0, answer.1.as_deref()), (503, Some("server_busy")), "the twin path decodes");
        let mut anonymous = request("GET", "/api/ferrobase/v1/records/%FF/x", Body::empty());
        anonymous.headers_mut().remove(AUTHORIZATION);
        let answer = answer_of(&api, anonymous).await;
        assert_eq!((answer.0, answer.1.as_deref()), (401, Some("unauthenticated")), "the caller check comes first");
    }

    /// M3: a body that does not arrive in time is 408 (the clock moves when the body is first read, after the wait has
    /// started); a cut body is 400 `invalid_request`; a chunked body of 1 MiB + 1 byte is 413 `too_large`.
    #[tokio::test]
    async fn the_refusals_of_a_body() {
        let clock = TestClock::at(0);
        let api = api_of(LimitSettings::STANDARD, clock.clone());
        let mut moved = false;
        let late = futures_util::stream::poll_fn(move |_| {
            if !moved {
                moved = true;
                clock.advance(BODY_WAIT + Duration::from_secs(1));
            }
            Poll::<Option<Result<Bytes, std::io::Error>>>::Pending
        });
        let answer = answer_of(&api, request("POST", "/api/ferrobase/v1/records/query", Body::from_stream(late))).await;
        assert_eq!((answer.0, answer.1.as_deref()), (408, Some("request_timeout")));

        let cut = futures_util::stream::iter([Ok(Bytes::from_static(b"{\"coll")), Err(std::io::Error::other("cut"))]);
        let answer = answer_of(&api, request("POST", "/api/ferrobase/v1/records/query", Body::from_stream(cut))).await;
        assert_eq!((answer.0, answer.1.as_deref()), (400, Some("invalid_request")));

        let limit = usize::try_from(BODY_LIMIT).unwrap();
        let chunks = futures_util::stream::iter([Ok::<_, std::io::Error>(Bytes::from(vec![b' '; limit])), Ok(Bytes::from_static(b" "))]);
        let answer = answer_of(&api, request("POST", "/api/ferrobase/v1/records/query", Body::from_stream(chunks))).await;
        assert_eq!((answer.0, answer.1.as_deref()), (413, Some("too_large")));
        let json: &[u8] = br#"{"collection": "users"}"#;
        let whole = futures_util::stream::iter([
            Ok::<_, std::io::Error>(Bytes::from(vec![b' '; limit - json.len()])),
            Ok(Bytes::from_static(json)),
        ]);
        let answer = answer_of(&api, request("POST", "/api/ferrobase/v1/records/query", Body::from_stream(whole))).await;
        assert_eq!((answer.0, answer.1.as_deref()), (503, Some("server_busy")), "the twin of exactly 1 MiB passes");
    }

    /// I1: the place of a request is held while its work runs, also when the answer is dropped (a closed connection).
    #[tokio::test]
    async fn a_dropped_answer_keeps_its_place_until_the_work_ends() {
        let limits = CredentialLimits::new(LimitSettings { in_flight: 1, ..LimitSettings::STANDARD });
        let place = limits.admit("token:t1", Duration::ZERO).unwrap();
        let (started, has_started) = tokio::sync::oneshot::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let answer = ferrobase_log::spawn(run_held(place, move || {
            let _ = started.send(());
            let _ = released.recv_timeout(HANG_GUARD);
        }));
        tokio::time::timeout(HANG_GUARD, has_started).await.unwrap().unwrap();
        answer.abort();
        assert!(answer.await.is_err_and(|error| error.is_cancelled()), "the answer is dropped");
        assert_eq!(limits.admit("token:t1", Duration::ZERO).err(), Some(LimitRefusal::InFlight), "the work still holds the place");
        release.send(()).unwrap();
    }
}
