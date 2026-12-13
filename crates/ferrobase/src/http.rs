//! The HTTP side: the sync router at `/ws`, the API of auth below `/api/` (each other `/api/` path is 404 JSON), the
//! over-the-air updates below `/ota/v1`, and the static files of the web app for every other path.
use std::sync::Arc;

use axum::{
    Router,
    http::{HeaderMap, Method, Uri},
};
use ferrobase_sync::server::{Hub, router};

use crate::ota::OtaService;
use crate::static_files::Site;

/// The router: `/ws` for the sync protocol, `api` below `/api/` (the router of [`ferrobase_auth::http::api`], before
/// the static site; it holds the one `/api/{*rest}` route that answers 404 JSON), `routes` for `/api/app`
/// (`routes_http`), `ota` (when the server serves updates: final review of 5c, S10) for `/ota/v1` and each path below
/// it (the raw path, with no percent-decoding: the prefix is reserved), and the files of `site` that serve now for every
/// other request. Serve it with `into_make_service_with_connect_info::<SocketAddr>()`: the auth guard and the throttle
/// of routes read the peer address.
pub fn app_router(hub: Arc<Hub>, api: Router, routes: Router, site: Arc<Site>, ota: Option<Arc<OtaService>>) -> Router {
    router(hub).merge(api).merge(routes).fallback(move |method: Method, uri: Uri, headers: HeaderMap| {
        // The files of one build answer the whole request, also when a reload replaces them meanwhile.
        let files = site.current();
        let ota = ota.clone();
        async move {
            match ota {
                Some(ota) if OtaService::handles(uri.path()) => ota.respond(&method, uri.path(), &headers).await,
                _ => files.respond(&method, uri.path(), &headers).await,
            }
        }
    })
}
