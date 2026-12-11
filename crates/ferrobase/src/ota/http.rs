//! The handler of `/ota/v1` (spec section 7): the manifests and the assets of the update store, from an index in
//! memory.
//!
//! The service keeps the parsed and checked index as a map from (channel, platform, fingerprint) to its line: active or
//! not, the bytecode version of the current update, the manifest bytes and their ETag, and the files of each release of
//! the line by asset hash. A request part is checked against its pattern and looked up in this map; no part is joined
//! to a directory. Before each answer the service reads the store's generation (one small file) and loads the index
//! again only when it changed (the ruling of Task 14) and is newer than the index's own generation of the loaded index
//! (review of Task 14): it then verifies each update that it did not hold, and checks each iOS update against the
//! link-set record of its fingerprint. A load that fails is one `error` line, and the old map stays until the
//! generation changes again. The start reconciles the file `generation` with the index first.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use ferrobase_build::{NativeManifest, Platform, asset_hash, check_linked};
use tokio::io::AsyncReadExt;

use super::store::{Channel, Index, OtaError, PlainJs, Store};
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

/// The prefix of each OTA path, reserved as `/ws` is.
const PREFIX: &str = "/ota/v1";
/// The size of one block of an asset answer.
const BLOCK: usize = 64 * 1024;

/// An update that the service verified, kept for the next load.
struct Verified {
    native: NativeManifest,
    manifest: Bytes,
}

/// One (channel, platform, fingerprint) line of the loaded index.
struct LineState {
    active: bool,
    /// The bytecode version of the current update; none for plain JavaScript (the test flag), which fits each `<n>`.
    bytecode_version: Option<u32>,
    update_id: String,
    bundle_id: String,
    manifest: Bytes,
    etag: HeaderValue,
    /// Each file of each release of the line, by asset hash: its path in the store and its size.
    assets: HashMap<String, (PathBuf, u64)>,
}

/// The loaded index.
#[derive(Default)]
struct Loaded {
    /// The index's own generation (review of Task 14): the file `generation` loads the index again only when it is
    /// newer, so a late file of an index that is loaded already loads nothing.
    generation: u64,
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

/// The state of the loads after the start.
struct Reload {
    /// The number of the file `generation` at the last load (or at the start): a load is tried once for each number,
    /// so a load that failed is not tried again until the number changes.
    seen: u64,
    /// The generation file could not be read at the last request (logged once).
    unreadable: bool,
}

/// The `/ota/v1` service of a data directory.
pub struct OtaService {
    store: Store,
    plain_js: PlainJs,
    loaded: Mutex<Arc<Loaded>>,
    reload: tokio::sync::Mutex<Reload>,
    refused: Mutex<Refused>,
}

impl std::fmt::Debug for OtaService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OtaService").field("store", &self.store.root()).finish_non_exhaustive()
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
    let digits = hbc.strip_prefix("hbc-").filter(|d| (1..=5).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit()))?;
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

impl OtaService {
    /// Loads the index of `<data>/ota` and verifies each update that it names, and checks each iOS update against the
    /// link-set record of its fingerprint. A store that does not exist is the empty index; nothing is written.
    ///
    /// # Errors
    ///
    /// The [`OtaError`] of the index or of the first update that does not verify (`ota_store_invalid`,
    /// `plain_js_refused` for plain JavaScript without `plain_js`, `ios_link_set_missing`, `ios_group_not_linked`, …).
    pub fn load(data: &Path, plain_js: PlainJs) -> Result<Arc<OtaService>, OtaError> {
        let store = Store::open(data);
        // Review of Task 14: a server start closes the window of a change that stopped between its two renames.
        store.reconcile_generation()?;
        let seen = store.generation()?;
        let loaded = build(&store, plain_js, &Loaded::default())?;
        Ok(Arc::new(OtaService {
            store,
            plain_js,
            loaded: Mutex::new(Arc::new(loaded)),
            reload: tokio::sync::Mutex::new(Reload { seen, unreadable: false }),
            refused: Mutex::new(Refused::default()),
        }))
    }

    /// True for `/ota/v1` and each path below `/ota/v1/`.
    #[must_use]
    pub fn handles(path: &str) -> bool {
        path == PREFIX || path.starts_with("/ota/v1/")
    }

    /// The current release of a line, for the ready line of `serve`: (update id, bundle id).
    #[must_use]
    pub fn current(&self, channel: &Channel, platform: Platform, fingerprint: &str) -> Option<(String, String)> {
        let loaded = Arc::clone(&self.loaded.lock().unwrap_or_else(PoisonError::into_inner));
        let line = loaded.lines.get(&(channel.as_str().to_string(), platform, fingerprint.to_string()))?;
        Some((line.update_id.clone(), line.bundle_id.clone()))
    }

