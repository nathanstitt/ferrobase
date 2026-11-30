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
}
