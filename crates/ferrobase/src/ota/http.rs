//! The handler of `/ota/v1` (spec section 7): the manifests and the assets of the update store, from an index in
//! memory.
//!
//! The service keeps the parsed and checked index as a map from (channel, platform, fingerprint) to its line. A request
//! part is checked against its pattern and looked up in this map; no part is joined to a directory. Before each answer
//! the service reads the store's generation (one small file: a counter and the random nonce of the last change). The
//! index is loaded again when that pair is not the loaded index's own pair, in either direction (review of Task 14,
//! item 4; a counter that comes back to the loaded number has another nonce: review of Task 15, item 1), and is not the
//! pair of the file at the last good load (a late file of a loaded index loads nothing).
//!
//! **Fail closed (review of Task 14, items 1 and 2).** A load that fails (an index that does not read) leaves no index:
//! each request below `/ota/v1` is 503 `ota_unavailable` until a load succeeds, with one `ERROR` line for each
//! generation; the old map is never served after a newer generation is seen. A load checks each line on its own: a
//! retired line is not verified (it serves only the retire directive, 426); an active line whose current release does
//! not verify, is damaged, is plain JavaScript without the test flag, or does not fit the link-set record of its
//! fingerprint offers no update (503 for its manifest, no asset), with one `ERROR` line at each load; every other line
//! serves.
//!
//! **One load at a time (item 5).** A load runs in a task of its own; the requests that need it wait for its end, and a
//! request that is dropped does not stop it. No lock is held across the load.
//!
//! **Stamps (final review, S6).** A verified update keeps the stamp of each file (size, modification time, inode). A
//! load that keeps it, and each asset answer, check the stamp; a file that changed is hashed again, and other bytes
//! fail closed.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use ferrobase_build::{NativeManifest, Platform, asset_hash, check_linked};
use tokio::io::AsyncReadExt;

use super::store::{Channel, Damage, Generation, Index, Line, OtaError, PlainJs, Store};
use crate::build_command::printable;
use crate::static_files::{matches_etag, server_error};

/// The most (platform, fingerprint) pairs whose first 426 is logged.
pub const MAX_REFUSAL_LOG: usize = 256;
/// The largest body of a refusal.
pub const REFUSAL_BODY_LIMIT: usize = 1024;
/// The message of a 426 `update_app`.
pub const UPDATE_APP_MESSAGE: &str = "This version of the app does not fit this server. Install the current version of the app. If the app is current, the server needs an upgrade.";
/// The message of a 404 `no_update`.
pub const NO_UPDATE_MESSAGE: &str = "This server has no app for this device.";
/// The message of a 503 `ota_unavailable`: the store, or the line, offers no update now.
pub const UNAVAILABLE_MESSAGE: &str = "The updates of this server are not available now. Try again later.";

/// The prefix of each OTA path, reserved as `/ws` is.
const PREFIX: &str = "/ota/v1";
/// The size of one block of an asset answer.
const BLOCK: usize = 64 * 1024;

/// An update that the service verified, kept for the next load.
struct Verified {
    native: NativeManifest,
    manifest: Bytes,
    /// The stamp of each file of `native.files` (by its path), taken before the file was hashed (final review, S6).
    stamps: HashMap<String, Stamp>,
}

/// The stamp of a file: its size, its modification time and its inode (final review, S6). A write or a replacement of
/// the file changes it; then the file is hashed again before it is served or kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    inode: u64,
}

impl Stamp {
    fn of(meta: &std::fs::Metadata) -> Stamp {
        #[cfg(unix)]
        let inode = std::os::unix::fs::MetadataExt::ino(meta);
        #[cfg(not(unix))]
        let inode = 0;
        Stamp { len: meta.len(), modified: meta.modified().ok(), inode }
    }
}

/// One file of a line, by its asset hash.
struct AssetFile {
    /// Its path in the store.
    path: PathBuf,
    size: u64,
    /// The stamp of its verification.
    stamp: Stamp,
    /// The SHA-256 of `native.json`, in lower-case hex.
    sha256: String,
}

/// What a line answers.
enum LineKind {
    /// The current release, verified.
    Live {
        /// The bytecode version of the current update; none for plain JavaScript (the test flag), which fits each `<n>`.
        bytecode_version: Option<u32>,
        manifest: Bytes,
        etag: HeaderValue,
    },
    /// An inactive line: the retire directive (426). Not verified.
    Retired,
    /// An active line whose current release does not verify: no update (503).
    Closed,
}

/// One (channel, platform, fingerprint) line of the loaded index.
struct LineState {
    kind: LineKind,
    /// The current release of the index (also of a retired or closed line), for the ready line of `serve`.
    update_id: String,
    bundle_id: String,
    /// The update id of each release of the line (also of a retired or closed line), for [`ServeBuildCheck`].
    releases: Vec<String>,
    /// Each file of each verified release of a live line, by asset hash: its path in the store and its size. Empty for
    /// a retired or a closed line.
    assets: Assets,
}

/// The files of a line by asset hash.
type Assets = HashMap<String, AssetFile>;

/// The loaded index.
#[derive(Default)]
struct Loaded {
    /// The index's own generation: its counter and nonce.
    generation: Generation,
    lines: HashMap<(String, Platform, String), LineState>,
    /// Each (channel, platform) that has a line.
    platforms: HashSet<(String, Platform)>,
    verified: HashMap<String, Arc<Verified>>,
}

/// The (platform, fingerprint) pairs whose first 426 was logged.
#[derive(Default)]
struct Refused {
    pairs: HashSet<(Platform, String)>,
    full: bool,
}

