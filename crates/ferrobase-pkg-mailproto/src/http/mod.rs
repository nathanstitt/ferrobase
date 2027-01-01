//! The HTTP routes of the package (spec 24): `POST /api/mailproto/reconcile` (spec 11.3, ruling 48); the part, raw and
//! HTML reads of a message (spec 10.3, 10.5); the permanent delete of a message and the empty of Trash and Junk (lane
//! mail-gaps, G206: `DELETE /api/mailproto/messages/{id}`, `POST /api/mailproto/mailboxes/{id}/empty`); the import of a
//! raw message (G205: `POST /api/mailproto/mailboxes/{id}/import`, [`import`]); and the five declared top-level paths, which answer
//! `404 {"error": {"code": "mailproto_not_served"}}` until mail-8 adds the client setup routes (ruling 62). The core gives
//! the package only a request below a declared path, so each other path below `/mail/` goes to the app.

pub(crate) mod decode;
pub mod html;
pub mod import;
pub mod parts;
#[cfg(feature = "test-support")]
mod test_routes;
mod writes;

pub use writes::{EMPTY_BODY_BYTES, EMPTY_PAGE};

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::map_response;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, post};
use ferrobase_js::ScopeNeed;
use ferrobase_packages::package_auth::BearerRefusal;
use serde_json::json;

use crate::DECL;
use crate::instance::MailInstance;
use crate::reconcile::{ReconcileCount, ReconcileReason, reconcile};

/// The routes of `inst`.
pub fn routes(inst: Arc<MailInstance>) -> Router {
    let mut router = Router::new()
        .route("/api/mailproto/reconcile", post(reconcile_route))
        // The layer also covers each answer that the router makes before the handler (a 405, a path that does not
        // decode): each answer of these routes has the CSP and `nosniff` (security T10).
        .route("/api/mailproto/messages/{id}/parts/{part}", get(parts::part_route).layer(map_response(sandbox_headers)))
        .route("/api/mailproto/messages/{id}/raw", get(parts::raw_route).layer(map_response(sandbox_headers)))
        .route("/api/mailproto/messages/{id}/html", get(html::html_route).layer(map_response(html_headers)))
        .route("/api/mailproto/messages/{id}", delete(writes::delete_route))
        .route("/api/mailproto/mailboxes/{id}/empty", post(writes::empty_route))
        .route("/api/mailproto/mailboxes/{id}/import", post(import::import_route));
    for path in DECL.top_level_paths {
        router = router.route(path, any(not_served));
        // Core gives only the path itself of an exact path to the package (ruling 62); each other declared path also
        // takes the paths below it.
        if !DECL.exact_paths.contains(path) {
            router = router.route(&format!("{path}/{{*rest}}"), any(not_served));
        }
    }
    // The test routes (feature `test-support`; a release build has none): loopback peers only (security T13).
    #[cfg(feature = "test-support")]
    let router = router.merge(test_routes::routes());
    router.with_state(inst)
}

/// The headers of a part or raw answer: the sandbox CSP and `nosniff`.
async fn sandbox_headers(answer: Response) -> Response {
    parts::secure(answer, parts::SANDBOX_CSP)
}

/// The headers of an HTML answer: the CSP of spec 10.5 and `nosniff`.
async fn html_headers(answer: Response) -> Response {
    parts::secure(answer, html::HTML_CSP)
}

/// The answer of a declared top-level path until mail-8 serves it (ruling 62).
async fn not_served() -> Response {
    error(StatusCode::NOT_FOUND, "mailproto_not_served")
}

/// A JSON error answer.
fn error(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({ "error": { "code": code } }))).into_response()
}

/// `POST /api/mailproto/reconcile` (spec 11.3): the bearer is checked first (ruling 48), with the scopes `read` and
/// `write` of this route; then the caller must be a manager (`auth.managerRoles`, enabled); the caller is read again before the run.
/// 200 with the count of the run; a member gets 403 `forbidden`; a refusal of the bearer gives its status and code.
async fn reconcile_route(State(inst): State<Arc<MailInstance>>, headers: HeaderMap) -> Response {
    let (Some(auth), Some(users)) = (inst.cx.auth(), inst.cx.users()) else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "mail_no_auth");
    };
    // The route writes and its answer carries data (the count), so the token needs `read` and `write` (fix H): the need
    // of a JS route of a method other than GET and HEAD.
    let caller = match auth.verify_bearer(&headers, ScopeNeed::ReadWrite).await {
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
pub(crate) fn refused(refusal: &BearerRefusal) -> Response {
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

/// A step of the HTML read that a test can wait on (`HttpProbe::set_html_hook`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HtmlStep {
    /// The row has no cache of this sanitizer version; the read goes to the gate of the message next.
    Miss,
    /// The read holds the gate and builds the cache (on the blocking thread, before the parse).
    Build,
}

/// The hook of [`HttpProbe::set_html_hook`].
#[cfg(feature = "test-support")]
pub type HtmlHook = Arc<dyn Fn(HtmlStep) + Send + Sync>;

/// What the routes of one instance did with the files service (feature `test-support`): the range of each open, the
/// number of blob streams dropped, and the hook of the HTML steps. One for each instance.
#[cfg(feature = "test-support")]
pub struct HttpProbe {
    opens: std::sync::Mutex<Vec<Option<[u64; 2]>>>,
    drops: tokio::sync::watch::Sender<usize>,
    hook: std::sync::Mutex<Option<HtmlHook>>,
}

#[cfg(feature = "test-support")]
impl Default for HttpProbe {
    fn default() -> HttpProbe {
        HttpProbe { opens: std::sync::Mutex::default(), drops: tokio::sync::watch::channel(0).0, hook: std::sync::Mutex::default() }
    }
}

#[cfg(feature = "test-support")]
impl std::fmt::Debug for HttpProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpProbe").finish_non_exhaustive()
    }
}

#[cfg(feature = "test-support")]
impl HttpProbe {
    /// The range (`[start, length]`) of each open of a blob, in order; `None` for a whole blob.
    #[must_use]
    pub fn opens(&self) -> Vec<Option<[u64; 2]>> {
        self.opens.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// The number of blob streams dropped; a test waits on a change.
    #[must_use]
    pub fn drops(&self) -> tokio::sync::watch::Receiver<usize> {
        self.drops.subscribe()
    }

    /// Sets the hook that gets each [`HtmlStep`].
    pub fn set_html_hook(&self, hook: HtmlHook) {
        *self.hook.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
    }

    pub(crate) fn opened(&self, range: Option<[u64; 2]>) {
        self.opens.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(range);
    }

    pub(crate) fn dropped(&self) {
        self.drops.send_modify(|drops| *drops = drops.saturating_add(1));
    }

    pub(crate) fn step(&self, step: HtmlStep) {
        let hook = self.hook.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if let Some(hook) = hook {
            hook(step);
        }
    }
}
