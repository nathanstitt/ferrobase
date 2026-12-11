//! The HTTP side: the sync router at `/ws`, the API of auth below `/api/` (each other `/api/` path is 404 JSON), and
//! the static files of the web app for every other path.
use std::sync::Arc;

use axum::{
    Router,
    http::{HeaderMap, Method, Uri},
};
use ferrobase_auth::http::{HttpState, api};
use ferrobase_sync::server::{Hub, router};

use crate::static_files::StaticSite;

/// The router: `/ws` for the sync protocol, `/api/` for auth (before the static site), and `site` for every other
/// request. Serve it with `into_make_service_with_connect_info::<SocketAddr>()`: the auth guard reads the peer address.
pub fn app_router(hub: Arc<Hub>, auth: HttpState, site: Arc<StaticSite>) -> Router {
    router(hub).merge(api(auth)).fallback(move |method: Method, uri: Uri, headers: HeaderMap| {
        let site = Arc::clone(&site);
        async move { site.respond(&method, uri.path(), &headers).await }
    })
}
