//! The v1 data API below `/api/ferrobase/v1/` (plan remote-cli-1, Task 13; spec 2c): the record reads of the remote
//! command line. The name `ferrobase` is reserved for packages, so no package loses a path.
//!
//! Each request runs in this order (rulings 21, 23 and 30): the throttle of 1c and the rule of plain HTTP
//! (`admit_request`); the caller check with the route's own scope need (`api_caller`; the method never sets it); the
//! limit of the credential, whose place is held to the end of the answer; the body (at most 1 MiB); the work on a
//! blocking thread; and one log line. Each answer has `X-Request-Id` and the headers of `routes_http::finish`. An
//! unknown path below the prefix is the 404 JSON `not_found`, after the caller check.
pub mod cursor;
pub mod errors;
pub mod limit;
pub mod records;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::HeaderValue;
use axum::http::header::{ALLOW, CONTENT_LENGTH, CONTENT_TYPE};
use axum::response::Response;
use axum::routing::{any, get, post};
use bytes::{Bytes, BytesMut};
use ferrobase_auth::http::PlainHttpPeers;
use ferrobase_data::{Clock, Database, ServerCode, User};
use ferrobase_js::ScopeNeed;
use ferrobase_sync::auth::{Binding, Identity};
use ferrobase_sync::calls::Calls;
use futures_util::StreamExt;
use http_body_util::BodyStream;
use serde_json::Value;

use self::errors::ApiError;
use self::limit::{CredentialLimits, LimitSettings};
use ferrobase_packages::package_auth::BearerRefusal;
use zeroize::Zeroizing;

use crate::routes_http::{
    AnswerCode, DrainLimits, RouteCaller, admit_request, api_caller, bearer, before, busy, closing, drain_later_with, finish, refuse,
    refused,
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
const REQUEST_ID: &str = "x-request-id";

/// What a request of the API works on: the values of the backend of now.
#[derive(Clone)]
pub struct ApiBackend {
    /// The database.
    pub database: Arc<Database>,
    /// The server code of a write: its guards and hooks.
    pub code: Arc<dyn ServerCode>,
    /// The functions of the server code.
    pub calls: Arc<dyn Calls>,
}

/// Where a request reads the backend of now: the live generation of `serve`, or the backend that runs in `dev`; `None`
/// while no backend runs (the answer is `503 server_busy`).
pub type BackendSource = Arc<dyn Fn() -> Option<ApiBackend> + Send + Sync>;

/// The v1 data API of one server.
pub struct DataApi {
    backend: BackendSource,
    caller: Arc<dyn RouteCaller>,
    plain_http: PlainHttpPeers,
    clock: Arc<dyn Clock>,
    limits: CredentialLimits,
    next_request: AtomicU64,
}

impl DataApi {
    /// The API on `backend`, with the caller source `caller`, the rule of plain HTTP `plain_http` and the clock of the
    /// limits `clock`.
    #[must_use]
    pub fn new(backend: BackendSource, caller: Arc<dyn RouteCaller>, plain_http: PlainHttpPeers, clock: Arc<dyn Clock>) -> DataApi {
        DataApi {
            backend,
            caller,
            plain_http,
            clock,
            limits: CredentialLimits::new(LimitSettings::STANDARD),
            next_request: AtomicU64::new(1),
        }
    }

    /// The id of the next request, as `api-1`.
    fn request_id(&self) -> String {
        format!("api-{}", self.next_request.fetch_add(1, Ordering::Relaxed))
    }

    /// The time of the clock, for the bucket of a credential.
    fn now(&self) -> Duration {
        Duration::from_millis(u64::try_from(self.clock.now_ms()).unwrap_or(0))
    }
}

/// The router of the v1 data API.
pub fn router(api: Arc<DataApi>) -> Router {
    let rest = format!("{PREFIX}/{{*rest}}");
    Router::new()
        .route(&format!("{PREFIX}/records/query"), post(query).fallback(other_method_post))
        .route(&format!("{PREFIX}/records/aggregate"), post(aggregate).fallback(other_method_post))
        .route(&format!("{PREFIX}/records/{{a}}/{{id}}"), get(get_one).fallback(other_method_get))
        .route(&format!("{PREFIX}/records/{{a}}/{{b}}/{{id}}"), get(get_two).fallback(other_method_get))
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
            Route::Unknown => "unknown",
            Route::Method(_) => "method",
        }
    }

    /// The scope that the route needs (ruling 30): each answer that gives data needs `read`. An unknown path and a wrong
    /// method give no data, so each credential gets their refusal; they still need a credential.
    fn need(self) -> Option<ScopeNeed> {
        match self {
            Route::Query | Route::Get | Route::Aggregate => Some(ScopeNeed::Read),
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
}

/// The work of a route after the checks: it gets the backend, the user and the body, and runs on a blocking thread.
type Work = Box<dyn FnOnce(&Database, &User, &Bytes) -> records::Read + Send>;

async fn query(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    let work: Work = Box::new(records::query);
    serve(&api, Route::Query, peer, request, Some(work)).await
}

async fn aggregate(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    let work: Work = Box::new(records::aggregate);
    serve(&api, Route::Aggregate, peer, request, Some(work)).await
}

async fn get_one(
    State(api): State<Arc<DataApi>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path((address, id)): Path<(String, String)>,
    request: Request,
) -> Response {
    get_record(&api, peer, address, id, request).await
}

async fn get_two(
    State(api): State<Arc<DataApi>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path((package, short, id)): Path<(String, String, String)>,
    request: Request,
) -> Response {
    get_record(&api, peer, format!("{package}/{short}"), id, request).await
}

async fn get_record(api: &Arc<DataApi>, peer: SocketAddr, address: String, id: String, request: Request) -> Response {
    let work: Work = Box::new(move |database, user, _body| records::get(database, user, &address, &id));
    serve(api, Route::Get, peer, request, Some(work)).await
}

async fn unknown(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, Route::Unknown, peer, request, None).await
}

