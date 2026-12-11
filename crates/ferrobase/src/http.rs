//! The HTTP side: the sync router at `/ws`, the over-the-air updates below `/ota/v1`, and the static files of the web app
//! for every other path.
use std::sync::Arc;

use axum::{
    Router,
    http::{HeaderMap, Method, Uri},
};
use ferrobase_sync::server::{Hub, router};

use crate::ota::OtaService;
use crate::static_files::StaticSite;

/// The router: `/ws` for the sync protocol, `ota` (when the server serves updates: final review, S10) for `/ota/v1` and
/// each path below it (the raw path, with no percent-decoding: the prefix is reserved), and `site` for every other
/// request.
pub fn app_router(hub: Arc<Hub>, site: Arc<StaticSite>, ota: Option<Arc<OtaService>>) -> Router {
    router(hub).fallback(move |method: Method, uri: Uri, headers: HeaderMap| {
        let site = Arc::clone(&site);
        let ota = ota.clone();
        async move {
            match ota {
                Some(ota) if OtaService::handles(uri.path()) => ota.respond(&method, uri.path(), &headers).await,
                _ => site.respond(&method, uri.path(), &headers).await,
            }
        }
    })
}
