//! The routes of push devices (part 1e-7, ruling 6): `POST` and `GET /api/push/devices`, `DELETE
//! /api/push/devices/{id}`.
//!
//! A request goes in this order: the throttle of the caller source, the plain HTTP rule, the bearer and its caller with
//! the scopes of the route, the impersonation rule (a session of an actor reads only), the auth service, and then, for a
//! registration, the content type, the declared length and the body (read within 30 s on the clock). A device is only
//! ever read, written or removed for the user of the bearer: another user's id is `404`, as an unknown id is. No answer
//! holds a token.
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::HeaderValue;
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use axum::response::Response;
use axum::routing::{delete, post};
use ferrobase_auth::AuthError;
use ferrobase_auth::http::PlainHttpPeers;
use ferrobase_auth::http::guard::INSECURE_TRANSPORT;
use ferrobase_auth::push_devices::NewPushDevice;
use ferrobase_auth::service::Auth;
use ferrobase_data::{Clock, is_ulid};
use ferrobase_js::{RouteIdentity, ScopeNeed};
use serde::Serialize;
use serde_json::json;

use crate::files_http::{finish_unread, insecure_bearer, route_fault};
use crate::routes_http::{RouteCaller, bearer, before, busy, caller_with, closing, error_answer, refuse, refused, request_client};

/// The most bytes of the body of a registration.
pub const DEVICE_BODY_BYTES: usize = 4096;

/// The longest time to read the body of a registration, on the clock of the service.
const BODY_WAIT: Duration = Duration::from_secs(30);

/// The routes of push devices: the auth service of now, the caller source, the clock, the topic and the plain HTTP rule.
pub struct PushRoutes {
    /// The auth service of now (`None` while none runs).
    pub auth: Box<dyn Fn() -> Option<Arc<Auth>> + Send + Sync>,
    /// Who the bearer of a request is.
    pub caller: Arc<dyn RouteCaller>,
    /// The clock of the database: the time limit of a body.
    pub clock: Arc<dyn Clock>,
    /// `push.apns.topic`, the bundle that an iOS registration must have.
    pub apns_topic: Option<String>,
    /// The rule of plain HTTP.
    pub plain_http: PlainHttpPeers,
    /// The count of the request ids that a 500 gives and logs; start it at 1 (`AtomicU64::new(1)`).
    pub next_request: AtomicU64,
}

/// The push routes of `serve` and `test-server`: the caller of the route layer and the rule of plain HTTP of `serve`
/// (`serve_plain_http`), which the rest of the routes use too. One function, so that a test holds the wiring.
pub fn serve_router(auth: &Arc<Auth>, clock: Arc<dyn Clock>, apns_topic: Option<String>) -> Router {
    router(Arc::new(PushRoutes {
        auth: Box::new({
            let auth = auth.clone();
            move || Some(auth.clone())
        }),
        caller: Arc::new(crate::routes_http::AuthRouteCaller::of(auth)),
        clock,
        apns_topic,
        plain_http: crate::http::serve_plain_http(auth),
        next_request: AtomicU64::new(1),
    }))
}

/// `POST` and `GET /api/push/devices`, `DELETE /api/push/devices/{id}` (ruling 6).
pub fn router(routes: Arc<PushRoutes>) -> Router {
    Router::new()
        .route("/api/push/devices", post(register).get(list))
        .route("/api/push/devices/{id}", delete(remove))
        .with_state(routes)
        .layer(axum::middleware::map_response(crate::routes_http::finish))
}

/// What a request has when the checks that every route shares have passed.
struct Admitted {
    identity: RouteIdentity,
    auth: Arc<Auth>,
    /// The bearer of the request: [`session_of`] reads the id of an API token from it.
    token: String,
}

/// The id that a device of this caller is bound to: the session, or the API token.
async fn session_of(identity: &RouteIdentity, auth: &Arc<Auth>, token: &str) -> Result<String, AuthError> {
    if let Some(session) = &identity.session {
        return Ok(session.clone());
    }
    Ok(auth.bearer(Some(token)).await?.session)
}

