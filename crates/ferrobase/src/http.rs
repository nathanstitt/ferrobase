//! The HTTP side: the sync router at `/ws` and the built web files for every other path.
use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use axum::{
    Router,
    body::Body,
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use ferrobase_sync::server::{Hub, router};

pub fn app_router(hub: Arc<Hub>, web: PathBuf) -> Router {
    router(hub).fallback(move |uri: Uri| {
        let web = web.clone();
        async move { static_file(&web, uri).await }
    })
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        _ => "application/octet-stream",
    }
}

/// The file for a URL path: a path with no extension is a route of the SPA and gets `index.html`;
/// a path with an extension is a file or nothing. A path that is not made of plain names is nothing.
fn resolve(web: &Path, url_path: &str) -> Option<PathBuf> {
    let relative = Path::new(url_path.trim_start_matches('/'));
    if !relative.components().all(|c| matches!(c, Component::Normal(_))) && !relative.as_os_str().is_empty() {
        return None;
    }
    if relative.extension().is_none() {
        return Some(web.join("index.html"));
    }
    Some(web.join(relative))
}

async fn static_file(web: &Path, uri: Uri) -> Response {
    let Some(file) = resolve(web, uri.path()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(bytes) = tokio::fs::read(&file).await else {
        // One's client asks for per-route artifacts whose names hold the URL and a key made at run
        // time; an SPA build has none, and One's server answers them with small modules.
        if let Some(stub) = ferrobase_build::one_artifact_stub(uri.path()) {
            return ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], stub).into_response();
        }
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut response = Response::builder().header(header::CONTENT_TYPE, content_type(&file));
    if file.file_name().is_some_and(|n| n == "index.html") {
        // The page names the hashed asset files, so a cached copy would name files that are gone after a rebuild.
        response = response.header(header::CACHE_CONTROL, "no-store");
    }
    response.body(Body::from(bytes)).expect("the headers are valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_follows_the_serve_rules() {
        let web = Path::new("/w");
        assert_eq!(resolve(web, "/"), Some(web.join("index.html")));
        assert_eq!(resolve(web, "/some/route"), Some(web.join("index.html")));
        assert_eq!(resolve(web, "/assets/a.js"), Some(web.join("assets/a.js")));
        assert_eq!(resolve(web, "/../secret.txt"), None);
        assert_eq!(resolve(web, "/a/../b.js"), None);
        assert_eq!(resolve(web, "/.."), None);
    }

    #[tokio::test]
    async fn a_missing_one_route_artifact_gets_ones_stub_and_other_missing_assets_get_404() {
        let web = tempfile::tempdir().unwrap();
        let response = static_file(web.path(), Uri::from_static("/assets/notes_7_123_preload_css.js")).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "text/javascript; charset=utf-8");
        let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(&body[..], b"export default Promise.resolve()");
        let response = static_file(web.path(), Uri::from_static("/assets/route-gone-abc.js")).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
