//! The HTTP layer of auth (spec 11): the router of `/api/auth`, the table of its routes, the error answer, the client
//! address and the checks of each request. The binary mounts [`api`] before the static site.
pub mod address;
pub mod error;
pub mod guard;

use std::sync::Arc;

use axum::{Router, http::Method, middleware, routing::any};
use ferrobase_sync::{server::Hub, time::Timer};

use crate::{AuthError, settings::AuthSettings, throttle::Throttle};

/// Who may call a route (spec 12, the column "Auth").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteAuth {
    /// No caller check.
    None,
    /// The access token of a session (and an API token where [`RouteInfo::api_token`] allows it).
    Bearer,
    /// A bearer, and a proof of the last [`AuthSettings::step_up_minutes`] (step-up, spec 19.3).
    Step,
    /// A pending-step token in the body (spec 19.1).
    Pending,
    /// A bearer of a manager (spec 6).
    Manager,
    /// A bearer of a superuser.
    Superuser,
    /// The refresh cookie or a refresh token in the body (R3; R4 also takes a bearer).
    Refresh,
}

/// What an API token may do on a route (spec 22).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiTokenUse {
    /// An API token is refused (`not_allowed`).
    No,
    /// An API token with the scope `read` passes.
    Read,
    /// An API token with the scope `admin` passes.
    Admin,
}

/// One route of spec 12. The tests read [`ROUTES`] to cover each route.
#[derive(Debug, Clone)]
pub struct RouteInfo {
    /// The route's number in spec 12, such as `"R12"`.
    pub id: &'static str,
    /// The method.
    pub method: Method,
    /// The path below `/api/auth`, with `{id}` for a path id.
    pub path: &'static str,
    /// Who may call it.
    pub auth: RouteAuth,
    /// Its class of spec 14.2 besides class G (G for none).
    pub limit: crate::throttle::LimitClass,
    /// True when an impersonation session may call it (R4, R6, R9).
    pub impersonation: bool,
    /// What an API token may do on it.
    pub api_token: ApiTokenUse,
}

/// The routes of spec 12 that the server has. Each route task adds its rows; the test route of `test-routes` is not
/// one of them.
pub static ROUTES: &[RouteInfo] = &[];

/// What the routes share.
#[derive(Clone)]
pub struct HttpState {
    /// The start-time settings.
    pub settings: Arc<AuthSettings>,
    /// The counters of spec 14.2.
    pub throttle: Arc<Throttle>,
    /// The clock and the waits.
    pub timer: Arc<dyn Timer>,
    /// The hub: its allowed origins are the list of spec 11.1, check 2.
    pub hub: Arc<Hub>,
}

/// The router of `/api/auth`, for [`api`] to nest. Each route runs behind [`guard::guard`]; a path that no route
/// takes is 404 `not_found`, as JSON.
pub fn router(state: HttpState) -> Router {
    router_with(state, Router::new())
}

/// [`router`] with more routes behind the same guard. Only the test helpers give more routes (the test route of the
/// feature `test-routes`), so that the router of the binary never has them, whatever the features of the build.
pub(crate) fn router_with(state: HttpState, extra: Router<HttpState>) -> Router {
    extra.fallback(not_found).layer(middleware::from_fn_with_state(state.clone(), guard::guard)).with_state(state)
}

/// `/api/auth` and each other path below `/api/`, which answers 404 `not_found` as JSON and not the page of the web app
/// (spec 11). Serve it with `into_make_service_with_connect_info::<SocketAddr>()`: the guard reads the peer address.
pub fn api(state: HttpState) -> Router {
    api_with(state, Router::new())
}

/// [`api`] with the more routes of [`router_with`].
pub(crate) fn api_with(state: HttpState, extra: Router<HttpState>) -> Router {
    Router::new()
        .nest("/api/auth", router_with(state, extra))
        .route("/api", any(not_found))
        .route("/api/", any(not_found))
        .route("/api/{*rest}", any(not_found))
}

async fn not_found() -> AuthError {
    AuthError::new("not_found", 404, "no route has this path")
}