/// The state of the loads.
struct Shared {
    /// The index that the requests answer from; none: each request is 503.
    served: Option<Arc<Loaded>>,
    /// The last good load, whose verified updates a load reuses.
    cache: Arc<Loaded>,
    /// The pair of the file `generation` at the last good load.
    file_at_load: Option<Generation>,
    /// The file pair whose failed load was logged (one `ERROR` line for each generation).
    logged_failure: Option<Option<Generation>>,
    /// The generation file could not be read at the last request (logged once).
    unreadable: bool,
    /// A load runs.
    running: bool,
    /// A request came while a load ran: one more load follows it.
    pending: bool,
    /// The number of the last load that began, and of the last that ended.
    started: u64,
    finished: u64,
}

struct Inner {
    store: Store,
    plain_js: PlainJs,
    shared: Mutex<Shared>,
    ended: tokio::sync::Notify,
}

impl Inner {
    fn shared(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One load: the generation file, then the index and its updates. Installs the result: a good index, or none.
    fn load_now(&self) {
        let cache = Arc::clone(&self.shared().cache);
        let (file, built) = build(&self.store, self.plain_js, &cache);
        let mut shared = self.shared();
        match (file, built) {
            (Ok(file), Ok(loaded)) => {
                tracing::info!(
                    generation = loaded.generation.number,
                    nonce = %loaded.generation.nonce,
                    lines = loaded.lines.len(),
                    "the update store is loaded"
                );
                let loaded = Arc::new(loaded);
                shared.served = Some(Arc::clone(&loaded));
                shared.cache = loaded;
                shared.file_at_load = Some(file);
                shared.logged_failure = None;
            }
            (file, built) => {
                let pair = file.as_ref().ok().cloned();
                shared.served = None;
                shared.file_at_load = None;
                if shared.logged_failure != Some(pair.clone()) {
                    shared.logged_failure = Some(pair.clone());
                    let ((Err(error), _) | (_, Err(error))) = (file, built) else { return };
                    tracing::error!(
                        code = error.code(),
                        reason = %printable(&error.to_string()),
                        generation = ?pair.map(|pair| pair.number),
                        "the update store does not load: no update is offered until it loads"
                    );
                }
            }
        }
    }
}

/// The loads that a request asked for, in a task of their own: a request that is dropped does not stop them.
async fn run_loads(inner: Arc<Inner>) {
    loop {
        let number = inner.shared().started;
        let worker = Arc::clone(&inner);
        if let Err(error) = ferrobase_log::spawn_blocking(move || worker.load_now()).await {
            let mut shared = inner.shared();
            shared.served = None;
            shared.file_at_load = None;
            tracing::error!(%error, "the load of the update store stopped: no update is offered until it loads");
        }
        let more = {
            let mut shared = inner.shared();
            shared.finished = number;
            if shared.pending {
                shared.pending = false;
                shared.started += 1;
                true
            } else {
                shared.running = false;
                false
            }
        };
        inner.ended.notify_waiters();
        if !more {
            return;
        }
    }
}

/// The `/ota/v1` service of a data directory.
pub struct OtaService {
    inner: Arc<Inner>,
    refused: Mutex<Refused>,
}

impl std::fmt::Debug for OtaService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OtaService").field("store", &self.inner.store.root()).finish_non_exhaustive()
    }
}

/// The [`ferrobase_sync::server::BuildCheck`] of `serve` (ruling 18 of plan 4c): a native `hello` is stale by the loaded
/// index of the update store ([`OtaService::stale`]). It reads the index in memory only: it never waits for a load or
/// for the database writer. So a release of `ferrobase ota publish` on a running server is seen after the next load:
/// the next request below `/ota/v1`, or the next operation.
pub struct ServeBuildCheck(pub Arc<OtaService>);

impl ferrobase_sync::server::BuildCheck for ServeBuildCheck {
    fn stale(&self, platform: ferrobase_sync::protocol::ClientPlatform, build: &str) -> bool {
        use ferrobase_sync::protocol::ClientPlatform;
        let platform = match platform {
            ClientPlatform::Ios => Platform::Ios,
            ClientPlatform::Android => Platform::Android,
            ClientPlatform::Web => return false,
        };
        self.0.stale(platform, build)
    }
}

/// A request that matches the patterns of section 7.
struct Request<'p> {
    channel: Channel,
    bytecode_version: u32,
    platform: Platform,
    fingerprint: &'p str,
    /// None for the manifest, else the asset hash.
    asset: Option<&'p str>,
}

/// The parts of `path` below the prefix, each checked against its pattern; none for a path that does not match.
fn parse(path: &str) -> Option<Request<'_>> {
    let rest = path.strip_prefix(PREFIX)?.strip_prefix('/')?;
    let parts: Vec<&str> = rest.split('/').collect();
    let (channel, hbc, platform, fingerprint) = match parts.as_slice() {
        [channel, hbc, platform, fingerprint, "manifest.json"] | [channel, hbc, platform, fingerprint, "assets", _] => {
            (*channel, *hbc, *platform, *fingerprint)
        }
        _ => return None,
    };
    let asset = match parts.as_slice() {
        [.., "assets", hash] if hash.len() == 43 && hash.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') => {
            Some(*hash)
        }
        [.., "assets", _] => return None,
        _ => None,
    };
    // 1 to 5 digits, with no leading zero (review of Task 14, item 8): one number has one path.
    let digits = hbc
        .strip_prefix("hbc-")
        .filter(|d| (1..=5).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit()) && (d.len() == 1 || !d.starts_with('0')))?;
    let fingerprint_ok = fingerprint.len() == 20 && fingerprint.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !fingerprint_ok {
        return None;
    }
    Some(Request {
        channel: channel.parse().ok()?,
        bytecode_version: digits.parse().ok()?,
        platform: platform.parse().ok()?,
        fingerprint,
        asset,
    })
}

