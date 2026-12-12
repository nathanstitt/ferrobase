//! The static files of the web app. The server holds an index of exactly the files that `files` of the build
//! manifest lists; a request path is looked up in the index and is never joined to a directory, so no path can
//! reach a file that `files` does not list. `build.json` itself is not listed, and neither is the server bundle
//! (`server/index.js` and its map are in `server.files`), so a client never gets server code.
//!
//! Files are held in memory when their total size is at most [`MEMORY_LIMIT`]: serving then does not
//! depend on the directory after the start. Above the limit, each request reads the file and checks its
//! size and SHA-256 against the manifest before it sends one byte.
//!
//! No `Range` support: a request with a `Range` header gets the whole file with 200, and no response has
//! `Accept-Ranges`. No compression: the responses are the raw files.
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use ferrobase_build::BuildManifest;
use sha2::{Digest, Sha256};

/// The total size of the manifest's files up to which they are held in memory: 64 MiB.
pub const MEMORY_LIMIT: u64 = 64 * 1024 * 1024;

const IMMUTABLE: &str = "public, max-age=31536000, immutable";
const NO_CACHE: &str = "no-cache";

/// Why the files could not be loaded at start.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LoadError {
    /// A listed file cannot be read.
    #[error("cannot read {file}: {source}")]
    Read {
        /// The file, relative to the directory.
        file: String,
        /// The cause.
        source: std::io::Error,
    },
    /// A listed file changed between the check of the manifest and the read.
    #[error("{file} changed while the server started: it does not match build.json")]
    Changed {
        /// The file, relative to the directory.
        file: String,
    },
}

/// The content type of a file name, from a fixed table by extension. Text types have `charset=utf-8`.
#[must_use]
pub fn content_type(path: &str) -> &'static str {
    let name = path.rsplit('/').next().unwrap_or(path);
    let Some((_, extension)) = name.rsplit_once('.') else {
        return "application/octet-stream";
    };
    match extension.to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "webmanifest" => "application/manifest+json; charset=utf-8",
        "svg" => "image/svg+xml; charset=utf-8",
        "txt" => "text/plain; charset=utf-8",
        "xml" => "application/xml; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "eot" => "application/vnd.ms-fontobject",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "pdf" => "application/pdf",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

enum Content {
    Memory(Bytes),
    Disk(PathBuf),
}

struct Entry {
    content: Content,
    bytes: u64,
    sha256: String,
    etag: HeaderValue,
    content_type: &'static str,
    cache_control: &'static str,
}

/// The web files that `serve` serves now. A reload on `SIGHUP` replaces them in the last step of the swap of the
/// server code (spec 7.6); a request takes the files of one build for its whole answer.
pub struct Site {
    current: std::sync::RwLock<std::sync::Arc<StaticSite>>,
}

impl Site {
    /// The site of the files `site`.
    #[must_use]
    pub fn new(site: std::sync::Arc<StaticSite>) -> Site {
        Site { current: std::sync::RwLock::new(site) }
    }

    /// The files that serve now.
    #[must_use]
    pub fn current(&self) -> std::sync::Arc<StaticSite> {
        self.current.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Serves `site` from now on.
    pub fn replace(&self, site: std::sync::Arc<StaticSite>) {
        *self.current.write().unwrap_or_else(std::sync::PoisonError::into_inner) = site;
    }
}

/// The files of one build, by their manifest path, ready to serve.
pub struct StaticSite {
    entries: HashMap<String, Entry>,
    /// The directory of a reload build that this site owns: its drop deletes it (`own_dir`).
    owned_dir: Mutex<Option<PathBuf>>,
}

impl Drop for StaticSite {
    /// Deletes the directory that the site owns. The last holder of the site drops it: after a reload replaced it, the
    /// last request that served from it. A failure is a `warn` event.
    fn drop(&mut self) {
        let Some(dir) = self.owned_dir.get_mut().unwrap_or_else(PoisonError::into_inner).take() else { return };
        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(dir = %dir.display(), error = %error, "the directory of an old reload build was not deleted");
        }
    }
}

impl StaticSite {
    /// Loads the files that `manifest` lists from `dir`. The manifest must have been verified with
    /// `ferrobase_build::read_manifest`; the files that are held in memory are checked again here, so
    /// that a change between the check and the read cannot reach a client.
    ///
    /// # Errors
    ///
    /// A file that cannot be read, or that no longer matches the manifest.
    pub fn load(dir: &Path, manifest: &BuildManifest) -> Result<Self, LoadError> {
        Self::load_with_limit(dir, manifest, MEMORY_LIMIT)
    }

