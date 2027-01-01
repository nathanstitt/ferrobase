//! A fake npm registry for tests (feature `test-support`; plan 4g, ruling 26): an HTTP server on `127.0.0.1:0` that
//! serves packuments and tarballs made by the test.
//!
//! A tarball is made by [`tgz`] (mtime 0, mode 0644, uid and gid 0, no user name, a gzip header with mtime 0 and no
//! file name), so equal inputs give equal bytes and equal integrity. The fake records each request: the path, and
//! whether the expected `Authorization` came or any `Authorization` came. It never records or logs a header value.
//! Each helper panics when a part does not work: it is a test helper.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};
use tokio::sync::{Notify, oneshot};

use super::{Integrity, NpmName};
pub use crate::npm::rawtar::{RawEntry, raw_tgz, tgz};

/// One version that the fake serves. The packument and the tarball are made from it.
#[derive(Debug, Clone, Default)]
pub struct FakeVersion {
    /// The version text.
    pub version: String,
    /// The files of the tarball, as paths below `package/`.
    pub files: Vec<(String, Vec<u8>)>,
    /// `dependencies`: name and range.
    pub dependencies: Vec<(String, String)>,
    /// `optionalDependencies`.
    pub optional_dependencies: Vec<(String, String)>,
    /// `peerDependencies`.
    pub peer_dependencies: Vec<(String, String)>,
    /// The names of `peerDependenciesMeta` with `optional: true`.
    pub optional_peers: Vec<String>,
    /// `bundleDependencies`.
    pub bundled: Vec<String>,
    /// `os`.
    pub os: Vec<String>,
    /// `cpu`.
    pub cpu: Vec<String>,
    /// `deprecated`.
    pub deprecated: Option<String>,
    /// `hasInstallScript`.
    pub has_install_script: bool,
    /// `Some`: the packument gives this SRI text in place of the real one (a wrong value, `sha1-…` only, `""`).
    pub integrity_override: Option<String>,
    /// `Some`: the tarball route serves these bytes in place of `tgz(files)`.
    pub tarball_override: Option<Vec<u8>>,
}

impl FakeVersion {
    /// The bytes of the tarball route of this version (before `replace_tarball`).
    fn tarball_bytes(&self) -> Vec<u8> {
        self.tarball_override.clone().unwrap_or_else(|| tgz(&self.files))
    }
}

/// One package that the fake serves.
#[derive(Debug, Clone, Default)]
pub struct FakePackage {
    /// The npm name.
    pub name: String,
    /// The versions, in the order of the packument.
    pub versions: Vec<FakeVersion>,
    /// The dist-tags. With no `latest`, the last version is `latest`.
    pub dist_tags: Vec<(String, String)>,
    /// The tarball URL base: `None` is the fake itself; `Some(url)` another origin (a second fake, or any URL text).
    pub tarball_base: Option<String>,
}

/// One request that the fake got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeRequest {
    /// The path, as sent (percent-encoded), with no query.
    pub path: String,
    /// True when the request had `Authorization: Bearer <the token of the fake>`.
    pub authorized: bool,
    /// True when the request had an `Authorization` header.
    pub any_authorization: bool,
}

/// The answer of a held path waits until `release` (pre-flight F16).
pub struct HoldGate {
    release: oneshot::Sender<()>,
    reached: Arc<Notify>,
}

impl HoldGate {
    /// Lets the held answer go.
    pub fn release(self) {
        // The request may have ended (its client dropped): then no one waits.
        let _ = self.release.send(());
    }

    /// Waits until a request of the held path has come and waits for the release.
    pub async fn reached(&self) {
        self.reached.notified().await;
    }
}

/// A held path: the end of the gate and the event of the arrival.
pub(crate) struct Hold {
    release: oneshot::Receiver<()>,
    reached: Arc<Notify>,
}

impl Hold {
    /// A gate and its held end.
    pub(crate) fn new() -> (HoldGate, Hold) {
        let (sender, receiver) = oneshot::channel();
        let reached = Arc::new(Notify::new());
        (HoldGate { release: sender, reached: reached.clone() }, Hold { release: receiver, reached })
    }

    /// Tells the gate that a request came, and waits for the release.
    pub(crate) async fn wait(self) {
        self.reached.notify_one();
        // A dropped gate lets the answer go too.
        let _ = self.release.await;
    }
}