/// A refusal: `{"error", "message"}` and the more fields, as JSON.
fn refusal(status: StatusCode, code: &str, message: &str, more: &[(&str, serde_json::Value)], head: bool) -> (Response, usize) {
    let mut value = serde_json::json!({"error": code, "message": message});
    for (key, field) in more {
        value[*key] = field.clone();
    }
    // Each part of a request that reaches a refusal matched its pattern, so the body stays far below the limit.
    let body = value.to_string();
    debug_assert!(body.len() <= REFUSAL_BODY_LIMIT);
    let length = body.len();
    let headers = [
        (header::CONTENT_TYPE, "application/json".to_string()),
        (header::CACHE_CONTROL, "no-cache".to_string()),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        (header::CONTENT_LENGTH, length.to_string()),
    ];
    let sent = if head { 0 } else { length };
    let response = if head { (status, headers, Body::empty()).into_response() } else { (status, headers, body).into_response() };
    (response, sent)
}

fn unavailable(head: bool) -> (Response, usize) {
    refusal(StatusCode::SERVICE_UNAVAILABLE, "ota_unavailable", UNAVAILABLE_MESSAGE, &[], head)
}

fn no_update(head: bool) -> (Response, usize) {
    refusal(StatusCode::NOT_FOUND, "no_update", NO_UPDATE_MESSAGE, &[], head)
}

impl OtaService {
    /// Loads the index of `<data>/ota`, verifies the current release of each active line, and checks each iOS update
    /// against the link-set record of its fingerprint. A store that does not exist is the empty index; nothing is
    /// written but the reconcile of the generation file. A store that does not load does not stop the start (review
    /// of Task 14, item 2): it is one `ERROR` line, and each request is 503 until a load succeeds; a line that does
    /// not verify is closed on its own.
    #[must_use]
    pub fn load(data: &Path, plain_js: PlainJs) -> Arc<OtaService> {
        let store = Store::open(data);
        // Review of Task 14: a server start closes the window of a change that stopped between its two renames.
        if let Err(error) = store.reconcile_generation() {
            tracing::error!(code = error.code(), reason = %printable(&error.to_string()), "the generation of the update store is not reconciled");
        }
        let inner = Arc::new(Inner {
            store,
            plain_js,
            shared: Mutex::new(Shared {
                served: None,
                cache: Arc::new(Loaded::default()),
                file_at_load: None,
                logged_failure: None,
                unreadable: false,
                running: false,
                pending: false,
                started: 0,
                finished: 0,
            }),
            ended: tokio::sync::Notify::new(),
        });
        inner.load_now();
        Arc::new(OtaService { inner, refused: Mutex::new(Refused::default()) })
    }

    /// Whether the store has a line, or did not load (final review, S10: then `serve` reserves `/ota/v1`, fail closed).
    #[must_use]
    pub fn has_lines(&self) -> bool {
        self.inner.shared().served.as_ref().is_none_or(|served| !served.lines.is_empty())
    }

    /// True for `/ota/v1` and each path below `/ota/v1/`.
    #[must_use]
    pub fn handles(path: &str) -> bool {
        path == PREFIX || path.starts_with("/ota/v1/")
    }

    /// The current release of a line, for the ready line of `serve`: (update id, bundle id). Also for a retired or a
    /// closed line; none when the line is not in the index or no index is loaded.
    #[must_use]
    pub fn current(&self, channel: &Channel, platform: Platform, fingerprint: &str) -> Option<(String, String)> {
        let served = self.inner.shared().served.clone()?;
        let line = served.lines.get(&(channel.as_str().to_string(), platform, fingerprint.to_string()))?;
        Some((line.update_id.clone(), line.bundle_id.clone()))
    }

    /// Loads the index again when the generation of the store is not the one of the loaded index (a release of an
    /// operation), as a request does; with no change it loads nothing. A load that fails leaves no index (fail closed).
    pub async fn reload(&self) {
        drop(self.index().await);
    }

    /// Whether the native build `update_id` of `platform` is stale (ruling 18 of plan 4c), by the loaded index: a line
    /// of the platform holds the id in its releases and its current update is another, and no line of the platform has
    /// it as its current update. An id that no line holds (the embedded bundle of a store binary, or a pruned update) is
    /// not stale, nor is each id when no index is loaded.
    #[must_use]
    pub fn stale(&self, platform: Platform, update_id: &str) -> bool {
        let Some(served) = self.inner.shared().served.clone() else { return false };
        let mut held_as_old = false;
        for ((_, line_platform, _), line) in &served.lines {
            if *line_platform != platform {
                continue;
            }
            if line.update_id == update_id {
                return false;
            }
            held_as_old |= line.releases.iter().any(|release| release == update_id);
        }
        held_as_old
    }

    /// The index generation of the loaded index; none when no index is loaded (a test accessor).
    #[cfg(test)]
    fn loaded_generation(&self) -> Option<u64> {
        self.inner.shared().served.as_ref().map(|served| served.generation.number)
    }

    /// The answer to a request below `/ota/v1`. Each request is one `debug` line with the target `ota`: the path, the
    /// status and the length of the answer body (its `Content-Length`; 0 for HEAD and 304).
    pub async fn respond(&self, method: &Method, path: &str, headers: &HeaderMap) -> Response {
        let (response, length) = self.answer(method, path, headers).await;
        tracing::debug!(target: "ota", path = %printable(path), status = response.status().as_u16(), length, "ota request");
        response
    }