    fn load_with_limit(dir: &Path, manifest: &BuildManifest, limit: u64) -> Result<Self, LoadError> {
        let total: u64 = manifest.files.values().map(|f| f.bytes).sum();
        let in_memory = total <= limit;
        let mut entries = HashMap::with_capacity(manifest.files.len());
        for (path, file) in &manifest.files {
            let disk_path = path.split('/').fold(dir.to_path_buf(), |p, part| p.join(part));
            let content = if in_memory {
                let bytes = std::fs::read(&disk_path).map_err(|source| LoadError::Read { file: path.clone(), source })?;
                if bytes.len() as u64 != file.bytes || hex_sha256(&bytes) != file.sha256 {
                    return Err(LoadError::Changed { file: path.clone() });
                }
                Content::Memory(Bytes::from(bytes))
            } else {
                Content::Disk(disk_path)
            };
            let etag = HeaderValue::from_str(&format!("\"{}\"", file.sha256)).map_err(|_| LoadError::Changed { file: path.clone() })?;
            let cache_control = if path.starts_with("assets/") { IMMUTABLE } else { NO_CACHE };
            entries.insert(
                path.clone(),
                Entry { content, bytes: file.bytes, sha256: file.sha256.clone(), etag, content_type: content_type(path), cache_control },
            );
        }
        Ok(Self { entries, owned_dir: Mutex::new(None) })
    }

    /// A site with no file.
    #[cfg(test)]
    pub(crate) fn empty() -> StaticSite {
        StaticSite { entries: HashMap::new(), owned_dir: Mutex::new(None) }
    }

    /// Makes the site the owner of the directory `dir` of its build: the drop of the site (the last request that holds
    /// it, after a reload replaced it) deletes the directory (review 7 of 3a, item 4).
    pub(crate) fn own_dir(&self, dir: PathBuf) {
        *self.owned_dir.lock().unwrap_or_else(PoisonError::into_inner) = Some(dir);
    }

    /// The number of files.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The answer to a request that no other route took. Only GET and HEAD are answered.
    pub async fn respond(&self, method: &Method, url_path: &str, headers: &HeaderMap) -> Response {
        if method != Method::GET && method != Method::HEAD {
            return (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET, HEAD"), (header::X_CONTENT_TYPE_OPTIONS, "nosniff")])
                .into_response();
        }
        let head = method == Method::HEAD;
        let Some(key) = lookup_key(url_path) else {
            return not_found();
        };
        if let Some(entry) = self.entries.get(&key) {
            return send(entry, headers, head).await;
        }
        if let Some(stub) = ferrobase_build::one_artifact_stub(url_path) {
            return stub_response(stub, head);
        }
        if is_page_request(&key, headers)
            && let Some(index) = self.entries.get("index.html")
        {
            return send(index, headers, head).await;
        }
        not_found()
    }
}

async fn send(entry: &Entry, headers: &HeaderMap, head: bool) -> Response {
    let builder = Response::builder()
        .header(header::CONTENT_TYPE, entry.content_type)
        .header(header::CACHE_CONTROL, entry.cache_control)
        .header(header::ETAG, &entry.etag)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    let built = if matches_etag(headers, &entry.etag) {
        builder.status(StatusCode::NOT_MODIFIED).body(Body::empty())
    } else {
        let bytes = match &entry.content {
            Content::Memory(bytes) => bytes.clone(),
            Content::Disk(path) => match read_checked(path, entry).await {
                Ok(bytes) => bytes,
                Err(reason) => {
                    // The path is a file name of the build's manifest, and the reason can quote it.
                    tracing::error!(
                        path = %crate::build_command::printable(&path.display().to_string()),
                        reason = %crate::build_command::printable(&reason),
                        "a file of the build changed after the start"
                    );
                    return server_error();
                }
            },
        };
        let builder = builder.header(header::CONTENT_LENGTH, bytes.len());
        builder.body(if head { Body::empty() } else { Body::from(bytes) })
    };
    built.unwrap_or_else(|_| server_error())
}

/// Reads a file of the disk mode and checks its size and hash against the manifest.
async fn read_checked(path: &Path, entry: &Entry) -> Result<Bytes, String> {
    let bytes = tokio::fs::read(path).await.map_err(|e| e.to_string())?;
    if bytes.len() as u64 != entry.bytes || hex_sha256(&bytes) != entry.sha256 {
        return Err("the size or the SHA-256 differs from build.json".into());
    }
    Ok(Bytes::from(bytes))
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// A 500 for a file that changed after the start. Every static response has `nosniff`.
pub(crate) fn server_error() -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, [(header::X_CONTENT_TYPE_OPTIONS, "nosniff")]).into_response()
}

pub(crate) fn not_found() -> Response {
    (StatusCode::NOT_FOUND, [(header::X_CONTENT_TYPE_OPTIONS, "nosniff")]).into_response()
}

