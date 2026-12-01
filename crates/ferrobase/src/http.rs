//! The HTTP side: the sync router at `/ws` and the static files of the web app for every other path.
use std::sync::Arc;

use axum::{
    Router,
    http::{HeaderMap, Method, Uri},
};
use ferrobase_sync::server::{Hub, router};

use crate::static_files::StaticSite;

/// The router: `/ws` for the sync protocol, and `site` for every other request.
pub fn app_router(hub: Arc<Hub>, site: Arc<StaticSite>) -> Router {
    router(hub).fallback(move |method: Method, uri: Uri, headers: HeaderMap| {
        let site = Arc::clone(&site);
        async move { site.respond(&method, uri.path(), &headers).await }
    })
}