    async fn answer(&self, method: &Method, path: &str, headers: &HeaderMap) -> (Response, usize) {
        if method != Method::GET && method != Method::HEAD {
            let response = (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET, HEAD"), (header::X_CONTENT_TYPE_OPTIONS, "nosniff")])
                .into_response();
            return (response, 0);
        }
        let head = method == Method::HEAD;
        let Some(request) = parse(path) else {
            return refusal(StatusCode::BAD_REQUEST, "invalid_request", "The path of this update request is not valid.", &[], head);
        };
        let Some(loaded) = self.index().await else { return unavailable(head) };
        let key = (request.channel.as_str().to_string(), request.platform, request.fingerprint.to_string());
        if let Some(hash) = request.asset {
            let Some(file) = loaded.lines.get(&key).and_then(|line| line.assets.get(hash)) else { return no_update(head) };
            return asset(file, hash, headers, head).await;
        }
        if !loaded.platforms.contains(&(key.0.clone(), request.platform)) {
            return no_update(head);
        }
        let line = loaded.lines.get(&key).map(|line| &line.kind);
        let (manifest, etag) = match line {
            Some(LineKind::Closed) => return unavailable(head),
            Some(LineKind::Live { bytecode_version, manifest, etag })
                if bytecode_version.is_none_or(|version| version == request.bytecode_version) =>
            {
                (manifest, etag)
            }
            _ => {
                self.log_refused(request.platform, request.fingerprint, request.bytecode_version);
                let more = [
                    ("fingerprint", serde_json::json!(request.fingerprint)),
                    ("bytecodeVersion", serde_json::json!(request.bytecode_version)),
                ];
                return refusal(StatusCode::UPGRADE_REQUIRED, "update_app", UPDATE_APP_MESSAGE, &more, head);
            }
        };
        let builder = axum::http::Response::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CACHE_CONTROL, "no-cache")
            .header(header::ETAG, etag)
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
        if matches_etag(headers, etag) {
            return (builder.status(StatusCode::NOT_MODIFIED).body(Body::empty()).unwrap_or_else(|_| server_error()), 0);
        }
        let length = manifest.len();
        let builder = builder.header(header::CONTENT_LENGTH, length);
        let (body, sent) = if head { (Body::empty(), 0) } else { (Body::from(manifest.clone()), length) };
        (builder.body(body).unwrap_or_else(|_| server_error()), sent)
    }

    /// The first 426 of a (platform, fingerprint) pair since the start is one `warn` line, for at most
    /// [`MAX_REFUSAL_LOG`] pairs; then one line says that no more are logged.
    fn log_refused(&self, platform: Platform, fingerprint: &str, bytecode_version: u32) {
        let mut refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
        let pair = (platform, fingerprint.to_string());
        if refused.full || refused.pairs.contains(&pair) {
            return;
        }
        if refused.pairs.len() < MAX_REFUSAL_LOG {
            refused.pairs.insert(pair);
            tracing::warn!(
                code = "update_app",
                %platform,
                fingerprint,
                bytecode_version,
                "a binary that does not fit this server asked for an update: it needs a new version of the app"
            );
        } else {
            refused.full = true;
            tracing::warn!(limit = MAX_REFUSAL_LOG, "more refused fingerprints are not logged");
        }
    }

    /// The index to answer from, after a load when the generation file asks for one; none: fail closed (503).
    async fn index(&self) -> Option<Arc<Loaded>> {
        let inner = &self.inner;
        let file = match inner.store.generation() {
            Ok(file) => file,
            Err(error) => {
                let mut shared = inner.shared();
                if !shared.unreadable {
                    shared.unreadable = true;
                    tracing::error!(code = error.code(), reason = %printable(&error.to_string()), "the generation of the update store cannot be read: no update is offered until it reads");
                }
                return None;
            }
        };
        let ticket = {
            let mut shared = inner.shared();
            shared.unreadable = false;
            if let Some(served) = &shared.served
                && (served.generation == file || shared.file_at_load.as_ref() == Some(&file))
            {
                return Some(Arc::clone(served));
            }
            if shared.running {
                shared.pending = true;
                shared.started + 1
            } else {
                shared.running = true;
                shared.started += 1;
                ferrobase_log::spawn(run_loads(Arc::clone(inner)));
                shared.started
            }
        };
        loop {
            let ended = inner.ended.notified();
            let mut ended = std::pin::pin!(ended);
            ended.as_mut().enable();
            {
                let shared = inner.shared();
                if shared.finished >= ticket {
                    return shared.served.clone();
                }
            }
            ended.await;
        }
    }
}