/// One's preload and loader modules, which no build can write. They change with the request, so they are not cached.
pub(crate) fn stub_response(stub: &'static str, head: bool) -> Response {
    let headers = [
        (header::CONTENT_TYPE, "text/javascript; charset=utf-8".to_string()),
        (header::CACHE_CONTROL, NO_CACHE.to_string()),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        (header::CONTENT_LENGTH, stub.len().to_string()),
    ];
    if head { (headers, Body::empty()).into_response() } else { (headers, stub).into_response() }
}

/// The manifest key that a URL path names, or `None` for a path that could mean something else than a
/// plain file name: no `..`, `.` or empty part, no backslash, no NUL, and no encoded slash, backslash or
/// NUL after the percent-decoding of a part. `/` is `index.html`; one trailing slash is allowed (a client
/// route may end with one).
pub(crate) fn lookup_key(url_path: &str) -> Option<String> {
    if url_path == "/" {
        return Some("index.html".to_string());
    }
    let rest = url_path.strip_prefix('/')?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let mut key = String::with_capacity(rest.len());
    for part in rest.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.contains(['\\', '\0']) {
            return None;
        }
        let decoded = percent_decode(part)?;
        if matches!(decoded.as_str(), "." | "..") || decoded.contains(['/', '\\', '\0']) {
            return None;
        }
        if !key.is_empty() {
            key.push('/');
        }
        key.push_str(&decoded);
    }
    Some(key)
}

fn percent_decode(part: &str) -> Option<String> {
    let bytes = part.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = part.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// A client route: not under `assets/`, a last part whose extension is not in the content-type table, and a request that accepts HTML
/// (`text/html`, `application/xhtml+xml`, `text/*` or `*/*`; no `Accept` header counts as `*/*`).
pub(crate) fn is_page_request(key: &str, headers: &HeaderMap) -> bool {
    if key == "assets" || key.starts_with("assets/") {
        return false;
    }
    // A last part whose extension is a known file type is a request for that file, so a missing one is a 404.
    // Any other dot (`/users/john.doe`, `/files/v1.2`, `/u/a@b.com`) is part of a client route.
    if key.rsplit('/').next().is_some_and(|last| last.contains('.') && content_type(last) != "application/octet-stream") {
        return false;
    }
    let Some(accept) = headers.get(header::ACCEPT) else {
        return true;
    };
    let Ok(accept) = accept.to_str() else {
        return false;
    };
    accept
        .split(',')
        .map(|item| item.split(';').next().unwrap_or("").trim().to_ascii_lowercase())
        .any(|item| matches!(item.as_str(), "text/html" | "application/xhtml+xml" | "*/*" | "text/*"))
}

/// True when an `If-None-Match` header has `*` or the tag (weak comparison: a `W/` prefix is ignored). Each header line
/// and each value of its list counts (RFC 9110: the lines of one field are one list; review of Task 14, item 8); a line
/// that is not text is ignored.
pub(crate) fn matches_etag(headers: &HeaderMap, etag: &HeaderValue) -> bool {
    let Ok(etag) = etag.to_str() else {
        return false;
    };
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|condition| condition.split(','))
        .map(str::trim)
        .any(|candidate| candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate) == etag)
}

#[cfg(test)]
mod tests {
    use ferrobase_build::FileEntry;

    use super::*;

