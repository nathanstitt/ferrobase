//! The routes `/api/fbtest/whoami` of the test package (plan mail-2, Task 1d): they give the request to
//! `PackageAuth::verify_bearer`, so that a test sees each answer of the handle on a real binary.

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use ferrobase_js::ScopeNeed;
use ferrobase_packages::package_auth::{BearerCaller, BearerRefusal};
use ferrobase_packages::rust_package::PackageContext;
use serde_json::{Value, json};
use tokio::sync::Mutex;

/// The context and the caller that `hold` keeps for `recheck`. It lives in the router of the package, not in the process.
struct Whoami {
    cx: Arc<PackageContext>,
    held: Mutex<Option<BearerCaller>>,
}

/// `GET|POST /api/fbtest/whoami`: 200 `{"user", "scopes"}` of the caller, or the refusal as `{"error": {"code"}}` with its
/// status. `POST /api/fbtest/whoami/hold`: the same, and the route keeps the caller. `POST /api/fbtest/whoami/recheck`:
/// `recheck()` of the kept caller, 200 `{"recheck": "ok"}` or the refusal; 409 when no caller is kept. Each route states
/// its need as a JS route of its method has it (fix H): `GET` reads; `POST` reads and writes, as its answer has data.
pub(crate) fn routes(cx: &Arc<PackageContext>) -> Router {
    let state = Arc::new(Whoami { cx: cx.clone(), held: Mutex::new(None) });
    Router::new()
        .route("/api/fbtest/whoami", get(whoami_read).post(whoami_write))
        .route("/api/fbtest/whoami/hold", post(hold))
        .route("/api/fbtest/whoami/recheck", post(recheck))
        .with_state(state)
}

async fn whoami_read(State(state): State<Arc<Whoami>>, headers: HeaderMap) -> Response {
    whoami(&state, &headers, ScopeNeed::Read).await
}

async fn whoami_write(State(state): State<Arc<Whoami>>, headers: HeaderMap) -> Response {
    whoami(&state, &headers, ScopeNeed::ReadWrite).await
}

async fn whoami(state: &Whoami, headers: &HeaderMap, needed: ScopeNeed) -> Response {
    match verify(state, headers, needed).await {
        Ok(caller) => (StatusCode::OK, Json(caller_body(&caller))).into_response(),
        Err(answer) => *answer,
    }
}

async fn hold(State(state): State<Arc<Whoami>>, headers: HeaderMap) -> Response {
    match verify(&state, &headers, ScopeNeed::ReadWrite).await {
        Ok(caller) => {
            let body = caller_body(&caller);
            *state.held.lock().await = Some(caller);
            (StatusCode::OK, Json(body)).into_response()
        }
        Err(answer) => *answer,
    }
}

async fn recheck(State(state): State<Arc<Whoami>>) -> Response {
    let held = state.held.lock().await.clone();
    let Some(caller) = held else {
        return (StatusCode::CONFLICT, Json(json!({ "error": { "code": "nothing_held" } }))).into_response();
    };
    match caller.recheck().await {
        Ok(()) => (StatusCode::OK, Json(json!({ "recheck": "ok" }))).into_response(),
        Err(refusal) => refused(&refusal),
    }
}

async fn verify(state: &Whoami, headers: &HeaderMap, needed: ScopeNeed) -> Result<BearerCaller, Box<Response>> {
    let Some(auth) = state.cx.auth() else {
        return Err(Box::new((StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": { "code": "no_auth" } }))).into_response()));
    };
    auth.verify_bearer(headers, needed).await.map_err(|refusal| Box::new(refused(&refusal)))
}

/// The user id and the scopes (`null` for a session).
fn caller_body(caller: &BearerCaller) -> Value {
    let scopes = caller.scopes().map(|scopes| json!({ "read": scopes.read, "write": scopes.write }));
    json!({ "user": caller.user().id.as_str(), "scopes": scopes })
}

/// The answer of a refusal: its status and code, `WWW-Authenticate: Bearer` for a 401, `Retry-After` for a wait.
fn refused(refusal: &BearerRefusal) -> Response {
    let status = StatusCode::from_u16(refusal.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut response = (status, Json(json!({ "error": { "code": refusal.code() } }))).into_response();
    if let Some(seconds) = refusal.retry_after() {
        response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(seconds));
    }
    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    response
}
