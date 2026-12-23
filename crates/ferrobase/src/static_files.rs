//! The static files of the web app. The server holds an index of exactly the files that `files` of the build
//! manifest lists; a request path is looked up in the index and is never joined to a directory, so no path can
//! reach a file that `files` does not list. `build.json` itself is not listed, and neither is the server bundle
//! (`server/<package>.js`, its chunks and their maps are in `server.files`), so a client never gets server code.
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
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use ferrobase_auth::{AuthError, AuthResult, settings::AuthSettings};
use ferrobase_build::BuildManifest;
use ferrobase_js::FrameAncestors;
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

impl Entry {
    fn is_html(&self) -> bool {
        self.content_type.starts_with("text/html")
    }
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
    /// The `'sha256-…'` source of each inline script of `index.html`, in order.
    script_hashes: Vec<String>,
    /// The headers of each HTML answer (auth spec 11.2).
    html_headers: Vec<(HeaderName, HeaderValue)>,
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

/// The `csp.connectSrc` origins of one installed package, as its manifest holds them (plan G73).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageConnect {
    /// The name of the package.
    pub package: String,
    /// The origins of its manifest, in their order.
    pub origins: Vec<String>,
}

/// The most characters of a dropped entry that its warn line repeats.
const MAX_DROPPED_ENTRY_CHARS: usize = 120;

/// The origins of `packages` in their order, each checked again as a strict origin (ruling C8). A stored manifest
/// reads its list with no check, so no text enters the header before this check. A bad entry is dropped with the
/// warn line `package_connect_src_dropped`, and the other origins stay. The read has no count check either, so at
/// most `MAX_CONNECT_SRC` checked origins of one package join; the excess is dropped with one warn line
/// `package_connect_src_excess`.
fn checked_package_origins(packages: &[PackageConnect]) -> Vec<String> {
    let max = ferrobase_packages::manifest::MAX_CONNECT_SRC;
    let mut origins = Vec::new();
    for package in packages {
        let mut taken = 0;
        let mut excess = 0;
        for entry in &package.origins {
            match ferrobase_js::pages::web_origin(entry, &ferrobase_packages::manifest::CONNECT_SCHEMES) {
                Some(_) if taken == max => excess += 1,
                Some(origin) => {
                    taken += 1;
                    origins.push(origin);
                }
                None => {
                    let shown = match entry.char_indices().nth(MAX_DROPPED_ENTRY_CHARS) {
                        Some((end, _)) => format!("{}...", &entry[..end]),
                        None => entry.clone(),
                    };
                    tracing::warn!(
                        event = "package_connect_src_dropped",
                        package = %package.package,
                        entry = %shown.escape_debug(),
                        "package_connect_src_dropped: an entry of csp.connectSrc of the package {} is not an origin, so it is not in connect-src",
                        package.package
                    );
                }
            }
        }
        if excess > 0 {
            tracing::warn!(
                event = "package_connect_src_excess",
                package = %package.package,
                dropped = excess,
                "package_connect_src_excess: csp.connectSrc of the package {} has more than {max} origins, so {excess} are not in connect-src",
                package.package
            );
        }
    }
    origins
}