/// The checks of each route, in the order of the module comment. `needed` is the scopes that an API token needs (fix H
/// ruling R6): register answers the stored row (`read` and `write`), list answers rows (`read`), remove answers no data
/// (`write`). A route whose need has `write` changes devices, so an impersonation session cannot call it. A package
/// session can call no route of this router.
async fn admit(
    routes: &PushRoutes,
    parts: &axum::http::request::Parts,
    peer: IpAddr,
    needed: ScopeNeed,
    sign_in: &str,
) -> Result<Admitted, Box<Response>> {
    let headers = &parts.headers;
    if let Err(refusal) = routes.caller.admit(request_client(routes.caller.as_ref(), headers, peer)) {
        return Err(Box::new(refused(&refusal)));
    }
    if insecure_bearer(&routes.plain_http, parts, peer) {
        return Err(Box::new(refuse(403, "insecure_transport", INSECURE_TRANSPORT)));
    }
    let Some(token) = bearer(headers)? else { return Err(Box::new(refuse(401, "invalid_token", sign_in))) };
    let identity = caller_with(routes.caller.as_ref(), &token, needed).await?;
    // The phone of the actor of an impersonation session must never take the pushes of the target (ruling 6).
    if needed.writes() && identity.mark.is_some() {
        return Err(Box::new(refuse(403, "not_allowed", "an impersonation session cannot change push devices")));
    }
    // A demo user of a package is shared by its visitors: a device of one visitor would take the pushes of each other
    // visitor, and a list would show their devices. So each device route refuses a package session, reads included
    // (the package-sessions rulings of 2026-12-23).
    if identity.user.session.kind == ferrobase_data::SessionKindValue::Package {
        return Err(Box::new(refuse(403, "not_allowed", "a package session cannot use push devices")));
    }
    let Some(auth) = (routes.auth)() else { return Err(Box::new(busy())) };
    Ok(Admitted { identity, auth, token })
}

/// The answer for an error of auth: its status and code (a message that holds no value of the request).
fn auth_error(routes: &PushRoutes, error: &AuthError) -> Response {
    // A fault of the server keeps its cause in the log, with the id of the answer.
    if error.status == 500 {
        let cause = format!("{}: {}", error.code, error.cause.as_deref().unwrap_or("no cause"));
        return fault(routes, &cause);
    }
    let mut body = json!({ "code": error.code, "message": error.message });
    if let (Some(seconds), Some(object)) = (error.retry_after, body.as_object_mut()) {
        object.insert("retryAfter".to_string(), json!(seconds));
    }
    error_answer(error.status, &body, error.retry_after)
}

fn json_answer(value: &impl Serialize) -> Response {
    let text = serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string());
    let mut response = Response::new(Body::from(text));
    response.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

/// The fault of a blocking task that did not give an answer: a panic or a cancel.
fn task_fault(routes: &PushRoutes) -> Response {
    fault(routes, "the task panicked or was cancelled")
}

/// `500 server_error` for the route: the answer has a request id, and the one log line has the id and `cause`.
fn fault(routes: &PushRoutes, cause: &str) -> Response {
    let request = format!("push-{}", routes.next_request.fetch_add(1, Ordering::Relaxed));
    route_fault(request, "push", "a push device request failed", "the server could not read or write the push devices", cause)
}

async fn register(State(routes): State<Arc<PushRoutes>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let mut body = Some(body);
    let response = register_answer(&routes, &parts, peer.ip(), &mut body).await;
    finish_unread(&routes.clock, body, response)
}