/// An asset answer: a stream of blocks of the file, with its size as `Content-Length`. The file is opened before the
/// answer starts, so a sweep that deletes it does not cut the answer. A file that is gone before the open is 404
/// (review of Task 14, item 6). Final review, S6: before the answer (also for HEAD) the stamp of the opened file is
/// compared with the stamp of its verification; a file that changed is hashed again, and other bytes are 503
/// `ota_unavailable` (fail closed), with one `ERROR` line.
async fn asset(file: &AssetFile, hash: &str, headers: &HeaderMap, head: bool) -> (Response, usize) {
    let etag = HeaderValue::from_str(&format!("\"{hash}\"")).unwrap_or_else(|_| HeaderValue::from_static("\"\""));
    let builder = axum::http::Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
        .header(header::ETAG, &etag)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    if matches_etag(headers, &etag) {
        return (builder.status(StatusCode::NOT_MODIFIED).body(Body::empty()).unwrap_or_else(|_| server_error()), 0);
    }
    let shown = || printable(&file.path.display().to_string());
    let mut opened = match tokio::fs::File::open(&file.path).await {
        Ok(opened) => opened,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            tracing::warn!(file = %shown(), "an asset of the update store is gone (a sweep)");
            return no_update(head);
        }
        Err(error) => {
            tracing::error!(file = %shown(), %error, "an asset of the update store cannot be read");
            return (server_error(), 0);
        }
    };
    match unchanged(&mut opened, file).await {
        Ok(true) => {}
        Ok(false) => {
            tracing::error!(
                file = %shown(),
                "an asset of the update store changed after its verification: it is not served until the store is repaired"
            );
            return unavailable(head);
        }
        Err(error) => {
            tracing::error!(file = %shown(), %error, "an asset of the update store cannot be read");
            return (server_error(), 0);
        }
    }
    let size = file.size;
    let builder = builder.header(header::CONTENT_LENGTH, size);
    if head {
        return (builder.body(Body::empty()).unwrap_or_else(|_| server_error()), 0);
    }
    let blocks = futures_util::stream::unfold(Some(opened), |state| async move {
        let mut opened = state?;
        let mut block = vec![0u8; BLOCK];
        match opened.read(&mut block).await {
            Ok(0) => None,
            Ok(read) => {
                block.truncate(read);
                Some((Ok::<_, std::io::Error>(Bytes::from(block)), Some(opened)))
            }
            // After an error the stream ends: the connection breaks, as the length is not reached.
            Err(error) => Some((Err(error), None)),
        }
    });
    let length = usize::try_from(size).unwrap_or(usize::MAX);
    (builder.body(Body::from_stream(blocks)).unwrap_or_else(|_| server_error()), length)
}

/// Whether the opened asset file still has the bytes of its verification: its stamp is the stamp of the verification,
/// or (a write or a replacement since then) its bytes have the SHA-256 again. The file is at its start after the call.
async fn unchanged(opened: &mut tokio::fs::File, file: &AssetFile) -> std::io::Result<bool> {
    use sha2::Digest;
    use tokio::io::AsyncSeekExt;
    if Stamp::of(&opened.metadata().await?) == file.stamp {
        return Ok(true);
    }
    let mut hasher = sha2::Sha256::new();
    let mut block = vec![0u8; BLOCK];
    loop {
        let read = opened.read(&mut block).await?;
        if read == 0 {
            break;
        }
        hasher.update(&block[..read]);
    }
    opened.seek(std::io::SeekFrom::Start(0)).await?;
    Ok(hex(&hasher.finalize()) == file.sha256)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// An update of the store, verified (the files of its `native.json`, its `manifest.json`), and refused when it is
/// plain JavaScript without `plain_js`. An update of this load is not verified again. An update of `cache` (the last
/// good load) is kept when the stamp of each of its files is the stamp of its verification; a file whose stamp changed
/// is hashed again, and other bytes do not verify (final review, S6).
fn verified(
    store: &Store,
    id: &str,
    plain_js: PlainJs,
    cache: &Loaded,
    this_load: &HashMap<String, Arc<Verified>>,
) -> Result<Arc<Verified>, OtaError> {
    if let Some(verified) = this_load.get(id) {
        return Ok(Arc::clone(verified));
    }
    if let Some(verified) = cache.verified.get(id) {
        return still_verified(store, id, verified);
    }
    let dir = store.update_dir(id);
    // The stamps before the hashes: a write during the verification changes the stamp, so the next check hashes the
    // file again. The list of files comes from `native.json`, which the verification then reads again.
    let listed: Vec<(String, Option<std::fs::Metadata>)> = std::fs::read_to_string(dir.join("native.json"))
        .ok()
        .and_then(|text| ferrobase_json::from_str::<NativeManifest>(&text).ok())
        .map_or_else(Vec::new, |native| {
            native.files.keys().map(|path| (path.clone(), std::fs::symlink_metadata(dir.join(path)).ok())).collect()
        });
    let (native, manifest) = store.verify_update(id)?;
    if native.launch == "bundle.js" && plain_js == PlainJs::Refuse {
        return Err(OtaError::PlainJsRefused { dir });
    }
    let stamps: HashMap<String, Stamp> = listed.into_iter().filter_map(|(path, meta)| Some((path, Stamp::of(&meta?)))).collect();
    if native.files.keys().any(|path| !stamps.contains_key(path)) {
        return Err(OtaError::StoreInvalid { dir, reason: "a file changed while it was verified".into() });
    }
    Ok(Arc::new(Verified { native, manifest: Bytes::from(manifest), stamps }))
}

/// A verified update of the last load, after a check of the stamp of each of its files (final review, S6).
fn still_verified(store: &Store, id: &str, verified: &Arc<Verified>) -> Result<Arc<Verified>, OtaError> {
    let dir = store.update_dir(id);
    let invalid = |reason: String| OtaError::StoreInvalid { dir: dir.clone(), reason };
    let mut stamps = verified.stamps.clone();
    let mut changed = false;
    for (path, entry) in &verified.native.files {
        let file = dir.join(path);
        let meta = std::fs::symlink_metadata(&file).map_err(|error| invalid(format!("{path}: {error}")))?;
        let stamp = Stamp::of(&meta);
        if verified.stamps.get(path) == Some(&stamp) {
            continue;
        }
        // The stamp before the hash, as at the verification.
        if !meta.is_file() {
            return Err(invalid(format!("{path} is no longer a regular file")));
        }
        let (size, found) = std::fs::File::open(&file)
            .and_then(|mut opened| {
                use sha2::Digest;
                use std::io::Read as _;
                // sha2 0.11 has no `io::Write`: the file goes through the hasher in blocks.
                let mut hasher = sha2::Sha256::new();
                let mut block = vec![0_u8; 64 * 1024];
                let mut size = 0_u64;
                loop {
                    let read = opened.read(&mut block)?;
                    if read == 0 {
                        break;
                    }
                    hasher.update(&block[..read]);
                    size = size.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
                }
                Ok((size, hex(&hasher.finalize())))
            })
            .map_err(|error| invalid(format!("{path}: {error}")))?;
        if size != entry.bytes || found != entry.sha256 {
            return Err(invalid(format!(
                "{path} changed after its verification: its sha256 is {found}, and native.json says {}",
                entry.sha256
            )));
        }
        stamps.insert(path.clone(), stamp);
        changed = true;
    }
    if !changed {
        return Ok(Arc::clone(verified));
    }
    Ok(Arc::new(Verified { native: verified.native.clone(), manifest: verified.manifest.clone(), stamps }))
}

/// The file `generation` and the loaded index of `store`, with its own generation. Only an index that does not read
/// fails the load; each line is checked on its own ([`line_state`]).
fn build(store: &Store, plain_js: PlainJs, cache: &Loaded) -> (Result<Generation, OtaError>, Result<Loaded, OtaError>) {
    load_hold(store.root());
    // One shared lock over the read of the file `generation` (final review, S7), the read of the index and the
    // verification of its updates: no change comes between.
    let mut file = None;
    let built = store.read_index_lenient_with(|index, damaged| {
        file = Some(store.generation());
        Ok(build_from(store, plain_js, cache, &index, &damaged))
    });
    // An index that did not read: the file only names the failure in the log.
    let file = file.unwrap_or_else(|| store.generation());
    (file, built)
}

fn build_from(store: &Store, plain_js: PlainJs, cache: &Loaded, index: &Index, damaged: &[Damage]) -> Loaded {
    let mut loaded = Loaded { generation: index.generation_pair(), ..Loaded::default() };
    for (channel, platforms) in &index.channels {
        for (platform_name, lines) in platforms {
            // `read_index` checked each key.
            let Ok(platform) = platform_name.parse::<Platform>() else { continue };
            loaded.platforms.insert((channel.clone(), platform));
            for (fingerprint, line) in lines {
                let at = LineAt { channel, platform, fingerprint, damaged };
                let state = line_state(store, plain_js, cache, &mut loaded.verified, &at, line);
                loaded.lines.insert((channel.clone(), platform, fingerprint.clone()), state);
            }
        }
    }
    loaded
}

/// Where a line is, and the damaged releases of the index.
struct LineAt<'a> {
    channel: &'a str,
    platform: Platform,
    fingerprint: &'a str,
    damaged: &'a [Damage],
}