async fn other_method_post(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, Route::Method("POST"), peer, request, None).await
}

async fn other_method_get(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, Route::Method("GET, HEAD"), peer, request, None).await
}

/// One request: the checks in order, the work, the request id and the log line.
async fn serve(api: &Arc<DataApi>, route: Route, peer: SocketAddr, request: Request, work: Option<Work>) -> Response {
    let started = Instant::now();
    let request_id = api.request_id();
    let mut logged = Logged::default();
    let (parts, body) = request.into_parts();
    let mut body = Some(body);
    let response = checked(api, route, &parts, peer, &mut body, work, &mut logged).await.unwrap_or_else(|refusal| *refusal);
    let mut response = finish_unread(api, body, response);
    if let Ok(value) = HeaderValue::from_str(&request_id) {
        response.headers_mut().insert(REQUEST_ID, value);
    }
    log_line(&request_id, route, &logged, &response, started);
    response
}

/// The caller of a request: with the scope of the route, or any credential for a path that gives no data.
async fn caller_of(api: &DataApi, headers: &axum::http::HeaderMap, need: Option<ScopeNeed>) -> Result<Identity, Refusal> {
    if let Some(need) = need {
        return api_caller(api.caller.as_ref(), headers, need).await;
    }
    let Some(token) = bearer(headers)?.map(Zeroizing::new) else {
        let missing = BearerRefusal::Missing;
        return Err(Box::new(refuse(missing.status(), missing.code(), missing.message())));
    };
    api.caller.identity(&token).await.map_err(|refusal| Box::new(refused(&refusal)))
}

/// An answer that ends a request before its work (boxed: an answer is large).
type Refusal = Box<Response>;

/// The checks of rulings 21, 23 and 30 in order, then the work.
async fn checked(
    api: &Arc<DataApi>,
    route: Route,
    parts: &axum::http::request::Parts,
    peer: SocketAddr,
    body: &mut Option<Body>,
    work: Option<Work>,
    logged: &mut Logged,
) -> Result<Response, Refusal> {
    if let Some(refusal) = admit_request(api.caller.as_ref(), &api.plain_http, &parts.headers, &parts.extensions, peer.ip()) {
        return Err(Box::new(refusal));
    }
    let identity = caller_of(api, &parts.headers, route.need()).await?;
    let credential = credential_of(&identity);
    logged.user = Some(identity.user.id.as_str().to_owned());
    logged.credential = Some(credential.clone());
    let _in_flight = api.limits.admit(&credential, api.now()).map_err(|_| Box::new(rate_limited()))?;
    let Some(work) = work else { return Err(Box::new(no_route(route))) };
    let bytes = match route {
        Route::Query | Route::Aggregate => read_body(api, &parts.headers, body).await?,
        Route::Get | Route::Unknown | Route::Method(_) => Bytes::new(),
    };
    logged.collection = records::collection_of(&bytes);
    let Some(backend) = (api.backend)() else { return Err(Box::new(busy())) };
    let user = identity.user;
    let joined = ferrobase_log::spawn_blocking(move || work(&backend.database, &user, &bytes)).await;
    match joined {
        Ok(Ok(answer)) => Ok(json_answer(&answer)),
        Ok(Err(error)) => Ok(error.response()),
        Err(error) => {
            tracing::error!(target: "ferrobase::data_api", %error, "the work of a data API request stopped");
            Ok(ApiError::storage().response())
        }
    }
}

/// The key of the limit of a credential: its kind and the binding id (never the token text).
fn credential_of(identity: &Identity) -> String {
    match &identity.binding {
        Binding::Session(id) => format!("session:{id}"),
        Binding::ApiToken(id) => format!("token:{id}"),
    }
}

/// `429 rate_limited` with `Retry-After: 1` (ruling 21).
fn rate_limited() -> Response {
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
async fn read_body(api: &DataApi, headers: &axum::http::HeaderMap, body: &mut Option<Body>) -> Result<Bytes, Refusal> {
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
fn finish_unread(api: &DataApi, body: Option<Body>, response: Response) -> Response {
    match body {
        Some(body) if !axum::body::HttpBody::is_end_stream(&body) => {
            drain_later_with(BodyStream::new(body), api.clock.clone(), DRAIN);
            closing(response)
        }
        _ => response,
    }
}

fn json_answer(answer: &Value) -> Response {
    let mut response = Response::new(Body::from(answer.to_string()));
    response.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

/// The one log line of a request (ruling 23): the ids, the route, the collection, the status, the code and the time.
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
        status,
        code = code.unwrap_or(""),
        ms,
        "data_api"
    );
}

/// The code of an error answer, which `routes_http::error_answer` keeps on the answer (a code of the server).
fn error_code(response: &Response) -> Option<&str> {
    response.extensions().get::<AnswerCode>().map(|code| code.0.as_str())
}
