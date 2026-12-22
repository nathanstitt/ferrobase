//! The fixed answers of the front (plan 9-2, rulings 12 and 13; checklist 14).
use std::time::Duration;

use axum::{body::Body, response::Response};
use ferrobase_shard_protocol::{ErrorAnswer, ErrorBody};
use hyper::{
    StatusCode,
    header::{CACHE_CONTROL, CONNECTION, CONTENT_TYPE, HeaderValue, LOCATION, RETRY_AFTER},
};

/// The one page of each unknown, suspended, archived, purging, reserved and hidden slug (ruling 13): the same bytes,
/// status and headers for each, with no reason.
pub const NOT_FOUND_PAGE: &[u8] = b"<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><title>Not found</title></head>\
<body><h1>Not found</h1><p>No site has this address.</p></body></html>\n";

/// The page of a browser request that waits more than 3 s for the open of its org (ruling 12).
pub const STARTING_PAGE: &[u8] = b"<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><title>Starting</title></head>\
<body><h1>Starting</h1><p>This site is starting. This page loads again in a moment.</p></body></html>\n";

/// The page of the base domain itself when `router.apexRedirect` is not set (ruling 13).
pub const APEX_PAGE: &[u8] = b"<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><title>Ferrobase</title></head>\
<body><h1>Ferrobase</h1><p>Each site has its own address below this domain.</p></body></html>\n";

/// The `Retry-After` of a starting page and of each 503 of the front (ruling 12).
pub const RETRY_SECONDS: u64 = 2;

/// An answer with `status`, a body of `bytes`, and the content type `kind`; no cache.
fn fixed(status: StatusCode, kind: &'static str, bytes: impl Into<Body>) -> Response {
    let mut response = Response::new(bytes.into());
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(kind));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// An error answer with `status` and the JSON of `code`.
fn error(status: StatusCode, code: &str, message: &str) -> Response {
    let answer = ErrorAnswer { error: ErrorBody { code: code.to_string(), message: message.to_string() } };
    fixed(status, "application/json", serde_json::to_vec(&answer).unwrap_or_default())
}

/// The one 404 (ruling 13).
#[must_use]
pub fn not_found() -> Response {
    fixed(StatusCode::NOT_FOUND, "text/html; charset=utf-8", NOT_FOUND_PAGE)
}

/// The starting page: 503 with `Retry-After: 2` and `Refresh: 2` (ruling 12).
#[must_use]
pub fn starting() -> Response {
    let mut response = fixed(StatusCode::SERVICE_UNAVAILABLE, "text/html; charset=utf-8", STARTING_PAGE);
    response.headers_mut().insert(RETRY_AFTER, HeaderValue::from(RETRY_SECONDS));
    response.headers_mut().insert("refresh", HeaderValue::from(RETRY_SECONDS));
    response
}

/// 503 `unavailable` with a `Retry-After` of `after`, at least 1 s (rulings 11, 12, 14).
#[must_use]
pub fn unavailable(after: Duration) -> Response {
    let seconds = after.as_secs().saturating_add(u64::from(after.subsec_nanos() > 0)).max(1);
    let mut response = error(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "the site cannot answer now; try again soon");
    response.headers_mut().insert(RETRY_AFTER, HeaderValue::from(seconds));
    response
}

/// 403 `insecure_transport`: a peer that is not loopback and not a trusted proxy (ruling 13). The connection closes.
#[must_use]
pub fn insecure_transport() -> Response {
    closing(error(StatusCode::FORBIDDEN, "insecure_transport", "plain HTTP is served only to loopback and the trusted proxies"))
}

/// 400 `bad_request` (rulings 14): a bad, double or missing host, or a request that can be read two ways. The
/// connection closes.
#[must_use]
pub fn bad_request() -> Response {
    closing(error(StatusCode::BAD_REQUEST, "bad_request", "the request is not valid"))
}

/// 405 `method_not_allowed`: `CONNECT`, which the front never tunnels. The connection closes.
#[must_use]
pub fn method_not_allowed() -> Response {
    let mut response = closing(error(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed", "this method is not allowed"));
    response.headers_mut().insert(hyper::header::ALLOW, HeaderValue::from_static("GET, HEAD, POST, PUT, PATCH, DELETE, OPTIONS"));
    response
}

/// 421 `unknown_host`: a host outside the base domain (ruling 13).
#[must_use]
pub fn unknown_host() -> Response {
    error(StatusCode::MISDIRECTED_REQUEST, "unknown_host", "this server does not serve this host")
}

/// 429 `too_many_connections`: a client of a trusted proxy with too many requests and sockets (checklist 26).
#[must_use]
pub fn too_many_connections() -> Response {
    let mut response = error(StatusCode::TOO_MANY_REQUESTS, "too_many_connections", "too many connections from one address");
    response.headers_mut().insert(RETRY_AFTER, HeaderValue::from(RETRY_SECONDS));
    response
}

/// 502 `bad_gateway`: the shard did not answer.
#[must_use]
pub fn bad_gateway() -> Response {
    error(StatusCode::BAD_GATEWAY, "bad_gateway", "the site did not answer")
}

/// A redirect with `status` to `location`, with no body. `None` when `location` is not a header value.
#[must_use]
pub fn redirect(status: StatusCode, location: &str) -> Option<Response> {
    let value = HeaderValue::from_str(location).ok()?;
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    response.headers_mut().insert(LOCATION, value);
    Some(response)
}

/// The page of the base domain itself.
#[must_use]
pub fn apex() -> Response {
    fixed(StatusCode::OK, "text/html; charset=utf-8", APEX_PAGE)
}

/// `response` with `Connection: close`.
fn closing(mut response: Response) -> Response {
    response.headers_mut().insert(CONNECTION, HeaderValue::from_static("close"));
    response
}