async fn register_answer(routes: &PushRoutes, parts: &axum::http::request::Parts, peer: IpAddr, body: &mut Option<Body>) -> Response {
    let admitted = match admit(routes, parts, peer, ScopeNeed::ReadWrite, "sign in to register a push device").await {
        Ok(admitted) => admitted,
        Err(refusal) => return *refusal,
    };
    let headers = &parts.headers;
    let json_type = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|text| text.split(';').next().is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json")));
    if !json_type {
        return refuse(400, "invalid_request", "the content type must be application/json");
    }
    let declared = headers.get(CONTENT_LENGTH).and_then(|value| value.to_str().ok()).and_then(|text| text.parse::<u64>().ok());
    if declared.is_some_and(|length| length > DEVICE_BODY_BYTES as u64) {
        return refuse(400, "invalid_request", "the request body is too large");
    }
    let Some(body) = body.take() else { return refuse(400, "invalid_request", "the request has no body") };
    // A client that stops sending holds a connection: the read has a limit on the clock.
    let bytes = match before(routes.clock.as_ref(), BODY_WAIT, axum::body::to_bytes(body, DEVICE_BODY_BYTES)).await {
        None => return closing(refuse(408, "request_timeout", "the body did not arrive in time")),
        Some(Err(_)) => return closing(refuse(400, "invalid_request", "the request body is too large or cannot be read")),
        Some(Ok(bytes)) => bytes,
    };
    let Ok(device) = serde_json::from_slice::<NewPushDevice>(&bytes) else {
        return refuse(400, "invalid_request", "the body must be {platform, token, bundle, environment}");
    };
    let Admitted { identity, auth, token } = admitted;
    let user = identity.user.id.to_string();
    let session = match session_of(&identity, &auth, &token).await {
        Ok(session) => session,
        Err(error) => return auth_error(routes, &error),
    };
    let topic = routes.apns_topic.clone();
    let made = ferrobase_log::spawn_blocking(move || auth.push_device_register(&user, &session, device, topic.as_deref())).await;
    match made {
        Ok(Ok(view)) => json_answer(&json!({ "device": view })),
        Ok(Err(error)) => auth_error(routes, &error),
        Err(_) => task_fault(routes),
    }
}

async fn list(State(routes): State<Arc<PushRoutes>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let response = list_answer(&routes, &parts, peer.ip()).await;
    finish_unread(&routes.clock, Some(body), response)
}

async fn list_answer(routes: &PushRoutes, parts: &axum::http::request::Parts, peer: IpAddr) -> Response {
    let admitted = match admit(routes, parts, peer, ScopeNeed::Read, "sign in to list push devices").await {
        Ok(admitted) => admitted,
        Err(refusal) => return *refusal,
    };
    let Admitted { identity, auth, .. } = admitted;
    let user = identity.user.id.to_string();
    match ferrobase_log::spawn_blocking(move || auth.push_devices(&user)).await {
        Ok(Ok(devices)) => json_answer(&json!({ "devices": devices })),
        Ok(Err(error)) => auth_error(routes, &error),
        Err(_) => task_fault(routes),
    }
}

async fn remove(
    State(routes): State<Arc<PushRoutes>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let response = remove_answer(&routes, &parts, peer.ip(), &id).await;
    finish_unread(&routes.clock, Some(body), response)
}

/// The one answer for an id that is no id, an id that no row has, and the id of another user's row.
fn no_such_device() -> Response {
    refuse(404, "not_found", "no such push device")
}

async fn remove_answer(routes: &PushRoutes, parts: &axum::http::request::Parts, peer: IpAddr, id: &str) -> Response {
    let admitted = match admit(routes, parts, peer, ScopeNeed::Write, "sign in to remove a push device").await {
        Ok(admitted) => admitted,
        Err(refusal) => return *refusal,
    };
    if !is_ulid(id) {
        return no_such_device();
    }
    let Admitted { identity, auth, .. } = admitted;
    let (user, id) = (identity.user.id.to_string(), id.to_string());
    match ferrobase_log::spawn_blocking(move || auth.push_device_remove(Some(&user), &id)).await {
        Ok(Ok(true)) => {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = axum::http::StatusCode::NO_CONTENT;
            response
        }
        Ok(Ok(false)) => no_such_device(),
        Ok(Err(error)) => auth_error(routes, &error),
        Err(_) => task_fault(routes),
    }
}