    fn site(dir: &Path, files: &[(&str, &str)], limit: u64) -> StaticSite {
        let mut manifest = BuildManifest::default();
        for (path, content) in files {
            let full = dir.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, content).unwrap();
            manifest.files.insert((*path).to_string(), FileEntry { bytes: content.len() as u64, sha256: hex_sha256(content.as_bytes()) });
        }
        StaticSite::load_with_limit(dir, &manifest, limit).unwrap()
    }

    async fn body(response: Response) -> Vec<u8> {
        axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap().to_vec()
    }

    #[test]
    fn content_types_follow_the_table() {
        let table = [
            ("a.html", "text/html; charset=utf-8"),
            ("a.js", "text/javascript; charset=utf-8"),
            ("a.css", "text/css; charset=utf-8"),
            ("a.json", "application/json; charset=utf-8"),
            ("a.js.map", "application/json; charset=utf-8"),
            ("a.svg", "image/svg+xml; charset=utf-8"),
            ("a.png", "image/png"),
            ("a.JPG", "image/jpeg"),
            ("a.jpeg", "image/jpeg"),
            ("a.gif", "image/gif"),
            ("a.webp", "image/webp"),
            ("a.avif", "image/avif"),
            ("a.ico", "image/x-icon"),
            ("a.woff", "font/woff"),
            ("a.woff2", "font/woff2"),
            ("a.ttf", "font/ttf"),
            ("a.otf", "font/otf"),
            ("a.eot", "application/vnd.ms-fontobject"),
            ("a.mp4", "video/mp4"),
            ("a.webm", "video/webm"),
            ("a.mp3", "audio/mpeg"),
            ("a.wav", "audio/wav"),
            ("a.ogg", "audio/ogg"),
            ("a.pdf", "application/pdf"),
            ("a.txt", "text/plain; charset=utf-8"),
            ("a.xml", "application/xml; charset=utf-8"),
            ("a.webmanifest", "application/manifest+json; charset=utf-8"),
            ("a.wasm", "application/wasm"),
            ("a.bin", "application/octet-stream"),
            ("noextension", "application/octet-stream"),
            ("dir.d/noextension", "application/octet-stream"),
        ];
        for (name, expected) in table {
            assert_eq!(content_type(name), expected, "{name}");
        }
    }

    #[test]
    fn lookup_keys() {
        assert_eq!(lookup_key("/").as_deref(), Some("index.html"));
        assert_eq!(lookup_key("/assets/a.js").as_deref(), Some("assets/a.js"));
        assert_eq!(lookup_key("/a%20b.png").as_deref(), Some("a b.png"));
        assert_eq!(lookup_key("/notes/").as_deref(), Some("notes"));
        for bad in [
            "",
            "x",
            "//",
            "//a",
            "/a//b",
            "/..",
            "/a/../b",
            "/./a",
            "/%2e%2e/a",
            "/a%2fb",
            "/a%2Fb",
            "/a%5cb",
            "/a\\b",
            "/a%00",
            "/a%0",
            "/%zz",
            "/%ff",
        ] {
            assert_eq!(lookup_key(bad), None, "{bad:?}");
        }
    }

    #[tokio::test]
    async fn the_memory_mode_is_immune_to_a_change_of_the_directory() {
        let dir = tempfile::tempdir().unwrap();
        let site = site(dir.path(), &[("index.html", "<html>"), ("assets/a-1.js", "one")], 1024);
        std::fs::write(dir.path().join("assets/a-1.js"), "two").unwrap();
        let response = site.respond(&Method::GET, "/assets/a-1.js", &HeaderMap::new()).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body(response).await, b"one");
    }

    #[tokio::test]
    async fn a_refused_method_has_nosniff_too() {
        let dir = tempfile::tempdir().unwrap();
        let site = site(dir.path(), &[("index.html", "<html>")], 0);
        let response = site.respond(&Method::POST, "/", &HeaderMap::new()).await;
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(response.headers().get(header::X_CONTENT_TYPE_OPTIONS).map(HeaderValue::as_bytes), Some(&b"nosniff"[..]));
    }

    #[tokio::test]
    async fn the_disk_mode_refuses_a_file_that_changed_after_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let site = site(dir.path(), &[("index.html", "<html>"), ("assets/a-1.js", "one")], 0);
        let ok = site.respond(&Method::GET, "/assets/a-1.js", &HeaderMap::new()).await;
        assert_eq!(body(ok).await, b"one");
        std::fs::write(dir.path().join("assets/a-1.js"), "two").unwrap();
        let changed = site.respond(&Method::GET, "/assets/a-1.js", &HeaderMap::new()).await;
        assert_eq!(changed.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(changed.headers().get(header::X_CONTENT_TYPE_OPTIONS).map(HeaderValue::as_bytes), Some(&b"nosniff"[..]));
        std::fs::remove_file(dir.path().join("assets/a-1.js")).unwrap();
        let gone = site.respond(&Method::GET, "/assets/a-1.js", &HeaderMap::new()).await;
        assert_eq!(gone.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(site.respond(&Method::GET, "/", &HeaderMap::new()).await.status(), StatusCode::OK);
    }

    #[test]
    fn a_file_that_changed_before_the_load_stops_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("index.html"), "changed").unwrap();
        let mut manifest = BuildManifest::default();
        manifest.files.insert("index.html".to_string(), FileEntry { bytes: 7, sha256: hex_sha256(b"other!!") });
        assert!(matches!(StaticSite::load(dir.path(), &manifest), Err(LoadError::Changed { .. })));
    }

    #[tokio::test]
    async fn one_preload_artifacts_get_stubs_and_an_asset_that_is_missing_gets_404() {
        let dir = tempfile::tempdir().unwrap();
        let site = site(dir.path(), &[("index.html", "<html>")], 1024);
        let headers = HeaderMap::new();
        let stub = site.respond(&Method::GET, "/assets/notes_7_123_preload_css.js", &headers).await;
        assert_eq!(stub.status(), StatusCode::OK);
        assert_eq!(body(stub).await, b"export default Promise.resolve()");
        let gone = site.respond(&Method::GET, "/assets/route-gone-abc.js", &headers).await;
        assert_eq!(gone.status(), StatusCode::NOT_FOUND);
    }
}
