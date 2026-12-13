//! The HTTP layer of routes (plan 3b, Task 13): `/api/app` and `/api/app/{*path}` for each method, and the 404 JSON of
//! each other path below `/api/`.
//!
//! A request goes in this order: the pool of now, the match in the table of its generation, the bearer, the body, the
//! call, and the answer. The layer decides nothing about the data: the call runs the route function, and the rules see
//! the caller.
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::header::{
    ALLOW, AUTHORIZATION, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, COOKIE, RETRY_AFTER, SET_COOKIE, WWW_AUTHENTICATE,
    X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::Response;
use axum::routing::any;
use bytes::Bytes;
use ferrobase_js::{
    BodyEnd, CHUNK_BYTES, Pool, RouteBody, RouteIdentity, RouteLimits, RouteLookup, RouteRequest, RouteResponse, RouteResponseBody,
};
use futures_util::StreamExt;
use http_body_util::{BodyStream, StreamBody};
use hyper::body::Frame;
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// The path below which the routes of the app are.
const PREFIX: &str = "/api/app";

/// The chunks of a request body that wait for the route: the HTTP side reads ahead by at most this many.
const BODY_CHUNKS: usize = 4;

/// The start of the name of a cookie that a route must not set: the refresh cookie of 1c.
const RESERVED_COOKIE: &str = "__host-ferrobase";

/// Why a bearer gives no caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerRefusal {
    /// The code of the error body.
    pub code: &'static str,
    /// The HTTP status.
    pub status: u16,
    /// The message for the client.
    pub message: String,
}

/// Who the bearer of a route request is (ruling 8). Task 17 implements it on the `Authenticator` of 1c.
pub trait RouteCaller: Send + Sync {
    /// The caller of the bearer `token`.
    fn caller<'a>(&'a self, token: &'a str) -> Pin<Box<dyn Future<Output = Result<RouteIdentity, CallerRefusal>> + Send + 'a>>;
}

/// The caller of `serve` and `dev` before 1c: each bearer is refused (`invalid_token`, 401).
pub struct NoCallers;

impl RouteCaller for NoCallers {
    fn caller<'a>(&'a self, _token: &'a str) -> Pin<Box<dyn Future<Output = Result<RouteIdentity, CallerRefusal>> + Send + 'a>> {
        Box::pin(async { Err(CallerRefusal { code: "invalid_token", status: 401, message: "the token is not valid".to_string() }) })
    }
}

/// The limits of the HTTP side of routes.
#[derive(Debug, Clone)]
pub struct RouteSettings {
    /// The most bytes of the body of a route that is not a `stream` route (1 MiB).
    pub body_limit: u64,
    /// The most bytes of the body of a `stream` route (1 GiB).
    pub stream_limit: u64,
    /// The limits of the call and of the wait for a place.
    pub limits: RouteLimits,
}

impl RouteSettings {
    /// The defaults of the rulings 9 and 12: 1 MiB, 1 GiB, a wait of 5 s for a place, a call limit of `call`, and a call
    /// limit of 10 min for a `stream` route.
    #[must_use]
    pub fn standard(call: Duration) -> RouteSettings {
        RouteSettings {
            body_limit: 1024 * 1024,
            stream_limit: 1024 * 1024 * 1024,
            limits: RouteLimits { call, stream_call: Duration::from_secs(600), wait: Duration::from_secs(5) },
        }
    }
}

/// What the route router needs. `pool` gives the pool of now (`dev` changes it at a rebuild).
pub struct RouteService {
    /// The pool of now; `None` when no backend runs.
    pub pool: Box<dyn Fn() -> Option<Arc<Pool>> + Send + Sync>,
    /// Who the bearer is.
    pub caller: Arc<dyn RouteCaller>,
    /// The limits.
    pub settings: RouteSettings,
    /// The origin of `request.url`: `http://127.0.0.1:<port>` before 1c; the public URL after Task 17.
    pub origin: String,
}

/// The router of `/api/app` and `/api/app/{*path}` for each method, and the 404 JSON of each other path below `/api/`
/// (`/api`, `/api/`, `/api/{*rest}`), until 1c brings its own (P5).
pub fn router(service: Arc<RouteService>) -> Router {
    Router::new()
        .route("/api/app", any(handle))
        .route("/api/app/", any(handle))
        .route("/api/app/{*path}", any(handle))
        .route("/api", any(unknown))
        .route("/api/", any(unknown))
        .route("/api/{*rest}", any(unknown))
        .with_state(service)
        .layer(axum::middleware::map_response(finish))
}