#[derive(Default)]
struct Inner {
    packages: BTreeMap<String, FakePackage>,
    requests: Vec<FakeRequest>,
    answers: BTreeMap<String, u16>,
    holds: BTreeMap<String, Hold>,
    replaced: BTreeMap<(String, String), Vec<u8>>,
    /// The recorded packuments (`start_recorded`): the bytes to serve, by npm name.
    recorded: BTreeMap<String, Vec<u8>>,
}

struct FakeState {
    url: String,
    bearer: String,
    /// True for a private registry (`start_private`): a request without the token gets 401.
    private: bool,
    inner: Mutex<Inner>,
}

impl FakeState {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The fake registry. The server stops when it drops.
pub struct FakeRegistry {
    port: u16,
    state: Arc<FakeState>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeRegistry {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl std::fmt::Debug for FakeRegistry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("FakeRegistry").field("url", &self.state.url).finish_non_exhaustive()
    }
}

impl FakeRegistry {
    /// Serves `packages` on `127.0.0.1:0` and expects the token `test-token`. Routes: `GET /<url_part>` (the packument;
    /// abbreviated JSON), `GET /-/t/<name>/<version>.tgz` (the tarball), `GET /-/redirect?to=<path or url>` (302).
    pub async fn start(packages: Vec<FakePackage>) -> FakeRegistry {
        FakeRegistry::start_with_token(packages, "test-token").await
    }

    /// As `start`, with the expected token `token`.
    pub async fn start_with_token(packages: Vec<FakePackage>, token: &str) -> FakeRegistry {
        FakeRegistry::start_with(packages, token, false).await
    }

    /// As `start`, but a request that has not the token `test-token` gets 401, as a private registry answers.
    pub async fn start_private(packages: Vec<FakePackage>) -> FakeRegistry {
        FakeRegistry::start_with(packages, "test-token", true).await
    }

    async fn start_with(packages: Vec<FakePackage>, token: &str, private: bool) -> FakeRegistry {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.expect("a port for the fake registry");
        let port = listener.local_addr().expect("the address of the fake registry").port();
        let state = Arc::new(FakeState {
            url: format!("http://127.0.0.1:{port}/"),
            bearer: format!("Bearer {token}"),
            private,
            inner: Mutex::new(Inner::default()),
        });
        let registry = FakeRegistry { port, state: state.clone(), task: ferrobase_spawn::spawn(serve(listener, state)) };
        for package in packages {
            registry.publish(package);
        }
        registry
    }

    /// Serves the packuments and tarballs that `examples/record_npm.rs` recorded in `dir`, beside the packages `extra`
    /// that the test made (pre-flight F16). Each `<url_part>.json` of `dir` is served as it is, but for the tarball URL
    /// of each version, which is the route of this fake; each `tarballs/<dir_part>-<version>.tgz` is served as it is.
    /// A package of `extra` with the name of a recorded package is not served.
    pub async fn start_recorded(dir: &Path, extra: Vec<FakePackage>) -> FakeRegistry {
        let registry = FakeRegistry::start(extra).await;
        let url = registry.url();
        let mut state = registry.state.inner();
        for file in json_files(dir) {
            let (name, versions, bytes) = recorded_packument(&file, &url);
            for version in versions {
                let tarball = dir.join("tarballs").join(format!("{}-{version}.tgz", name.dir_part()));
                // A version that the packument lists and the recorder did not read has no tarball: it is a 404.
                if let Ok(bytes) = fs::read(&tarball) {
                    state.replaced.insert((name.as_str().to_string(), version), bytes);
                }
            }
            state.recorded.insert(name.as_str().to_string(), bytes);
        }
        drop(state);
        registry
    }

    /// `http://127.0.0.1:<port>/`.
    #[must_use]
    pub fn url(&self) -> String {
        self.state.url.clone()
    }

    /// The port.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The requests so far, in order.
    #[must_use]
    pub fn requests(&self) -> Vec<FakeRequest> {
        self.state.inner().requests.clone()
    }

    /// From now on, each request of `path` gets `status` with an empty body.
    pub fn answer(&self, path: &str, status: u16) {
        self.state.inner().answers.insert(path.to_string(), status);
    }