impl LineAt<'_> {
    /// The damage of the release `id` of this line, if any.
    fn damage(&self, id: &str) -> Option<&Damage> {
        self.damaged.iter().find(|damage| {
            damage.channel == self.channel
                && damage.platform == self.platform
                && damage.fingerprint == self.fingerprint
                && damage.update_id == id
        })
    }
}

/// The state of one line: retired (not verified), live, or closed with one `ERROR` line.
fn line_state(
    store: &Store,
    plain_js: PlainJs,
    cache: &Loaded,
    this_load: &mut HashMap<String, Arc<Verified>>,
    at: &LineAt<'_>,
    line: &Line,
) -> LineState {
    let bundle_id = line.releases.iter().find(|release| release.update_id == line.current).map(|release| release.bundle_id.clone());
    let releases: Vec<String> = line.releases.iter().map(|release| release.update_id.clone()).collect();
    let state = |kind, assets| LineState {
        kind,
        update_id: line.current.clone(),
        bundle_id: bundle_id.clone().unwrap_or_default(),
        releases: releases.clone(),
        assets,
    };
    if !line.active {
        return state(LineKind::Retired, HashMap::new());
    }
    match live_line(store, plain_js, cache, this_load, at, line) {
        Ok((kind, assets)) => state(kind, assets),
        Err(error) => {
            tracing::error!(
                code = error.code(),
                channel = at.channel,
                platform = %at.platform,
                fingerprint = at.fingerprint,
                update_id = %line.current,
                reason = %printable(&error.to_string()),
                "a line of the update store offers no update: its current release does not verify"
            );
            state(LineKind::Closed, HashMap::new())
        }
    }
}