/// The headers of each answer of this router (ruling 14).
async fn finish(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    if !headers.contains_key(CACHE_CONTROL) {
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

async fn unknown() -> Response {
    refuse(404, "not_found", "no such path")
}

/// An error answer with no field, reason or wait.
fn refuse(status: u16, code: &str, message: &str) -> Response {
    error_answer(status, &json!({ "code": code, "message": message }), None)
}

/// An error answer: `{"error": {...}}` with the JSON content type; `Retry-After` for a wait, `WWW-Authenticate` for a 401.
fn error_answer(status: u16, error: &Value, retry_after: Option<u64>) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut response = Response::new(Body::from(json!({ "error": error }).to_string()));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Some(seconds) = retry_after {
        headers.insert(RETRY_AFTER, HeaderValue::from(seconds));
    }
    if status == StatusCode::UNAUTHORIZED {
        headers.insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    response
}

static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

/// The `Authorization` header: nothing, a bearer token, or the refusal to answer.
fn bearer(headers: &HeaderMap) -> Result<Option<String>, Box<Response>> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let Some(value) = values.next() else { return Ok(None) };
    if values.next().is_some() {
        return Err(Box::new(refuse(400, "invalid_request", "send at most one Authorization header")));
    }
    let token = value
        .to_str()
        .ok()
        .and_then(|text| text.split_once(' '))
        .filter(|(scheme, token)| scheme.eq_ignore_ascii_case("bearer") && !token.is_empty() && !token.contains(' '))
        .map(|(_, token)| token.to_string());
    token.map(Some).ok_or_else(|| Box::new(refuse(401, "invalid_token", "the Authorization header is not `Bearer <token>`")))
}

/// True for a method that reads: a token needs the scope `read` for it, and `write` for each other.
fn reads(method: &Method) -> bool {
    method == Method::GET || method == Method::HEAD
}

/// The caller of a bearer: the refusal of the caller, or of its scopes (an API token needs `read` for `GET` and `HEAD`,
/// else `write`).
async fn caller_of(service: &RouteService, token: &str, method: &Method) -> Result<RouteIdentity, Box<Response>> {
    let identity =
        service.caller.caller(token).await.map_err(|refusal| Box::new(refuse(refusal.status, refusal.code, &refusal.message)))?;
    let allowed = identity.scopes.is_none_or(|scopes| if reads(method) { scopes.read } else { scopes.write });
    if allowed { Ok(identity) } else { Err(Box::new(refuse(403, "insufficient_scope", "the token has no scope for this method"))) }
}

/// The body of the request for the call, or the refusal: `None` for `GET`, `HEAD` and a request with no body.
fn request_body(
    service: &RouteService,
    method: &Method,
    headers: &HeaderMap,
    body: Body,
    stream: bool,
) -> Result<Option<RouteBody>, Box<Response>> {
    if reads(method) || axum::body::HttpBody::is_end_stream(&body) {
        return Ok(None);
    }
    let limit = if stream { service.settings.stream_limit } else { service.settings.body_limit };
    let declared = headers.get(CONTENT_LENGTH).and_then(|value| value.to_str().ok()).and_then(|text| text.parse::<u64>().ok());
    if declared.is_some_and(|length| length > limit) {
        return Err(Box::new(refuse(413, "too_large", "the body is larger than the limit of this route")));
    }
    let (sender, chunks) = mpsc::channel(BODY_CHUNKS);
    tokio::spawn(pump(body, sender, limit));
    Ok(Some(RouteBody { chunks, limit }))
}

/// Reads the frames of `body` into `sender` in chunks of at most `CHUNK_BYTES`. At `limit` bytes it sends
/// `BodyEnd::TooLarge` and stops; a client that goes away gives `BodyEnd::Cut`. A route that drops the receiver ends it.
async fn pump(body: Body, sender: mpsc::Sender<Result<Bytes, BodyEnd>>, limit: u64) {
    let mut frames = BodyStream::new(body);
    let mut read = 0_u64;
    while let Some(frame) = frames.next().await {
        let mut data = match frame {
            Ok(frame) => match frame.into_data() {
                Ok(data) => data,
                // A trailer is no part of the body.
                Err(_) => continue,
            },
            Err(_) => {
                let _ = sender.send(Err(BodyEnd::Cut)).await;
                return;
            }
        };
        while !data.is_empty() {
            let room = usize::try_from(limit.saturating_sub(read)).unwrap_or(usize::MAX);
            if room == 0 {
                let _ = sender.send(Err(BodyEnd::TooLarge)).await;
                return;
            }
            let chunk = data.split_to(data.len().min(CHUNK_BYTES).min(room));
            read += chunk.len() as u64;
            if sender.send(Ok(chunk)).await.is_err() {
                return;
            }
        }
    }
}

/// The request headers for the JS, in order: no `authorization` and no `cookie`.
fn forwarded(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| *name != AUTHORIZATION && *name != COOKIE)
        .map(|(name, value)| (name.as_str().to_string(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
        .collect()
}

async fn handle(State(service): State<Arc<RouteService>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let Some(pool) = (service.pool)() else { return refuse(404, "not_found", "no such route") };
    // The path of `uri` has no query: the query is the part after `?` and is never a part of a parameter.
    let path = parts.uri.path().strip_prefix(PREFIX).unwrap_or_default();
    let matched = match pool.find_route(parts.method.as_str(), path) {
        RouteLookup::Found(matched) => matched,
        RouteLookup::NotFound => return refuse(404, "not_found", "no such route"),
        RouteLookup::BadPath => return refuse(400, "invalid_request", "the path is not valid"),
        RouteLookup::MethodNotAllowed { allow } => {
            let mut response = refuse(405, "method_not_allowed", "this path has no route for this method");
            if let Ok(value) = HeaderValue::from_str(&allow.join(", ")) {
                response.headers_mut().insert(ALLOW, value);
            }
            return response;
        }
    };
    let caller = match bearer(&parts.headers) {
        Err(refusal) => return *refusal,
        Ok(None) if !matched.entry.public => return refuse(401, "invalid_token", "sign in to use this route"),
        Ok(None) => None,
        Ok(Some(token)) => match caller_of(&service, &token, &parts.method).await {
            Ok(identity) => Some(identity),
            Err(refusal) => return *refusal,
        },
    };
    let body = match request_body(&service, &parts.method, &parts.headers, body, matched.entry.stream) {
        Ok(body) => body,
        Err(refusal) => return *refusal,
    };
    let path_and_query = parts.uri.path_and_query().map_or(parts.uri.path(), |path| path.as_str());
    let route = RouteRequest {
        matched,
        method: parts.method.as_str().to_string(),
        url: format!("{}{path_and_query}", service.origin),
        headers: forwarded(&parts.headers),
        caller,
        body,
        request_id: format!("route-{}", NEXT_REQUEST.fetch_add(1, Ordering::Relaxed)),
    };
    let answer = pool.route(route, service.settings.limits).await;
    answer_of(answer, parts.method == Method::HEAD)
}

/// The HTTP answer of a route answer.
fn answer_of(answer: RouteResponse, head_only: bool) -> Response {
    match answer {
        RouteResponse::Error { status, code, message, field, reason, retry_after } => {
            let mut error = json!({ "code": code, "message": message });
            for (name, value) in [("field", field), ("reason", reason)] {
                if let Some(value) = value {
                    error[name] = Value::String(value);
                }
            }
            if let Some(seconds) = retry_after {
                error["retryAfter"] = json!(seconds);
            }
            error_answer(status, &error, retry_after)
        }
        RouteResponse::Head { status, headers, body } => head_answer(status, headers, body, head_only),
    }
}

/// The name and value of a header of the route, or `None` for a header that hyper refuses or that the route must not set.
fn header_of(name: &str, value: &str) -> Option<(HeaderName, HeaderValue)> {
    let parsed = HeaderName::from_bytes(name.as_bytes()).ok().zip(HeaderValue::from_str(value).ok());
    let Some((header, text)) = parsed else {
        tracing::warn!(header = name, "a route set a header that hyper refuses: it is dropped");
        return None;
    };
    if header == SET_COOKIE && reserved_cookie(value) {
        tracing::warn!(header = name, "a route set a cookie of the prefix of the auth cookies: it is dropped");
        return None;
    }
    Some((header, text))
}

/// True when the cookie of a `Set-Cookie` value has a name that starts with the prefix of the refresh cookie of 1c.
fn reserved_cookie(value: &str) -> bool {
    let name = value.split('=').next().unwrap_or_default().trim().to_ascii_lowercase();
    name.starts_with(RESERVED_COOKIE)
}

fn head_answer(status: u16, headers: Vec<(String, String)>, body: RouteResponseBody, head_only: bool) -> Response {
    let length = match &body {
        RouteResponseBody::Bytes(bytes) => Some(bytes.len()),
        RouteResponseBody::Empty => Some(0),
        RouteResponseBody::Stream(_) => None,
    };
    let body = match body {
        RouteResponseBody::Bytes(bytes) if !head_only => Body::from(bytes),
        RouteResponseBody::Stream(chunks) if !head_only => streamed(chunks),
        _ => Body::empty(),
    };
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let map = response.headers_mut();
    for (name, value) in &headers {
        if let Some((name, value)) = header_of(name, value) {
            map.append(name, value);
        }
    }
    // A HEAD answer has the length of the body that a GET would send, when the route knows it.
    if head_only && let Some(length) = length {
        map.insert(CONTENT_LENGTH, HeaderValue::from(length));
    }
    response
}

/// The body of an answer from the chunks that the route writes: each chunk goes out when it comes, and an `Err` chunk cuts
/// the answer (the client sees a body that was cut, never a clean end; fact F53).
fn streamed(mut chunks: mpsc::Receiver<Result<Bytes, io::Error>>) -> Body {
    let frames =
        futures_util::stream::poll_fn(move |context| chunks.poll_recv(context).map(|chunk| chunk.map(|chunk| chunk.map(Frame::data))));
    Body::new(StreamBody::new(frames))
}
