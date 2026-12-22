//! The HTTP routes of the package (spec 24): `POST /api/mailproto/reconcile` (spec 11.3, ruling 48), and the five
//! declared top-level paths, which answer `404 {"error": {"code": "mailproto_not_served"}}` until mail-8 adds the client
//! setup routes (ruling 62). The core gives the package only a request below a declared path, so each other path below
//! `/mail/` goes to the app.

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, post};
use ferrobase_packages::package_auth::BearerRefusal;
use serde_json::json;

use crate::DECL;
use crate::instance::MailInstance;
use crate::reconcile::{ReconcileCount, ReconcileReason, reconcile};

/// The routes of `inst`.
pub fn routes(inst: Arc<MailInstance>) -> Router {
    let mut router = Router::new().route("/api/mailproto/reconcile", post(reconcile_route));
    for path in DECL.top_level_paths {
        router = router.route(path, any(not_served));
        // A declared path whose last segment has a dot names one file, and core gives only that path to the package
        // (ruling 62); each other declared path also takes the paths below it.
        if !path.rsplit('/').next().is_some_and(|last| last.contains('.')) {
            router = router.route(&format!("{path}/{{*rest}}"), any(not_served));
        }
    }
    router.with_state(inst)
}

/// The answer of a declared top-level path until mail-8 serves it (ruling 62).
async fn not_served() -> Response {
    error(StatusCode::NOT_FOUND, "mailproto_not_served")
}

/// A JSON error answer.
fn error(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({ "error": { "code": code } }))).into_response()
}

/// `POST /api/mailproto/reconcile` (spec 11.3): the bearer is checked first (ruling 48), with the scope `write` of this
/// route; then the caller must be a manager (`auth.managerRoles`, enabled); the caller is read again before the run.
/// 200 with the count of the run; a member gets 403 `forbidden`; a refusal of the bearer gives its status and code.
async fn reconcile_route(State(inst): State<Arc<MailInstance>>, headers: HeaderMap) -> Response {
    let (Some(auth), Some(users)) = (inst.cx.auth(), inst.cx.users()) else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "mail_no_auth");
    };
    // The route writes, so the need of the bearer is the one of a write, whatever the method of the request was.
    let caller = match auth.verify_bearer(&headers, &Method::POST).await {
        Ok(caller) => caller,
        Err(refusal) => return refused(&refusal),
    };
    let managers = match users.admins().await {
        Ok(managers) => managers,
        Err(fault) => {
            tracing::warn!(event = "mail_reconcile_route_failed", code = fault.code, "the managers could not be read");
            return error(StatusCode::SERVICE_UNAVAILABLE, "server_busy");
        }
    };
    if !managers.iter().any(|manager| manager == caller.user().id.as_str()) {
        return error(StatusCode::FORBIDDEN, "forbidden");
    }
    if let Err(refusal) = caller.recheck().await {
        return refused(&refusal);
    }
    match reconcile(&inst, ReconcileReason::Route).await {
        Ok(count) => (StatusCode::OK, Json(count_body(count))).into_response(),
        // The instance stopped during the run (the package stops): a later request goes to the next start.
        Err(fault) if fault.code == "mail_reconcile_stopped" => error(StatusCode::SERVICE_UNAVAILABLE, fault.code),
        Err(fault) => {
            tracing::warn!(event = "mail_reconcile_failed", code = fault.code, "the reconcile of the route failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, fault.code)
        }
    }
}

/// The JSON of a count.
fn count_body(count: ReconcileCount) -> serde_json::Value {
    json!({
        "profiles": count.profiles,
        "mailboxes": count.mailboxes,
        "added": count.added,
        "removed": count.removed,
        "moved": count.moved,
        "counters": count.counters,
    })
}

/// The answer of a refusal of the bearer: its status and code, `WWW-Authenticate: Bearer` for a 401, `Retry-After` for a
/// wait.
fn refused(refusal: &BearerRefusal) -> Response {
    let status = StatusCode::from_u16(refusal.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut response = (status, Json(json!({ "error": { "code": refusal.code(), "message": refusal.message() } }))).into_response();
    if let Some(seconds) = refusal.retry_after() {
        response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(seconds));
    }
    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    response
}
