//! The HTTP side: the sync router at `/ws` and the static files of the web app for every other path.
use std::sync::Arc;

use axum::{
    Router,
    http::{HeaderMap, Method, Uri},
};
use ferrobase_sync::server::{Hub, router};

use crate::static_files::Site;

/// The router: `/ws` for the sync protocol, and the files of `site` that serve now for every other request.
pub fn app_router(hub: Arc<Hub>, site: Arc<Site>) -> Router {
    router(hub).fallback(move |method: Method, uri: Uri, headers: HeaderMap| {
        // The files of one build answer the whole request, also when a reload replaces them meanwhile.
        let files = site.current();
        async move { files.respond(&method, uri.path(), &headers).await }
    })
}