    /// The answer to a request below `/ota/v1`. Each request is one `debug` line with the target `ota`: the path, the
    /// status and the body bytes sent.
    pub async fn respond(&self, method: &Method, path: &str, headers: &HeaderMap) -> Response {
        let (response, bytes) = self.answer(method, path, headers).await;
        tracing::debug!(target: "ota", path = %printable(path), status = response.status().as_u16(), bytes, "ota request");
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
        self.refresh().await;
        let loaded = Arc::clone(&self.loaded.lock().unwrap_or_else(PoisonError::into_inner));
        let key = (request.channel.as_str().to_string(), request.platform, request.fingerprint.to_string());
        let no_update = || refusal(StatusCode::NOT_FOUND, "no_update", NO_UPDATE_MESSAGE, &[], head);
        if let Some(hash) = request.asset {
            // An inactive line still serves its assets: a download that began can end.
            let Some((file, size)) = loaded.lines.get(&key).and_then(|line| line.assets.get(hash)) else { return no_update() };
            return asset(file, *size, hash, headers, head).await;
        }
        if !loaded.platforms.contains(&(key.0.clone(), request.platform)) {
            return no_update();
        }
        let fits = |line: &&LineState| line.active && line.bytecode_version.is_none_or(|version| version == request.bytecode_version);
        let Some(line) = loaded.lines.get(&key).filter(fits) else {
            self.log_refused(request.platform, request.fingerprint, request.bytecode_version);
            let more =
                [("fingerprint", serde_json::json!(request.fingerprint)), ("bytecodeVersion", serde_json::json!(request.bytecode_version))];
            return refusal(StatusCode::UPGRADE_REQUIRED, "update_app", UPDATE_APP_MESSAGE, &more, head);
        };
        let builder = axum::http::Response::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CACHE_CONTROL, "no-cache")
            .header(header::ETAG, &line.etag)
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
        if matches_etag(headers, &line.etag) {
            return (builder.status(StatusCode::NOT_MODIFIED).body(Body::empty()).unwrap_or_else(|_| server_error()), 0);
        }
        let length = line.manifest.len();
        let builder = builder.header(header::CONTENT_LENGTH, length);
        let (body, sent) = if head { (Body::empty(), 0) } else { (Body::from(line.manifest.clone()), length) };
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

    /// Loads the index again when the file `generation` is a number that the last load did not see, and newer than the
    /// index's own generation of the loaded index (review of Task 14).
    async fn refresh(&self) {
        let current = || self.loaded.lock().unwrap_or_else(PoisonError::into_inner).generation;
        let mut reload = self.reload.lock().await;
        let generation = match self.store.generation() {
            Ok(generation) => {
                reload.unreadable = false;
                generation
            }
            Err(error) => {
                if !reload.unreadable {
                    reload.unreadable = true;
                    tracing::error!(code = error.code(), reason = %printable(&error.to_string()), "the generation of the update store cannot be read: the server keeps the index that it has");
                }
                return;
            }
        };
        if generation == reload.seen {
            return;
        }
        reload.seen = generation;
        if generation <= current() {
            return;
        }
        let previous = Arc::clone(&self.loaded.lock().unwrap_or_else(PoisonError::into_inner));
        let store = self.store.clone();
        let plain_js = self.plain_js;
        let built = tokio::task::spawn_blocking(move || build(&store, plain_js, &previous)).await;
        match built {
            Ok(Ok(loaded)) => {
                tracing::info!(generation = loaded.generation, lines = loaded.lines.len(), "the update store changed: its index is loaded");
                *self.loaded.lock().unwrap_or_else(PoisonError::into_inner) = Arc::new(loaded);
            }
            Ok(Err(error)) => {
                tracing::error!(
                    code = error.code(),
                    reason = %printable(&error.to_string()),
                    generation,
                    "the update store changed but does not verify: the server keeps the index that it has"
                );
            }
            Err(error) => {
                tracing::error!(%error, generation, "the load of the update store stopped: the server keeps the index that it has");
            }
        }
    }
}

/// An asset answer: a stream of blocks of the file, with its size as `Content-Length`. The file is opened before the
/// answer starts, so a sweep that deletes it does not cut the answer.
async fn asset(file: &Path, size: u64, hash: &str, headers: &HeaderMap, head: bool) -> (Response, usize) {
    let etag = HeaderValue::from_str(&format!("\"{hash}\"")).unwrap_or_else(|_| HeaderValue::from_static("\"\""));
    let builder = axum::http::Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
        .header(header::ETAG, &etag)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    if matches_etag(headers, &etag) {
        return (builder.status(StatusCode::NOT_MODIFIED).body(Body::empty()).unwrap_or_else(|_| server_error()), 0);
    }
    let builder = builder.header(header::CONTENT_LENGTH, size);
    if head {
        return (builder.body(Body::empty()).unwrap_or_else(|_| server_error()), 0);
    }
    let opened = match tokio::fs::File::open(file).await {
        Ok(opened) => opened,
        Err(error) => {
            tracing::error!(file = %printable(&file.display().to_string()), %error, "an asset of the update store cannot be read");
            return (server_error(), 0);
        }
    };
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
    let sent = usize::try_from(size).unwrap_or(usize::MAX);
    (builder.body(Body::from_stream(blocks)).unwrap_or_else(|_| server_error()), sent)
}