/// An active line: its record (iOS), its current release (which must verify and fit the record), and the assets of
/// each release that verifies. A release before the current one that does not verify or fit is one `ERROR` line, and
/// its assets are not served.
fn live_line(
    store: &Store,
    plain_js: PlainJs,
    cache: &Loaded,
    this_load: &mut HashMap<String, Arc<Verified>>,
    at: &LineAt<'_>,
    line: &Line,
) -> Result<(LineKind, Assets), OtaError> {
    // Only iOS has link-set records (Android has no link set).
    let record = if at.platform == Platform::Ios {
        Some(store.ios_binary(at.fingerprint)?.ok_or_else(|| OtaError::IosRecordMissing { fingerprint: at.fingerprint.to_string() })?)
    } else {
        None
    };
    let check = |id: &str, this_load: &mut HashMap<String, Arc<Verified>>| -> Result<Arc<Verified>, OtaError> {
        if let Some(damage) = at.damage(id) {
            return Err(OtaError::StoreInvalid { dir: store.update_dir(id), reason: damage.reason.clone() });
        }
        let verified = verified(store, id, plain_js, cache, this_load)?;
        this_load.insert(id.to_string(), Arc::clone(&verified));
        if let Some(record) = &record {
            let used = verified
                .native
                .ios_link_set
                .as_ref()
                .ok_or_else(|| OtaError::StoreInvalid { dir: store.update_dir(id), reason: "its native.json has no iosLinkSet".into() })?;
            check_linked(record, used).map_err(OtaError::LinkSet)?;
        }
        Ok(verified)
    };
    let current = check(&line.current, this_load)?;
    let mut assets = HashMap::new();
    for release in &line.releases {
        let id = &release.update_id;
        let verified = if *id == line.current {
            Arc::clone(&current)
        } else {
            match check(id, this_load) {
                Ok(verified) => verified,
                Err(error) => {
                    tracing::error!(
                        code = error.code(),
                        channel = at.channel,
                        platform = %at.platform,
                        fingerprint = at.fingerprint,
                        update_id = %id,
                        reason = %printable(&error.to_string()),
                        "an earlier release of a line does not verify: its files are not served"
                    );
                    continue;
                }
            }
        };
        for (path, entry) in &verified.native.files {
            let hash = asset_hash(&entry.sha256).ok_or_else(|| OtaError::StoreInvalid {
                dir: store.update_dir(id),
                reason: format!("the SHA-256 of {path} has another form"),
            })?;
            let stamp = verified.stamps.get(path).copied().ok_or_else(|| OtaError::StoreInvalid {
                dir: store.update_dir(id),
                reason: format!("{path} has no stamp of its verification"),
            })?;
            let file = AssetFile { path: store.update_dir(id).join(path), size: entry.bytes, stamp, sha256: entry.sha256.clone() };
            assets.insert(hash, file);
        }
    }
    let etag = HeaderValue::from_str(&format!("\"{}\"", line.current))
        .map_err(|error| OtaError::StoreInvalid { dir: store.root().join("index.json"), reason: error.to_string() })?;
    let kind = LineKind::Live { bytecode_version: current.native.bytecode_version, manifest: current.manifest.clone(), etag };
    Ok((kind, assets))
}

/// A hook of the unit tests: a load of the store at the path reports that it started and waits until the test lets it
/// go. Only a load of that store takes the hold, so a test that runs beside it is not held.
#[cfg(test)]
type LoadHold = (PathBuf, std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);

#[cfg(test)]
static LOAD_HOLD: Mutex<Vec<LoadHold>> = Mutex::new(Vec::new());

#[cfg(test)]
fn load_hold(root: &Path) {
    let hold = {
        let mut holds = LOAD_HOLD.lock().unwrap_or_else(PoisonError::into_inner);
        holds.iter().position(|(at, ..)| at == root).map(|index| holds.remove(index))
    };
    if let Some((_, held, release)) = hold {
        let _ = held.send(());
        let _ = release.recv();
    }
}