    /// Adds versions and tags at run time (pre-flight F15): a version of the same text is replaced, a tag of the same
    /// name moves, and `tarball_base` is set when it is `Some`.
    pub fn publish(&self, package: FakePackage) {
        let mut inner = self.state.inner();
        let Some(known) = inner.packages.get_mut(&package.name) else {
            inner.packages.insert(package.name.clone(), package);
            return;
        };
        for version in package.versions {
            match known.versions.iter_mut().find(|old| old.version == version.version) {
                Some(old) => *old = version,
                None => known.versions.push(version),
            }
        }
        for (tag, version) in package.dist_tags {
            match known.dist_tags.iter_mut().find(|(old, _)| *old == tag) {
                Some(old) => old.1 = version,
                None => known.dist_tags.push((tag, version)),
            }
        }
        if package.tarball_base.is_some() {
            known.tarball_base = package.tarball_base;
        }
    }

    /// Replaces the bytes that the tarball route of (name, version) serves; the packument keeps its integrity.
    pub fn replace_tarball(&self, name: &str, version: &str, bytes: Vec<u8>) {
        self.state.inner().replaced.insert((name.to_string(), version.to_string()), bytes);
    }

    /// The next answer of `path` waits until the gate is released (pre-flight F16).
    #[must_use]
    pub fn hold(&self, path: &str) -> HoldGate {
        let (gate, hold) = Hold::new();
        self.state.inner().holds.insert(path.to_string(), hold);
        gate
    }
}

async fn serve(listener: tokio::net::TcpListener, state: Arc<FakeState>) {
    let app = Router::new().fallback(answer).with_state(state);
    let _ = axum::serve(listener, app).await;
}

async fn answer(State(state): State<Arc<FakeState>>, request: Request) -> Response {
    let path = request.uri().path().to_string();
    let query = request.uri().query().map(str::to_string);
    let authorization = request.headers().get(header::AUTHORIZATION);
    let record = FakeRequest {
        path: path.clone(),
        authorized: authorization.is_some_and(|value| value.as_bytes() == state.bearer.as_bytes()),
        any_authorization: authorization.is_some(),
    };
    let refused = state.private && !record.authorized;
    let hold = {
        let mut inner = state.inner();
        inner.requests.push(record);
        inner.holds.remove(&path)
    };
    if refused {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if let Some(hold) = hold {
        hold.wait().await;
    }
    let fixed = state.inner().answers.get(&path).copied();
    if let Some(status) = fixed {
        return StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR).into_response();
    }
    if path == "/-/redirect" {
        return redirect(query.as_deref());
    }
    if let Some(rest) = path.strip_prefix("/-/t/") {
        return tarball(&state, rest);
    }
    packument(&state, &path)
}

fn redirect(query: Option<&str>) -> Response {
    let to = query
        .and_then(|query| url::form_urlencoded::parse(query.as_bytes()).find(|(key, _)| key == "to").map(|(_, value)| value.into_owned()));
    let Some(location) = to.and_then(|to| HeaderValue::from_str(&to).ok()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let mut response = StatusCode::FOUND.into_response();
    response.headers_mut().insert(header::LOCATION, location);
    response
}

fn tarball(state: &FakeState, rest: &str) -> Response {
    let Some((name, file)) = rest.rsplit_once('/') else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(version) = file.strip_suffix(".tgz") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let inner = state.inner();
    let bytes = match inner.replaced.get(&(name.to_string(), version.to_string())) {
        Some(bytes) => Some(bytes.clone()),
        None => inner
            .packages
            .get(name)
            .and_then(|package| package.versions.iter().find(|known| known.version == version))
            .map(FakeVersion::tarball_bytes),
    };
    match bytes {
        Some(bytes) => ([(header::CONTENT_TYPE, "application/octet-stream")], Body::from(bytes)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The `*.json` files of `dir`, in name order.
fn json_files(dir: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(dir).unwrap_or_else(|error| panic!("{}: {error}", dir.display()));
    let mut files: Vec<PathBuf> = entries
        .map(|entry| entry.unwrap_or_else(|error| panic!("{}: {error}", dir.display())).path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .collect();
    files.sort();
    files
}

/// The name, the version texts and the bytes to serve of a recorded packument: the file as it is, with `dist.tarball` of
/// each version set to the route of the fake at `url`.
fn recorded_packument(file: &Path, url: &str) -> (NpmName, Vec<String>, Vec<u8>) {
    let bytes = fs::read(file).unwrap_or_else(|error| panic!("{}: {error}", file.display()));
    let mut root: Value = serde_json::from_slice(&bytes).unwrap_or_else(|error| panic!("{}: {error}", file.display()));
    let text = root.get("name").and_then(Value::as_str).unwrap_or_else(|| panic!("{} has no name", file.display())).to_string();
    let name = NpmName::parse(&text).unwrap_or_else(|error| panic!("{}: {error}", file.display()));
    let mut versions = Vec::new();
    if let Some(entries) = root.get_mut("versions").and_then(Value::as_object_mut) {
        for (version, entry) in entries {
            if let Some(dist) = entry.get_mut("dist").and_then(Value::as_object_mut) {
                dist.insert("tarball".to_string(), json!(format!("{url}-/t/{text}/{version}.tgz")));
            }
            versions.push(version.clone());
        }
    }
    let served = serde_json::to_vec(&root).unwrap_or_else(|error| panic!("{}: {error}", file.display()));
    (name, versions, served)
}

fn packument(state: &FakeState, path: &str) -> Response {
    let name = path.trim_start_matches('/').replace("%2f", "/").replace("%2F", "/");
    let inner = state.inner();
    if let Some(bytes) = inner.recorded.get(&name) {
        let headers = [(header::CONTENT_TYPE, "application/vnd.npm.install-v1+json")];
        return (headers, Body::from(bytes.clone())).into_response();
    }
    let Some(package) = inner.packages.get(&name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let base = package.tarball_base.clone().unwrap_or_else(|| state.url.clone());
    let base = if base.ends_with('/') { base } else { format!("{base}/") };
    let mut versions = Map::new();
    for version in &package.versions {
        versions.insert(version.version.clone(), version_json(&package.name, version, &base));
    }
    let mut tags: Map<String, Value> = package.dist_tags.iter().map(|(tag, version)| (tag.clone(), json!(version))).collect();
    if !tags.contains_key("latest")
        && let Some(last) = package.versions.last()
    {
        tags.insert("latest".to_string(), json!(last.version));
    }
    let body = json!({
        "name": package.name,
        "modified": "2026-01-01T00:00:00.000Z",
        "dist-tags": tags,
        "versions": versions,
    });
    ([(header::CONTENT_TYPE, "application/vnd.npm.install-v1+json")], body.to_string()).into_response()
}

fn version_json(name: &str, version: &FakeVersion, base: &str) -> Value {
    let integrity = version.integrity_override.clone().unwrap_or_else(|| Integrity::of_bytes(&version.tarball_bytes()).to_sri());
    let mut object = Map::new();
    object.insert("name".to_string(), json!(name));
    object.insert("version".to_string(), json!(version.version));
    insert_map(&mut object, "dependencies", &version.dependencies);
    insert_map(&mut object, "optionalDependencies", &version.optional_dependencies);
    insert_map(&mut object, "peerDependencies", &version.peer_dependencies);
    if !version.optional_peers.is_empty() {
        let meta: Map<String, Value> = version.optional_peers.iter().map(|peer| (peer.clone(), json!({"optional": true}))).collect();
        object.insert("peerDependenciesMeta".to_string(), Value::Object(meta));
    }
    if !version.bundled.is_empty() {
        object.insert("bundleDependencies".to_string(), json!(version.bundled));
    }
    if !version.os.is_empty() {
        object.insert("os".to_string(), json!(version.os));
    }
    if !version.cpu.is_empty() {
        object.insert("cpu".to_string(), json!(version.cpu));
    }
    if let Some(deprecated) = &version.deprecated {
        object.insert("deprecated".to_string(), json!(deprecated));
    }
    if version.has_install_script {
        object.insert("hasInstallScript".to_string(), json!(true));
    }
    object.insert("dist".to_string(), json!({"tarball": format!("{base}-/t/{name}/{}.tgz", version.version), "integrity": integrity}));
    Value::Object(object)
}

fn insert_map(object: &mut Map<String, Value>, key: &str, entries: &[(String, String)]) {
    if !entries.is_empty() {
        let map: Map<String, Value> = entries.iter().map(|(name, range)| (name.clone(), json!(range))).collect();
        object.insert(key.to_string(), Value::Object(map));
    }
}