/// An update of the store, verified (the files of its `native.json`, its `manifest.json`), and refused when it is
/// plain JavaScript without `plain_js`.
fn verify(store: &Store, id: &str, plain_js: PlainJs) -> Result<Arc<Verified>, OtaError> {
    let (native, manifest) = store.verify_update(id)?;
    if native.launch == "bundle.js" && plain_js == PlainJs::Refuse {
        return Err(OtaError::PlainJsRefused { dir: store.update_dir(id) });
    }
    Ok(Arc::new(Verified { native, manifest: Bytes::from(manifest) }))
}

/// The loaded index of `store`, with its own generation: each update that `previous` did not hold is verified, and
/// each iOS update is checked against the link-set record of its fingerprint.
fn build(store: &Store, plain_js: PlainJs, previous: &Loaded) -> Result<Loaded, OtaError> {
    // One shared lock over the read of the index and the verification of its updates: no sweep comes between.
    store.read_index_with(|index| build_from(store, plain_js, previous, &index))
}

fn build_from(store: &Store, plain_js: PlainJs, previous: &Loaded, index: &Index) -> Result<Loaded, OtaError> {
    let mut loaded = Loaded { generation: index.generation, ..Loaded::default() };
    for (channel, platforms) in &index.channels {
        for (platform_name, lines) in platforms {
            // `read_index` checked each key.
            let platform: Platform =
                platform_name.parse().map_err(|reason| OtaError::StoreInvalid { dir: store.root().join("index.json"), reason })?;
            loaded.platforms.insert((channel.clone(), platform));
            for (fingerprint, line) in lines {
                // Only iOS has link-set records (Android has no link set).
                let record = if platform == Platform::Ios {
                    Some(store.ios_binary(fingerprint)?.ok_or_else(|| OtaError::IosRecordMissing { fingerprint: fingerprint.clone() })?)
                } else {
                    None
                };
                let mut assets = HashMap::new();
                let mut current = None;
                for release in &line.releases {
                    let id = &release.update_id;
                    let verified = match previous.verified.get(id).or_else(|| loaded.verified.get(id)) {
                        Some(verified) => Arc::clone(verified),
                        None => verify(store, id, plain_js)?,
                    };
                    if let Some(record) = &record {
                        let used = verified.native.ios_link_set.as_ref().ok_or_else(|| OtaError::StoreInvalid {
                            dir: store.update_dir(id),
                            reason: "its native.json has no iosLinkSet".into(),
                        })?;
                        check_linked(record, used).map_err(OtaError::LinkSet)?;
                    }
                    for (path, entry) in &verified.native.files {
                        let hash = asset_hash(&entry.sha256).ok_or_else(|| OtaError::StoreInvalid {
                            dir: store.update_dir(id),
                            reason: format!("the SHA-256 of {path} has another form"),
                        })?;
                        assets.insert(hash, (store.update_dir(id).join(path), entry.bytes));
                    }
                    if *id == line.current {
                        current = Some(Arc::clone(&verified));
                    }
                    loaded.verified.insert(id.clone(), verified);
                }
                // `read_index` checked that `current` is in the list.
                let current = current.ok_or_else(|| OtaError::StoreInvalid {
                    dir: store.root().join("index.json"),
                    reason: format!("the current update {} is not in its list", line.current),
                })?;
                let etag = HeaderValue::from_str(&format!("\"{}\"", line.current))
                    .map_err(|error| OtaError::StoreInvalid { dir: store.root().join("index.json"), reason: error.to_string() })?;
                loaded.lines.insert(
                    (channel.clone(), platform, fingerprint.clone()),
                    LineState {
                        active: line.active,
                        bytecode_version: current.native.bytecode_version,
                        update_id: line.current.clone(),
                        bundle_id: current.native.bundle_id.clone(),
                        manifest: current.manifest.clone(),
                        etag,
                        assets,
                    },
                );
            }
        }
    }
    Ok(loaded)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        for bad in [
            format!("/ota/v1/production/hbc-99/ios/{fp}/manifest.json/"),
            format!("/ota/v1//hbc-99/ios/{fp}/manifest.json"),
            format!("/ota/v1/production/hbc-/ios/{fp}/manifest.json"),
            format!("/ota/v1/production/HBC-99/ios/{fp}/manifest.json"),
            format!("/ota/v1/production/hbc-99/iOS/{fp}/manifest.json"),
            format!("/ota/v1/production/hbc-99/ios/{fp}/assets/{}", "A".repeat(44)),
            format!("/ota/v1/production/hbc-99/ios/{fp}/assets/{}=", "A".repeat(42)),
            format!("/ota/v2/production/hbc-99/ios/{fp}/manifest.json"),
        ] {
            assert!(parse(&bad).is_none(), "{bad}");
        }
        assert!(OtaService::handles("/ota/v1") && OtaService::handles("/ota/v1/x") && !OtaService::handles("/ota/v10"));
    }
}