/// The headers of each HTML answer of the static site (auth spec 11.2): the policy, `X-Frame-Options: DENY` and
/// `Referrer-Policy: no-referrer`. `script-src` is `'self'` and the hash of each inline script of the built
/// `index.html` (fact B9); `http.csp` adds sources to a directive (the settings refuse what it may not add). After
/// the sources of `http.csp`, `connect-src` gets the origins of `package_connect` in their order (plan G73), each
/// source once.
///
/// # Errors
///
/// `storage` when the policy is not a header value (the settings let only printable ASCII through).
pub fn html_headers(
    settings: &AuthSettings,
    script_hashes: &[String],
    package_connect: &[PackageConnect],
) -> AuthResult<Vec<(HeaderName, HeaderValue)>> {
    let origin = settings.public_origin();
    let ws = match origin.split_once("://") {
        Some(("https", rest)) => format!("wss://{rest}"),
        Some((_, rest)) => format!("ws://{rest}"),
        None => origin.clone(),
    };
    let mut script = vec!["'self'".to_string()];
    script.extend(script_hashes.iter().cloned());
    let own = |sources: &[&str]| sources.iter().map(ToString::to_string).collect::<Vec<_>>();
    let base: Vec<(&str, Vec<String>)> = vec![
        ("default-src", own(&["'self'"])),
        ("script-src", script),
        ("style-src", own(&["'self'", "'unsafe-inline'"])),
        ("img-src", own(&["'self'", "data:", "blob:"])),
        ("font-src", own(&["'self'", "data:"])),
        ("connect-src", vec!["'self'".to_string(), ws]),
        ("media-src", own(&["'self'"])),
        ("worker-src", own(&["'self'"])),
        ("object-src", own(&["'none'"])),
        ("base-uri", own(&["'self'"])),
        ("form-action", own(&["'self'"])),
        ("frame-ancestors", own(&["'none'"])),
    ];
    let mut parts = Vec::new();
    for (directive, mut sources) in base {
        let added = settings.csp.get(directive);
        // `media-src` and `worker-src` follow `default-src` until the app adds a source to them.
        if matches!(directive, "media-src" | "worker-src") && added.is_none() {
            continue;
        }
        for source in added.into_iter().flatten() {
            if !sources.contains(source) {
                sources.push(source.clone());
            }
        }
        if directive == "connect-src" {
            for origin in checked_package_origins(package_connect) {
                if !sources.contains(&origin) {
                    sources.push(origin);
                }
            }
        }
        parts.push(format!("{directive} {}", sources.join(" ")));
    }
    let policy = HeaderValue::from_str(&parts.join("; "))
        .map_err(|_| AuthError::storage("the content security policy is not a valid header value"))?;
    Ok(vec![
        (header::CONTENT_SECURITY_POLICY, policy),
        (header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY")),
        (header::REFERRER_POLICY, HeaderValue::from_static("no-referrer")),
    ])
}

/// The headers of a page document with the frame policy `policy`: the one `frame-ancestors` part of the base policy
/// gets the sources of `policy`, and each other byte of the policy stays. `X-Frame-Options` goes only when the policy
/// lets an origin frame the page. A base with no policy, a policy with no `frame-ancestors` part or with more than one,
/// or a new value that is not a header value gives the base (fail closed). Each of these logs the warn line
/// `frame_ancestors_failed`, except a base with no policy (`dev`, or no build).
pub(crate) fn framed_headers(base: &[(HeaderName, HeaderValue)], policy: &FrameAncestors) -> Vec<(HeaderName, HeaderValue)> {
    let Some((_, csp)) = base.iter().find(|(name, _)| name == header::CONTENT_SECURITY_POLICY) else {
        return base.to_vec();
    };
    let Ok(text) = csp.to_str() else {
        tracing::warn!("frame_ancestors_failed: the base policy is not text, so no origin can frame the page");
        return base.to_vec();
    };
    // `split` and `join` with the same separator give back each byte, so only the replaced part changes.
    let mut parts: Vec<String> = text.split("; ").map(str::to_string).collect();
    let mut frame_parts = parts.iter_mut().filter(|part| part.starts_with("frame-ancestors "));
    let (Some(part), None) = (frame_parts.next(), frame_parts.next()) else {
        tracing::warn!("frame_ancestors_failed: the base policy has no single frame-ancestors part, so no origin can frame the page");
        return base.to_vec();
    };
    *part = format!("frame-ancestors {}", policy.source_list());
    let Ok(value) = HeaderValue::from_str(&parts.join("; ")) else {
        tracing::warn!("frame_ancestors_failed: the policy is not a header value, so no origin can frame the page");
        return base.to_vec();
    };
    base.iter()
        .filter(|(name, _)| !(policy.allows_frame() && name == header::X_FRAME_OPTIONS))
        .map(|(name, old)| (name.clone(), if name == header::CONTENT_SECURITY_POLICY { value.clone() } else { old.clone() }))
        .collect()
}

/// The texts of the inline scripts of an HTML page: each `<script>` element with no `src` attribute, in order. A text
/// is the exact bytes between the tags, which a browser hashes for `'sha256-…'`.
fn inline_scripts(html: &[u8]) -> Vec<&[u8]> {
    let lower = html.to_ascii_lowercase();
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(offset) = find(&lower[at..], b"<script") {
        let after = at + offset + b"<script".len();
        // `<scripts>` or `<script-x>` is another element.
        if !lower.get(after).is_some_and(|b| b.is_ascii_whitespace() || matches!(b, b'>' | b'/')) {
            at = after;
            continue;
        }
        let Some(tag_end) = tag_end(&lower, after) else { break };
        let Some(close) = find(&lower[tag_end + 1..], b"</script") else { break };
        let body = tag_end + 1..tag_end + 1 + close;
        if !attribute_names(&lower[after..tag_end]).iter().any(|name| *name == b"src") {
            found.push(&html[body.clone()]);
        }
        at = body.end;
    }
    found
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

/// The index of the `>` that ends a tag whose attributes start at `from`; a `>` in a quoted value does not end it.
fn tag_end(lower: &[u8], from: usize) -> Option<usize> {
    let mut quote = None;
    for (index, byte) in lower.iter().enumerate().skip(from) {
        match quote {
            Some(open) if *byte == open => quote = None,
            Some(_) => {}
            None if matches!(byte, b'"' | b'\'') => quote = Some(*byte),
            None if *byte == b'>' => return Some(index),
            None => {}
        }
    }
    None
}

/// The names of the attributes of a tag's attribute text (HTML's attribute syntax: a name, then an optional `=` and a
/// quoted or unquoted value).
fn attribute_names(text: &[u8]) -> Vec<&[u8]> {
    let separator = |b: &u8| b.is_ascii_whitespace() || *b == b'/';
    let mut names = Vec::new();
    let mut i = 0;
    while i < text.len() {
        while i < text.len() && separator(&text[i]) {
            i += 1;
        }
        let start = i;
        while i < text.len() && !separator(&text[i]) && text[i] != b'=' {
            i += 1;
        }
        if i > start {
            names.push(&text[start..i]);
        }
        while i < text.len() && text[i].is_ascii_whitespace() {
            i += 1;
        }
        if text.get(i) != Some(&b'=') {
            continue;
        }
        i += 1;
        while i < text.len() && text[i].is_ascii_whitespace() {
            i += 1;
        }
        match text.get(i) {
            Some(quote @ (b'"' | b'\'')) => {
                let quote = *quote;
                i += 1;
                while i < text.len() && text[i] != quote {
                    i += 1;
                }
                i += 1;
            }
            _ => {
                while i < text.len() && !text[i].is_ascii_whitespace() {
                    i += 1;
                }
            }
        }
    }
    names
}

/// The HTML of `html` with `<meta name="ferrobase-build" content="…">` added: before `</head>`, else after the `<head>`
/// tag, else at the start. The id is hex, so it needs no escape. A web client reads the tag and sends it in `hello`
/// (protocol 7); the tag is no script, so the hashes of the policy do not change.
fn insert_build_tag(html: &[u8], client_build_id: &str) -> Vec<u8> {
    // `read_manifest` accepts only hex, so the escape changes nothing for a served build; it keeps the tag safe for any
    // other caller.
    let escaped = client_build_id.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;");
    let tag = format!("<meta name=\"ferrobase-build\" content=\"{escaped}\">");
    let lower = html.to_ascii_lowercase();
    let find = |needle: &[u8]| lower.windows(needle.len()).position(|window| window == needle);
    let at = find(b"</head>").or_else(|| {
        let open = find(b"<head")?;
        // The end of the `<head ...>` tag.
        lower[open..].iter().position(|byte| *byte == b'>').map(|end| open + end + 1)
    });
    let at = at.unwrap_or(0);
    let mut out = Vec::with_capacity(html.len() + tag.len());
    out.extend_from_slice(&html[..at]);
    out.extend_from_slice(tag.as_bytes());
    out.extend_from_slice(&html[at..]);
    out
}

/// `entry` with the build tag in its bytes. The bytes of the file are read and checked against the manifest first (a
/// page is held in memory whatever its size: the tag changes the bytes, and the etag and the length follow them).
fn with_build_tag(entry: Entry, path: &str, client_build_id: &str) -> Result<Entry, LoadError> {
    let original = match &entry.content {
        Content::Memory(bytes) => bytes.to_vec(),
        Content::Disk(disk) => {
            let bytes = std::fs::read(disk).map_err(|source| LoadError::Read { file: path.to_string(), source })?;
            if bytes.len() as u64 != entry.bytes || hex_sha256(&bytes) != entry.sha256 {
                return Err(LoadError::Changed { file: path.to_string() });
            }
            bytes
        }
    };
    let tagged = insert_build_tag(&original, client_build_id);
    let sha256 = hex_sha256(&tagged);
    let etag = HeaderValue::from_str(&format!("\"{sha256}\"")).map_err(|_| LoadError::Changed { file: path.to_string() })?;
    Ok(Entry { bytes: tagged.len() as u64, sha256, etag, content: Content::Memory(Bytes::from(tagged)), ..entry })
}

/// The `'sha256-…'` source of a script text.
fn script_hash(script: &[u8]) -> String {
    format!("'sha256-{}'", data_encoding::BASE64.encode(&Sha256::digest(script)))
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
            let mut entry =
                Entry { content, bytes: file.bytes, sha256: file.sha256.clone(), etag, content_type: content_type(path), cache_control };
            if entry.is_html() && !manifest.client_build_id.is_empty() {
                entry = with_build_tag(entry, path, &manifest.client_build_id)?;
            }
            entries.insert(path.clone(), entry);
        }
        // The policy of the page needs the hash of each inline script of the index (fact B9).
        let script_hashes = match entries.get("index.html") {
            Some(index) => {
                let bytes = match &index.content {
                    Content::Memory(bytes) => bytes.to_vec(),
                    Content::Disk(path) => {
                        let file = "index.html".to_string();
                        let bytes = std::fs::read(path).map_err(|source| LoadError::Read { file: file.clone(), source })?;
                        if bytes.len() as u64 != index.bytes || hex_sha256(&bytes) != index.sha256 {
                            return Err(LoadError::Changed { file });
                        }
                        bytes
                    }
                };
                inline_scripts(&bytes).into_iter().map(script_hash).collect()
            }
            None => Vec::new(),
        };
        Ok(Self { entries, script_hashes, html_headers: Vec::new(), owned_dir: Mutex::new(None) })
    }

    /// The `'sha256-…'` source of each inline script of `index.html`, in order.
    #[must_use]
    pub fn script_hashes(&self) -> &[String] {
        &self.script_hashes
    }

    /// Sets the headers of each HTML answer ([`html_headers`]).
    pub fn set_html_headers(&mut self, headers: Vec<(HeaderName, HeaderValue)>) {
        self.html_headers = headers;
    }

    /// A site with no file.
    #[cfg(test)]
    pub(crate) fn empty() -> StaticSite {
        StaticSite { entries: HashMap::new(), script_hashes: Vec::new(), html_headers: Vec::new(), owned_dir: Mutex::new(None) }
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
        self.respond_with(method, url_path, headers, || std::future::ready(None)).await
    }

    /// The same, with the frame policy of a page: `page_policy` is called at most once, and only when the answer is the
    /// SPA document of a page request (not for an exact file, an asset, a stub or an error). `None` keeps the base
    /// headers.
    pub async fn respond_with<F, Fut>(&self, method: &Method, url_path: &str, headers: &HeaderMap, page_policy: F) -> Response
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Option<FrameAncestors>>,
    {
        if method != Method::GET && method != Method::HEAD {
            return (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET, HEAD"), (header::X_CONTENT_TYPE_OPTIONS, "nosniff")])
                .into_response();
        }
        let head = method == Method::HEAD;
        let Some(key) = lookup_key(url_path) else {
            return not_found();
        };
        if is_dot_path(&key) {
            return not_found();
        }
        if let Some(entry) = self.entries.get(&key) {
            return send(entry, self.extra_headers(entry), headers, head).await;
        }
        if let Some(stub) = ferrobase_build::one_artifact_stub(url_path) {
            return stub_response(stub, head);
        }
        if is_page_request(&key, headers)
            && let Some(index) = self.entries.get("index.html")
        {
            return match page_policy().await {
                Some(policy) => send(index, &framed_headers(&self.html_headers, &policy), headers, head).await,
                None => send(index, self.extra_headers(index), headers, head).await,
            };
        }
        not_found()
    }

    /// The headers of spec 11.2 for an HTML file; none for another file.
    fn extra_headers(&self, entry: &Entry) -> &[(HeaderName, HeaderValue)] {
        if entry.is_html() { &self.html_headers } else { &[] }
    }
}

async fn send(entry: &Entry, extra: &[(HeaderName, HeaderValue)], headers: &HeaderMap, head: bool) -> Response {
    let mut builder = Response::builder()
        .header(header::CONTENT_TYPE, entry.content_type)
        .header(header::CACHE_CONTROL, entry.cache_control)
        .header(header::ETAG, &entry.etag)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    for (name, value) in extra {
        builder = builder.header(name, value);
    }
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

/// True when a part of the key starts with `.`, except `.well-known` as the first part (spec 24.1): such a path is
/// 404, with no page fallback, so a file such as `.env` or `.git/config` is never a route of the app.
fn is_dot_path(key: &str) -> bool {
    key.split('/').enumerate().any(|(index, part)| part.starts_with('.') && !(index == 0 && part == ".well-known"))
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
    fn inline_scripts_are_the_scripts_with_no_src() {
        let html = br#"<html><SCRIPT>a()</SCRIPT><script type="module" src="/x.js"></script><script data-x="src">b()</script><scripts>no</scripts><script src='y'>c</script><script>d>e</script><script data-y = 'a>b' >f</script></html>"#;
        assert_eq!(inline_scripts(html), [&b"a()"[..], b"b()", b"d>e", b"f"]);
        assert_eq!(script_hash(b""), "'sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU='");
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
        let dir = ferrobase_testlog::private_tempdir();
        let site = site(dir.path(), &[("index.html", "<html>"), ("assets/a-1.js", "one")], 1024);
        std::fs::write(dir.path().join("assets/a-1.js"), "two").unwrap();
        let response = site.respond(&Method::GET, "/assets/a-1.js", &HeaderMap::new()).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body(response).await, b"one");
    }

    #[tokio::test]
    async fn a_refused_method_has_nosniff_too() {
        let dir = ferrobase_testlog::private_tempdir();
        let site = site(dir.path(), &[("index.html", "<html>")], 0);
        let response = site.respond(&Method::POST, "/", &HeaderMap::new()).await;
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(response.headers().get(header::X_CONTENT_TYPE_OPTIONS).map(HeaderValue::as_bytes), Some(&b"nosniff"[..]));
    }

    #[tokio::test]
    async fn the_disk_mode_refuses_a_file_that_changed_after_the_start() {
        let dir = ferrobase_testlog::private_tempdir();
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
        let dir = ferrobase_testlog::private_tempdir();
        std::fs::write(dir.path().join("index.html"), "changed").unwrap();
        let mut manifest = BuildManifest::default();
        manifest.files.insert("index.html".to_string(), FileEntry { bytes: 7, sha256: hex_sha256(b"other!!") });
        assert!(matches!(StaticSite::load(dir.path(), &manifest), Err(LoadError::Changed { .. })));
    }

    const BASE_CSP: &str = "default-src 'self'; script-src 'self' 'sha256-x'; frame-ancestors 'none'";

    /// Three base headers, built by hand, as `html_headers` gives them.
    fn base_headers() -> Vec<(HeaderName, HeaderValue)> {
        vec![
            (header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(BASE_CSP)),
            (header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY")),
            (header::REFERRER_POLICY, HeaderValue::from_static("no-referrer")),
        ]
    }

    fn framed_site(dir: &Path) -> StaticSite {
        let mut site = site(dir, &[("index.html", "<html></html>"), ("about.html", "<p>"), ("assets/a.js", "x")], MEMORY_LIMIT);
        site.set_html_headers(base_headers());
        site
    }

    fn value_of<'a>(headers: &'a [(HeaderName, HeaderValue)], name: &HeaderName) -> Option<&'a [u8]> {
        headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_bytes())
    }

    /// The parts of the policy other than `frame-ancestors`, in order, and the source list of `frame-ancestors`.
    fn split_policy(policy: &[u8]) -> (Vec<String>, Option<String>) {
        let text = std::str::from_utf8(policy).unwrap();
        let mut others = Vec::new();
        let mut frame = None;
        for part in text.split("; ") {
            match part.strip_prefix("frame-ancestors ") {
                Some(sources) => frame = Some(sources.to_string()),
                None => others.push(part.to_string()),
            }
        }
        (others, frame)
    }

    #[test]
    fn framed_headers_replace_only_frame_ancestors() {
        let base = base_headers();
        let (base_others, _) = split_policy(BASE_CSP.as_bytes());
        let listed = FrameAncestors::Origins(vec!["https://a.example".to_string(), "http://b.example:8080".to_string()]);
        let table = [
            (FrameAncestors::Any, "*", None),
            (listed, "https://a.example http://b.example:8080", None),
            (FrameAncestors::None, "'none'", Some(&b"DENY"[..])),
        ];
        for (policy, sources, frame_options) in table {
            let framed = framed_headers(&base, &policy);
            let csp = value_of(&framed, &header::CONTENT_SECURITY_POLICY).expect("a policy");
            let (others, frame) = split_policy(csp);
            assert_eq!(others, base_others, "{policy:?}: the other parts are byte-equal, in order");
            assert_eq!(frame.as_deref(), Some(sources), "{policy:?}");
            let whole = BASE_CSP.replace("frame-ancestors 'none'", &format!("frame-ancestors {sources}"));
            assert_eq!(csp, whole.as_bytes(), "{policy:?}: the whole policy, with the part in its place");
            assert_eq!(value_of(&framed, &header::X_FRAME_OPTIONS), frame_options, "{policy:?}");
            assert_eq!(value_of(&framed, &header::REFERRER_POLICY), Some(&b"no-referrer"[..]), "{policy:?}");
        }
    }

    #[test]
    fn framed_headers_of_a_base_with_no_policy_are_the_base() {
        let (framed, text) = crate::test_log::capture(|| framed_headers(&[], &FrameAncestors::Any));
        assert!(framed.is_empty());
        assert!(!text.contains("frame_ancestors_failed"), "no policy (dev) logs nothing: {text}");
    }

    #[test]
    fn framed_headers_of_a_base_with_no_single_frame_ancestors_warn_and_are_the_base() {
        let with_policy = |value: HeaderValue| {
            vec![(header::CONTENT_SECURITY_POLICY, value), (header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"))]
        };
        let table = [
            ("no frame-ancestors part", with_policy(HeaderValue::from_static("default-src 'self'"))),
            (
                "two frame-ancestors parts",
                with_policy(HeaderValue::from_static("frame-ancestors 'none'; default-src 'self'; frame-ancestors 'none'")),
            ),
            ("a policy that is not text", with_policy(HeaderValue::from_bytes(b"default-src \xff; frame-ancestors 'none'").unwrap())),
        ];
        for (case, base) in table {
            let (framed, text) = crate::test_log::capture(|| framed_headers(&base, &FrameAncestors::Any));
            assert_eq!(framed, base, "{case}: the base, so no origin can frame the page");
            assert_eq!(text.matches("frame_ancestors_failed").count(), 1, "{case}: one warn line: {text}");
        }
    }

    /// The answer of `method path` with `accept`, where the policy closure counts its calls in `asked` and gives
    /// `policy`.
    async fn ask(
        site: &StaticSite,
        method: Method,
        path: &str,
        accept: Option<&'static str>,
        policy: Option<FrameAncestors>,
        asked: &std::sync::atomic::AtomicUsize,
    ) -> Response {
        let mut headers = HeaderMap::new();
        if let Some(accept) = accept {
            headers.insert(header::ACCEPT, HeaderValue::from_static(accept));
        }
        site.respond_with(&method, path, &headers, || {
            asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::future::ready(policy)
        })
        .await
    }

    fn header_of<'a>(response: &'a Response, name: &HeaderName) -> Option<&'a [u8]> {
        response.headers().get(name).map(HeaderValue::as_bytes)
    }

    #[tokio::test]
    async fn only_the_page_fallback_asks_for_the_policy() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = ferrobase_testlog::private_tempdir();
        let site = framed_site(dir.path());
        let asked = AtomicUsize::new(0);
        let others = [
            (Method::GET, "/index.html", StatusCode::OK),
            (Method::GET, "/about.html", StatusCode::OK),
            (Method::GET, "/assets/a.js", StatusCode::OK),
            (Method::GET, "/assets/x.js", StatusCode::NOT_FOUND),
            (Method::GET, "/assets/a_1_preload.js", StatusCode::OK),
            (Method::GET, "/x.png", StatusCode::NOT_FOUND),
            (Method::POST, "/p", StatusCode::METHOD_NOT_ALLOWED),
        ];
        for (method, path, status) in others {
            let response = ask(&site, method.clone(), path, Some("text/html"), Some(FrameAncestors::Any), &asked).await;
            assert_eq!(response.status(), status, "{method} {path}");
            assert_eq!(asked.load(Ordering::SeqCst), 0, "{method} {path} must not ask for the policy");
            if path.ends_with(".html") {
                assert_eq!(header_of(&response, &header::CONTENT_SECURITY_POLICY), Some(BASE_CSP.as_bytes()), "{path}");
                assert_eq!(header_of(&response, &header::X_FRAME_OPTIONS), Some(&b"DENY"[..]), "{path}");
            }
        }
        let page = ask(&site, Method::GET, "/p/forms/a", Some("text/html"), Some(FrameAncestors::Any), &asked).await;
        assert_eq!(page.status(), StatusCode::OK);
        assert_eq!(asked.load(Ordering::SeqCst), 1, "the page document asks one time");
        let (_, frame) = split_policy(header_of(&page, &header::CONTENT_SECURITY_POLICY).expect("a policy"));
        assert_eq!(frame.as_deref(), Some("*"));
        assert_eq!(header_of(&page, &header::X_FRAME_OPTIONS), None);
    }

    #[tokio::test]
    async fn head_of_a_page_asks_for_the_policy_like_get() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = ferrobase_testlog::private_tempdir();
        let site = framed_site(dir.path());
        let asked = AtomicUsize::new(0);
        let get = ask(&site, Method::GET, "/p/forms/a", Some("text/html"), Some(FrameAncestors::Any), &asked).await;
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        let head = ask(&site, Method::HEAD, "/p/forms/a", Some("text/html"), Some(FrameAncestors::Any), &asked).await;
        assert_eq!(asked.load(Ordering::SeqCst), 2, "a HEAD asks one time too");
        assert_eq!(head.status(), StatusCode::OK);
        let csp = header_of(&get, &header::CONTENT_SECURITY_POLICY).map(<[u8]>::to_vec);
        assert_eq!(header_of(&head, &header::CONTENT_SECURITY_POLICY).map(<[u8]>::to_vec), csp);
        assert_ne!(csp.as_deref(), Some(BASE_CSP.as_bytes()), "the policy of the answer is the framed one");
        assert_eq!(header_of(&head, &header::X_FRAME_OPTIONS), None);
        assert!(body(head).await.is_empty());
    }

    #[tokio::test]
    async fn a_page_whose_policy_is_none_keeps_the_base_headers() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = ferrobase_testlog::private_tempdir();
        let site = framed_site(dir.path());
        let asked = AtomicUsize::new(0);
        for policy in [None, Some(FrameAncestors::None)] {
            let page = ask(&site, Method::GET, "/p/forms/a", Some("text/html"), policy.clone(), &asked).await;
            assert_eq!(page.status(), StatusCode::OK, "{policy:?}");
            assert_eq!(header_of(&page, &header::CONTENT_SECURITY_POLICY), Some(BASE_CSP.as_bytes()), "{policy:?}");
            assert_eq!(header_of(&page, &header::X_FRAME_OPTIONS), Some(&b"DENY"[..]), "{policy:?}");
            assert_eq!(header_of(&page, &header::REFERRER_POLICY), Some(&b"no-referrer"[..]), "{policy:?}");
        }
        assert_eq!(asked.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn one_preload_artifacts_get_stubs_and_an_asset_that_is_missing_gets_404() {
        let dir = ferrobase_testlog::private_tempdir();
        let site = site(dir.path(), &[("index.html", "<html>")], 1024);
        let headers = HeaderMap::new();
        let stub = site.respond(&Method::GET, "/assets/notes_7_123_preload_css.js", &headers).await;
        assert_eq!(stub.status(), StatusCode::OK);
        assert_eq!(body(stub).await, b"export default Promise.resolve()");
        let gone = site.respond(&Method::GET, "/assets/route-gone-abc.js", &headers).await;
        assert_eq!(gone.status(), StatusCode::NOT_FOUND);
    }

    fn settings_with_csp(csp: &str) -> AuthSettings {
        let layers = ferrobase_config::Layers {
            flags: vec![("http.publicUrl".into(), "https://app.example.test".into()), ("http.csp".into(), csp.into())],
            flag_names: AuthSettings::flag_names(),
            ..Default::default()
        };
        AuthSettings::load(&layers, &AuthSettings::test_registry()).unwrap()
    }

    fn connect(package: &str, origins: &[&str]) -> PackageConnect {
        PackageConnect { package: package.to_string(), origins: origins.iter().map(ToString::to_string).collect() }
    }

    /// Ruling C8: the join checks each origin again, so an entry that did not pass the manifest check (a stored row, a
    /// struct built by hand) never enters the header. A bad entry is dropped with one warn line that names the package
    /// and the clipped entry; the other origins still join, each once, after `http.csp`.
    #[test]
    fn a_package_origin_that_is_not_an_origin_is_dropped_with_one_warn_line() {
        let settings = settings_with_csp(r#"{"connect-src":["https://x.example"]}"#);
        let long = format!("https://{}", "a".repeat(400));
        let packages = [
            connect("notes", &["https://a.example", "https://evil.example; script-src *", "wss://push.example:8443"]),
            connect("crm", &["https://x.example", "HTTPS://A.Example/", &long]),
        ];
        let log = ferrobase_testlog::Capturing::start();
        let headers = html_headers(&settings, &[], &packages).unwrap();
        let lines: Vec<_> = log.all().into_iter().filter(|event| event.field("event") == Some("package_connect_src_dropped")).collect();
        let policy = std::str::from_utf8(value_of(&headers, &header::CONTENT_SECURITY_POLICY).unwrap()).unwrap();
        let connect_src = policy.split("; ").find(|part| part.starts_with("connect-src ")).unwrap();
        assert_eq!(connect_src, "connect-src 'self' wss://app.example.test https://x.example https://a.example wss://push.example:8443");
        assert!(!policy.contains("evil") && !policy.contains("aaaa"), "{policy}");
        assert_eq!(policy.matches("script-src").count(), 1, "{policy}");
        assert_eq!(policy.matches("frame-ancestors").count(), 1, "{policy}");
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines.iter().all(|event| event.level == tracing::Level::WARN));
        assert_eq!(lines[0].field("package"), Some("notes"));
        assert_eq!(lines[0].field("entry"), Some("https://evil.example; script-src *"));
        assert_eq!(lines[1].field("package"), Some("crm"));
        let clipped = lines[1].field("entry").unwrap();
        assert!(clipped.len() < 200 && clipped.ends_with("..."), "{clipped}");
    }

    /// A stored manifest reads its list with no count check, so the join takes at most `MAX_CONNECT_SRC` checked
    /// origins of one package, in their order. The excess is dropped with one warn line that names the package, and
    /// the origins of the next package still join.
    #[test]
    fn at_most_max_connect_src_origins_of_one_package_join_connect_src() {
        let max = ferrobase_packages::manifest::MAX_CONNECT_SRC;
        let settings = settings_with_csp("{}");
        let many: Vec<String> = (0..max + 3).map(|index| format!("https://o{index}.example")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let packages = [connect("notes", &many), connect("crm", &["https://crm.example"])];
        let log = ferrobase_testlog::Capturing::start();
        let headers = html_headers(&settings, &[], &packages).unwrap();
        let lines: Vec<_> = log.all().into_iter().filter(|event| event.field("event") == Some("package_connect_src_excess")).collect();
        let policy = std::str::from_utf8(value_of(&headers, &header::CONTENT_SECURITY_POLICY).unwrap()).unwrap();
        let connect_src = policy.split("; ").find(|part| part.starts_with("connect-src ")).unwrap();
        let mut expected = vec!["connect-src".to_string(), "'self'".to_string(), "wss://app.example.test".to_string()];
        expected.extend((0..max).map(|index| format!("https://o{index}.example")));
        expected.push("https://crm.example".to_string());
        assert_eq!(connect_src, expected.join(" "));
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].level, tracing::Level::WARN);
        assert_eq!(lines[0].field("package"), Some("notes"));
    }

    /// With no package origin, the policy is the one of `http.csp` alone.
    #[test]
    fn no_package_origin_keeps_the_policy() {
        let settings = settings_with_csp(r#"{"connect-src":["https://x.example"]}"#);
        let alone = html_headers(&settings, &[], &[]).unwrap();
        let empty = html_headers(&settings, &[], &[connect("notes", &[])]).unwrap();
        assert_eq!(alone, empty);
    }
}