#[cfg(not(test))]
fn load_hold(_root: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty index of `generation` in the store of `data`, and its generation file.
    fn write_index(data: &Path, generation: u64) {
        let root = data.join("ota");
        std::fs::create_dir_all(&root).unwrap();
        let nonce = format!("{generation:016x}");
        let index = serde_json::json!({"formatVersion": 1, "generation": generation, "nonce": nonce, "channels": {}});
        std::fs::write(root.join("index.json"), serde_json::to_string_pretty(&index).unwrap()).unwrap();
        std::fs::write(root.join("generation"), format!("{generation} {nonce}\n")).unwrap();
    }

    /// An index of `generation` whose lines (inactive: a load does not verify them) are `(channel, platform, current,
    /// releases)`, on one fingerprint.
    fn write_lines(data: &Path, generation: u64, lines: &[(&str, &str, &str, &[&str])]) {
        let mut channels = serde_json::Map::new();
        for (channel, platform, current, releases) in lines {
            let releases: Vec<serde_json::Value> = releases
                .iter()
                .map(|id| serde_json::json!({"updateId": id, "bundleId": "0".repeat(20), "releasedAt": "2026-12-07T09:30:00Z", "source": "serve"}))
                .collect();
            let line = serde_json::json!({"active": false, "current": current, "releases": releases});
            channels.insert((*channel).to_string(), serde_json::json!({ *platform: { "1".repeat(20): line } }));
        }
        let root = data.join("ota");
        std::fs::create_dir_all(&root).unwrap();
        let nonce = format!("{generation:016x}");
        let index = serde_json::json!({"formatVersion": 1, "generation": generation, "nonce": nonce, "channels": channels});
        std::fs::write(root.join("index.json"), serde_json::to_string_pretty(&index).unwrap()).unwrap();
        std::fs::write(root.join("generation"), format!("{generation} {nonce}\n")).unwrap();
    }

    /// Ruling 18 of plan 4c: an update id is stale when a line of its platform holds it as an older release, and no line
    /// of the platform has it as its current update; an unknown id, and an id of another platform, are not stale. The
    /// check reads the loaded index: a release of another process is seen after [`OtaService::reload`].
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_native_build_is_stale_only_when_the_store_holds_it_as_an_older_release() {
        let (old, new, unknown) = ("a".repeat(32), "b".repeat(32), "c".repeat(32));
        let data = ferrobase_testlog::private_tempdir();
        std::fs::set_permissions(data.path(), std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        write_lines(data.path(), 1, &[("production", "ios", &old, &[&old])]);
        let service = OtaService::load(data.path(), PlainJs::Refuse);
        assert!(!service.stale(Platform::Ios, &old), "the current update");
        write_lines(data.path(), 2, &[("production", "ios", &new, &[&old, &new])]);
        assert!(!service.stale(Platform::Ios, &old), "the loaded index is the one of before the reload");
        service.reload().await;
        assert!(service.stale(Platform::Ios, &old), "an older release of the line");
        assert!(!service.stale(Platform::Ios, &new), "the current update");
        assert!(!service.stale(Platform::Ios, &unknown), "an update that the store never had");
        assert!(!service.stale(Platform::Android, &old), "a platform with no line");
        // The current update of another line of the platform is not stale.
        write_lines(data.path(), 3, &[("production", "ios", &new, &[&old, &new]), ("staging", "ios", &old, &[&old])]);
        service.reload().await;
        assert!(!service.stale(Platform::Ios, &old), "the current update of the staging line");
    }

    /// Review of Task 14, item 5: a load runs on its own, so a request that is dropped while its load runs (a client
    /// that closes its connection) does not stop the load; the next request is answered from the new index.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_request_that_is_dropped_does_not_stop_its_load() {
        let data = ferrobase_testlog::private_tempdir();
        write_index(data.path(), 1);
        let service = OtaService::load(data.path(), PlainJs::Refuse);
        assert_eq!(service.loaded_generation(), Some(1));
        write_index(data.path(), 2);
        let (held_sender, held) = std::sync::mpsc::channel();
        let (release, release_receiver) = std::sync::mpsc::channel();
        LOAD_HOLD.lock().unwrap().push((data.path().join("ota"), held_sender, release_receiver));
        let path = format!("/ota/v1/production/hbc-99/android/{}/manifest.json", "0".repeat(20));
        let first = Arc::clone(&service);
        let first_path = path.clone();
        let request = ferrobase_log::spawn(async move { first.respond(&Method::GET, &first_path, &HeaderMap::new()).await.status() });
        ferrobase_log::spawn_blocking(move || held.recv().unwrap()).await.unwrap();
        request.abort();
        assert!(request.await.is_err(), "the request was dropped while its load ran");
        release.send(()).unwrap();
        let status = service.respond(&Method::GET, &path, &HeaderMap::new()).await.status();
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(service.loaded_generation(), Some(2), "the load of the dropped request was kept");
    }

    /// Final review, S7: a load reads the file `generation` under the shared lock, with the index: a change between the
    /// two reads cannot give a load the file of one change and the index of another.
    #[test]
    fn a_load_reads_the_generation_file_with_the_index() {
        let data = ferrobase_testlog::private_tempdir();
        write_index(data.path(), 1);
        let service = OtaService::load(data.path(), PlainJs::Refuse);
        let (held_sender, held) = std::sync::mpsc::channel();
        let (release, release_receiver) = std::sync::mpsc::channel();
        LOAD_HOLD.lock().unwrap().push((data.path().join("ota"), held_sender, release_receiver));
        let inner = Arc::clone(&service.inner);
        let load = ferrobase_log::spawn_thread(move || inner.load_now());
        held.recv().unwrap();
        // A change while the load waits for its lock.
        write_index(data.path(), 2);
        release.send(()).unwrap();
        load.join().unwrap();
        let shared = service.inner.shared();
        assert_eq!(shared.served.as_ref().map(|served| served.generation.number), Some(2));
        assert_eq!(shared.file_at_load.as_ref().map(|file| file.number), Some(2), "the file of the loaded index");
    }

    #[test]
    fn a_path_matches_only_the_patterns_of_section_7() {
        let fp = "5e9a21c0075632d98638";
        let hash = "A".repeat(43);
        let manifest = format!("/ota/v1/production/hbc-99/ios/{fp}/manifest.json");
        let request = parse(&manifest).unwrap();
        assert_eq!(
            (request.channel.as_str(), request.bytecode_version, request.platform, request.asset),
            ("production", 99, Platform::Ios, None)
        );
        let asset = format!("/ota/v1/a-1/hbc-12345/android/{fp}/assets/{hash}");
        assert_eq!(parse(&asset).unwrap().asset, Some(hash.as_str()));
        assert_eq!(parse(&format!("/ota/v1/production/hbc-0/ios/{fp}/manifest.json")).unwrap().bytecode_version, 0);
        for bad in [
            format!("/ota/v1/production/hbc-99/ios/{fp}/manifest.json/"),
            format!("/ota/v1//hbc-99/ios/{fp}/manifest.json"),
            format!("/ota/v1/production/hbc-/ios/{fp}/manifest.json"),
            format!("/ota/v1/production/HBC-99/ios/{fp}/manifest.json"),
            format!("/ota/v1/production/hbc-99/iOS/{fp}/manifest.json"),
            format!("/ota/v1/production/hbc-099/ios/{fp}/manifest.json"),
            format!("/ota/v1/production/hbc-00/ios/{fp}/manifest.json"),
            format!("/ota/v1/production/hbc-99/ios/{fp}/assets/{}", "A".repeat(44)),
            format!("/ota/v1/production/hbc-99/ios/{fp}/assets/{}=", "A".repeat(42)),
            format!("/ota/v2/production/hbc-99/ios/{fp}/manifest.json"),
        ] {
            assert!(parse(&bad).is_none(), "{bad}");
        }
        assert!(OtaService::handles("/ota/v1") && OtaService::handles("/ota/v1/x") && !OtaService::handles("/ota/v10"));
    }
}
