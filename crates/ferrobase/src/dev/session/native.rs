//! The native engines of a dev session (spec 6 to 9 of part 5e): one `DevNative` for each `--native` platform beside
//! the web engine, its tasks in the loop, its clients, and the stock React Native paths of the router (`/status`, the
//! bundle, `/assets`, the refused paths).
//!
//! Each engine has its own build number (spec 6): the number of the session for a platform is the build number of the
//! engine that runs ([`NativeDevBundle::build`], the count of its good builds) and an offset. A new engine (a Config
//! change) starts its count again, so its offset is the number of the engine that it replaces, and a schema change with
//! no task adds 1 to the offset. So the number of a platform only grows, and the head line of a bundle has the number
//! that its `hello` is checked against.
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    net::IpAddr,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex, PoisonError, RwLock},
    task::Poll,
    time::Instant,
};

use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use ferrobase_build::{
    BYTECODE_VERSION, BundleError, CompileWatch, DevNative, Diagnostic, MissingSet, NativeDevBundle, NativeDevOptions, NativeTask,
    Platform, ReactCompiler, StyleInputs, StyleScan, UsedAssets,
    dev::{ChangeKind, ClientUpdate, FileChange, PageChange, payload_url},
    head_line, process_environment, stale_style_entries, style_module_runs_first,
};
use futures_util::{Stream, StreamExt};
use tokio::sync::{broadcast, mpsc};

use super::{DevSession, JOINED_DURING_A_BUILD, log_errors, log_warnings, page_update, write_site};
use crate::build_command::printable;
use crate::dev::classify::{Classes, LinkMap};
use crate::dev::clients::{Clients, PageState};
use crate::dev::events::{BuildState, CompilerCounts, Event, NativeReady, NativeState};
use crate::dev::frames::{ClientPlatform, ErrorBody, ErrorKind, JsUpdate, ServerFrame, page_errors};
use crate::dev::missing::{self, CaseRule};
use crate::dev::multipart::{PROGRESS_INTERVAL, boundary, multipart};
use crate::dev::native::{BundleAnswer, BundleErrorBody, STATUS_BODY, is_bundle_path, is_refused_path, plain, query_platform};
use crate::dev::native_sockets::{StartMark, StockSockets};
use crate::dev::rules::{Action, Decision, Facts, PageUpdate, decide};
use crate::dev::secret::SessionSecret;
use crate::dev::site::DevSite;
use crate::dev::symbolicate::{MAX_STACK_FRAMES, MAX_SYMBOLICATE_BODY, NativeMaps, SymbolicateGates, SymbolicateRequest, symbolicate};
use crate::static_files::{content_type, lookup_key};
#[cfg(feature = "test-support")]
use crate::test_hooks::NativeHooks;

/// The engine of each native platform of a session, shared by the loop and the router.
pub(crate) type NativeGates = Arc<BTreeMap<ClientPlatform, Arc<NativeGate>>>;

/// The order of the native tasks of one batch (spec 6 of 5e: `android`, then `ios`).
const ORDER: [ClientPlatform; 2] = [ClientPlatform::Android, ClientPlatform::Ios];

/// The query values of a production bundle that the dev server does not follow (spec 7), each with one warning for
/// each platform.
const PRODUCTION_VALUES: [&str; 3] = ["dev=false", "minify=true", "bytecode=hermes"];

/// The engine of one native platform as the router sees it. The loop holds the write lock while a task of the engine
/// runs, so a bundle request (a read) waits for the end of the task and gets the build of that task.
pub(crate) struct NativeGate {
    pub(super) state: tokio::sync::RwLock<GateState>,
}

/// What a bundle or asset request reads.
#[derive(Default)]
pub(super) struct GateState {
    /// The engine; `None` while no engine runs (a new engine whose setup failed).
    pub(super) engine: Option<DevNative>,
    /// What the session adds to the build number of the engine (the module comment).
    pub(super) offset: u64,
    /// The asset files of the last good build, by their path below `/assets/`.
    pub(super) assets: BTreeMap<String, Arc<[u8]>>,
    /// The errors of the setup of a new engine that failed: a bundle request gets them.
    pub(super) start_errors: Vec<Diagnostic>,
}

impl NativeGate {
    /// How many times the engine that runs lowered a whole chunk; 0 with no engine.
    #[cfg(feature = "test-support")]
    pub(crate) async fn lowerings(&self) -> usize {
        self.state.read().await.engine.as_ref().map_or(0, DevNative::lowerings)
    }

    /// `DevNative::hold_next_bundle` of the engine that runs; `None` with no engine.
    #[cfg(feature = "test-support")]
    pub(crate) async fn hold_next_bundle(&self) -> Option<(tokio::sync::oneshot::Receiver<u64>, tokio::sync::oneshot::Sender<()>)> {
        self.state.read().await.engine.as_ref().map(DevNative::hold_next_bundle)
    }
}

/// The loop's record of the engine of one native platform.
pub(super) struct NativeEngine {
    pub(super) gate: Arc<NativeGate>,
    platform: Platform,
    /// The number of the engine that runs in the session (`payload_url` of its patches has it).
    number: u64,
    /// The good builds of the engine that runs.
    good: u64,
    /// The offset of the build number (as in [`GateState::offset`]).
    offset: u64,
    /// The result of the first build of the session.
    first: BuildState,
    /// The errors of the last task, when it failed.
    errors: Option<Vec<Diagnostic>>,
    /// The clients of the platform got an `error` frame that no `clear` removed yet.
    error_shown: bool,
    /// A build of the platform was good (in this engine or one before it): a phone can have a bundle.
    ever_good: bool,
    /// The last task gave the first good build of the platform: each phone shows the red screen of the JSON error, so
    /// it reloads (spec 16).
    first_good: bool,
    /// The module files of the engine after its last task (the merge of a batch reads them).
    modules: BTreeSet<PathBuf>,
    /// What the failed imports of app code of the engine would read, after its last task (plan nb-g40, R2).
    missing: MissingSet,
    /// The assets that the entry reaches after the last task: a change of one of their files is work (R12).
    asset_files: UsedAssets,
}

impl NativeEngine {
    /// The build number of the session for this platform.
    fn build(&self) -> u64 {
        self.offset + self.good
    }
}

/// What the engine of one platform did for a batch.
pub(super) enum NativeWork {
    /// No task: the batch has no path that the engine gets.
    Nothing,
    /// A task ran.
    Task(Box<NativeTask>),
    /// No engine runs (the setup of a new one failed): its errors.
    Failed(Vec<Diagnostic>),
}

/// The debug fingerprint of the app for each of `platforms`. A platform whose fingerprint cannot be computed (the app
/// has no installed One, for example) has no entry and a warning in the log: its clients get no fingerprint warning. The
/// computation reads the packages of the app from disk, so it runs on a thread of its own.
pub(super) async fn debug_fingerprints(app: &Path, platforms: &[ClientPlatform]) -> BTreeMap<ClientPlatform, String> {
    let mut found = BTreeMap::new();
    for platform in platforms.iter().copied() {
        let Some(native) = platform.native() else { continue };
        let app = app.to_path_buf();
        let computed = ferrobase_log::spawn_blocking(move || ferrobase_build::debug_fingerprint(&app, native, BYTECODE_VERSION)).await;
        match computed {
            Ok(Ok(fingerprint)) => {
                found.insert(platform, fingerprint.value);
            }
            Ok(Err(error)) => {
                tracing::warn!(error = %printable(&error.to_string()), "no debug fingerprint computed for {}: a value from before stays, and with none its clients get no fingerprint warning", platform.as_str());
            }
            Err(error) => {
                tracing::warn!(error = %error, "the debug fingerprint of {} did not finish", platform.as_str());
            }
        }
    }
    found
}

/// The platforms of `native` in the order of the tasks, each one time.
///
/// # Errors
///
/// A platform that this crate does not know.
pub(super) fn platforms(native: &[Platform]) -> anyhow::Result<Vec<(ClientPlatform, Platform)>> {
    let mut known = Vec::new();
    for platform in native {
        let client = ClientPlatform::of(*platform).ok_or_else(|| anyhow::anyhow!("no native engine for the platform {platform}"))?;
        known.push(client);
    }
    Ok(ORDER.iter().filter(|platform| known.contains(platform)).filter_map(|client| Some((*client, client.native()?))).collect())
}

/// An empty gate for each of `platforms`.
pub(super) fn gates(platforms: &[(ClientPlatform, Platform)]) -> NativeGates {
    Arc::new(
        platforms
            .iter()
            .map(|(client, _)| (*client, Arc::new(NativeGate { state: tokio::sync::RwLock::new(GateState::default()) })))
            .collect(),
    )
}

/// Whether each native style module is still current (plan nb-g40, R6). The scan reads files and runs the class scan, so
/// it runs on a blocking thread, with no lock of the engine held. A scan that did not end checked no entry (as before
/// this rule: the dropped path is no work, and the task scans for itself), with a warning.
async fn stale_entries(inputs: StyleInputs) -> StyleScan {
    match ferrobase_log::spawn_blocking(move || stale_style_entries(&inputs)).await {
        Ok(scan) => scan,
        Err(error) => {
            tracing::warn!(error = %error, "the check of the native style modules did not end");
            StyleScan::default()
        }
    }
}

/// A new client id in the form of [`crate::dev::clients::is_client_id`]: 16 random bytes as lower case hex, with the
/// version and variant bits of a UUID version 4, and four hyphens.
fn client_id() -> std::io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(std::io::Error::other)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut id = String::with_capacity(36);
    for (at, byte) in bytes.iter().enumerate() {
        if matches!(at, 4 | 6 | 8 | 10) {
            id.push('-');
        }
        let _ = write!(id, "{byte:02x}");
    }
    Ok(id)
}

/// What the router needs for the native paths.
#[derive(Clone)]
pub(super) struct NativeRoutes {
    pub(super) gates: NativeGates,
    pub(super) session: String,
    pub(super) secret: Arc<SessionSecret>,
    pub(super) app: Arc<PathBuf>,
    pub(super) events: broadcast::Sender<Event>,
    /// The platforms and the production values that got their warning (spec 7: one for each).
    pub(super) warned: Arc<Mutex<BTreeSet<(ClientPlatform, &'static str)>>>,
    /// The `/message` and `/hot` sockets of the binaries (spec 16).
    pub(super) stock: Arc<StockSockets>,
    /// The maps for `/symbolicate`; the native worker adds the maps of the patches.
    pub(super) maps: Arc<Mutex<NativeMaps>>,
    /// One permit for each platform for the work of `/symbolicate`.
    pub(super) symbolicate_gates: SymbolicateGates,
    #[cfg(feature = "test-support")]
    pub(super) hooks: NativeHooks,
}

/// `response` with `Cache-Control: no-store` and the headers of the guard.
fn json_answer<T: serde::Serialize>(value: &T) -> Response {
    match serde_json::to_vec(value) {
        Ok(text) => finish(([(header::CONTENT_TYPE, "application/json")], text).into_response()),
        Err(error) => {
            tracing::error!(%error, "an answer of the dev server cannot be written as JSON");
            finish(StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
    }
}

fn finish(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    crate::dev::guard::protect(headers);
    response
}

/// The ticks of the progress parts of one multipart answer: one each [`PROGRESS_INTERVAL`], the first one interval
/// after the start.
fn interval_ticks() -> impl Stream<Item = ()> + Send + 'static {
    let start = tokio::time::Instant::now() + PROGRESS_INTERVAL;
    futures_util::stream::unfold(tokio::time::interval_at(start, PROGRESS_INTERVAL), |mut interval| async move {
        interval.tick().await;
        Some(((), interval))
    })
}

/// The items of an `mpsc` receiver as a stream.
struct Ticks(tokio::sync::mpsc::Receiver<()>);

impl Stream for Ticks {
    type Item = ();

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> Poll<Option<()>> {
        self.0.poll_recv(cx)
    }
}

/// `response` whose body calls `on_end` after its last chunk went out. A body that the client drops calls nothing.
fn on_body_end(response: Response, on_end: impl FnOnce() + Send + 'static) -> Response {
    let (parts, body) = response.into_parts();
    let mut on_end = Some(on_end);
    let end = futures_util::stream::poll_fn(move |_| {
        if let Some(on_end) = on_end.take() {
            on_end();
        }
        Poll::Ready(None)
    });
    Response::from_parts(parts, Body::from_stream(body.into_data_stream().chain(end)))
}

/// What a bundle answer that ended tells its `bundle` event: the build number and the bytes of the bundle.
type Sent = Arc<Mutex<Option<SentBundle>>>;

/// The bundle that an answer sent: its build, its size and its map (kept for `/symbolicate` when the answer ends).
struct SentBundle {
    build: u64,
    bytes: u64,
    map: Option<Arc<str>>,
}

impl NativeRoutes {
    /// The answer of a stock React Native path (spec 7), or `None` for a path that the site answers.
    pub(super) async fn answer(&self, method: &Method, uri: &Uri, headers: &HeaderMap, peer: IpAddr) -> Option<Response> {
        let path = uri.path();
        if is_refused_path(path) {
            return Some(finish(StatusCode::NOT_FOUND.into_response()));
        }
        if path == "/status" {
            let response = if self.gates.is_empty() {
                StatusCode::NOT_FOUND.into_response()
            } else {
                ([(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"))], STATUS_BODY).into_response()
            };
            return Some(finish(response));
        }
        if is_bundle_path(path) {
            if method != Method::GET && method != Method::HEAD {
                return Some(finish((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET, HEAD")]).into_response()));
            }
            return Some(self.bundle(uri.query(), headers, peer).await);
        }
        if path.starts_with("/assets/") {
            // An asset with no `platform` is of the web site (spec 7).
            let platform = query_platform(uri.query())?;
            return Some(self.asset(path, platform).await);
        }
        None
    }

    /// `POST /symbolicate` (spec 17): the frames of the request, mapped with the maps that the session kept for `peer`.
    /// A session with no native engine answers 404 (LogBox shows the raw stack). The size of the body and the count
    /// of the frames are limited; no file is read.
    pub(super) async fn symbolicate(&self, method: &Method, peer: IpAddr, body: Body) -> Response {
        let bad = |text: &str| {
            let body = serde_json::json!({ "error": text }).to_string();
            finish((StatusCode::BAD_REQUEST, [(header::CONTENT_TYPE, "application/json")], body).into_response())
        };
        if self.gates.is_empty() {
            return finish(StatusCode::NOT_FOUND.into_response());
        }
        if method != Method::POST {
            return finish((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")]).into_response());
        }
        let Ok(bytes) = axum::body::to_bytes(body, MAX_SYMBOLICATE_BODY).await else {
            return bad("the body is over 1 MiB or cannot be read");
        };
        let Ok(request) = ferrobase_json::from_slice::<SymbolicateRequest>(&bytes) else {
            return bad("the body is no JSON object with a stack of frames");
        };
        if request.stack.len() > MAX_STACK_FRAMES {
            return bad("the stack has more than 500 frames");
        }
        let maps = self.maps.clone();
        // One request of a platform at a time (Review 27): a phone that sends many stacks cannot hold many threads and
        // many copies of a large map. A peer that loaded no bundle has no map and needs no gate.
        let platform = maps.lock().unwrap_or_else(PoisonError::into_inner).last_platform(peer);
        let _turn = match platform {
            Some(platform) => self.symbolicate_gates.of(platform).acquire_owned().await.ok(),
            None => None,
        };
        // Reading a map of many megabytes is work for a thread of its own, not for the loop.
        let work = ferrobase_log::spawn_blocking(move || {
            symbolicate(request.stack, |file| maps.lock().unwrap_or_else(PoisonError::into_inner).for_frame(peer, file))
        });
        let answer = match work.await {
            Ok(answer) => answer,
            Err(error) => {
                tracing::error!(%error, "the symbolication of a stack failed");
                return finish(StatusCode::INTERNAL_SERVER_ERROR.into_response());
            }
        };
        json_answer(&answer)
    }

    /// `GET /<name>.bundle` (spec 7).
    async fn bundle(&self, query: Option<&str>, headers: &HeaderMap, peer: IpAddr) -> Response {
        let platform = match query_platform(query) {
            Some(Ok(platform)) => platform,
            Some(Err(given)) => {
                return plain(BundleAnswer::Error { status: StatusCode::BAD_REQUEST, body: BundleErrorBody::bad_platform(Some(&given)) });
            }
            None => return plain(BundleAnswer::Error { status: StatusCode::BAD_REQUEST, body: BundleErrorBody::bad_platform(None) }),
        };
        let Some(client) = ClientPlatform::of(platform) else {
            return plain(BundleAnswer::Error {
                status: StatusCode::BAD_REQUEST,
                body: BundleErrorBody::bad_platform(Some(platform.as_str())),
            });
        };
        let Some(gate) = self.gates.get(&client).cloned() else {
            return plain(BundleAnswer::Error { status: StatusCode::NOT_FOUND, body: BundleErrorBody::no_engine(platform) });
        };
        self.warn_production_values(client, query);
        // The app's native id (spec 16): a reload by `/message` goes to the sockets of the apps that asked.
        let mut app = None;
        for pair in query.unwrap_or_default().split('&') {
            if let Some(value) = pair.strip_prefix("app=") {
                self.stock.bundle_asked(platform, value);
                app.get_or_insert(value);
            }
        }
        // G81: the app is in its start from its request on, also while the request waits for a task. The mark ends the
        // start when the answer is an error, or when the request ends with no whole answer (the mark is dropped).
        let mark = Arc::new(self.stock.bundle_requested(platform, app));
        let started = Instant::now();
        let sent: Sent = Arc::default();
        let is_multipart =
            headers.get_all(header::ACCEPT).iter().any(|value| value.to_str().is_ok_and(|value| value.contains("multipart/mixed")));
        let answer = {
            let routes = self.clone();
            let sent = sent.clone();
            let mark = mark.clone();
            async move { routes.bundle_answer(&gate, platform, &mark, &sent).await }
        };
        let response = if is_multipart { self.multipart_answer(answer, mark.clone()) } else { plain(answer.await) };
        let events = self.events.clone();
        let maps = self.maps.clone();
        let authority = headers.get(header::HOST).and_then(|host| host.to_str().ok()).unwrap_or_default().to_string();
        on_body_end(response, move || {
            mark.sent();
            let taken = sent.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(SentBundle { build, bytes, map }) = taken {
                if let Some(map) = map {
                    maps.lock().unwrap_or_else(PoisonError::into_inner).served(peer, &authority, platform, build, map);
                }
                let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                // No receiver is no error.
                let _ = events.send(Event::Bundle { platform: client, build, bytes, duration_ms, multipart: is_multipart });
            }
        })
    }

    /// The multipart form of a bundle answer: the boundary, the ticks, and the check that the bundle does not hold the
    /// boundary (a part that held it would end early for React Native's reader). Each error answer of its own ends the
    /// start of `mark`, as an error of the build does.
    fn multipart_answer(&self, answer: impl Future<Output = BundleAnswer> + Send + 'static, mark: Arc<StartMark>) -> Response {
        #[cfg(feature = "test-support")]
        let (test_boundary, test_ticks) = (self.hooks.take_boundary(), self.hooks.take_ticks());
        #[cfg(not(feature = "test-support"))]
        let (test_boundary, test_ticks): (Option<String>, Option<tokio::sync::mpsc::Receiver<()>>) = (None, None);
        let drawn = match test_boundary.map_or_else(boundary, Ok) {
            Ok(drawn) => drawn,
            Err(error) => {
                tracing::error!(%error, "no multipart boundary: the random source failed");
                mark.failed();
                return finish(StatusCode::INTERNAL_SERVER_ERROR.into_response());
            }
        };
        let checked = {
            let drawn = drawn.clone();
            let mark = mark.clone();
            async move {
                match answer.await {
                    BundleAnswer::Code { head, text } if text.contains(&drawn) || head.contains(&drawn) => {
                        mark.failed();
                        let body = BundleErrorBody {
                            kind: "bundle_boundary".into(),
                            message: "The bundle text holds the boundary of its answer: load the bundle again".into(),
                            errors: Vec::new(),
                        };
                        BundleAnswer::Error { status: StatusCode::INTERNAL_SERVER_ERROR, body }
                    }
                    other => other,
                }
            }
        };
        let made = match test_ticks {
            Some(ticks) => multipart(&drawn, Ticks(ticks), checked),
            None => multipart(&drawn, interval_ticks(), checked),
        };
        made.unwrap_or_else(|error| {
            tracing::error!(%error, "the multipart answer was not made");
            mark.failed();
            finish(StatusCode::INTERNAL_SERVER_ERROR.into_response())
        })
    }

    /// The bundle of the last good build of the engine of `gate`, after the task that runs: the head line of a new
    /// client, then the lowered text; else the JSON error with 500. A good answer gives the start of `mark` its client;
    /// an error ends the start (G81, [`StockSockets::bundle_requested`]).
    async fn bundle_answer(&self, gate: &NativeGate, platform: Platform, mark: &StartMark, sent: &Sent) -> BundleAnswer {
        let failed = |errors: &[Diagnostic]| {
            mark.failed();
            BundleAnswer::Error { status: StatusCode::INTERNAL_SERVER_ERROR, body: BundleErrorBody::build_failed(errors, &self.app) }
        };
        // Review 15, item 3: the lock of the engine is held only to take a handle of the engine and its offset. A task
        // that runs holds the lock, so the request waits for its end; the lowering step runs after the lock is let go,
        // so the next task does not wait for it. A task that ends between the two raises the build that the handle
        // takes. The offset changes only with a new engine or a schema version: the number of the old handle and the
        // old offset is then older than the platform's, so a phone of that bundle gets one reload.
        let (engine, offset) = {
            let state = gate.state.read().await;
            match &state.engine {
                Some(engine) => (engine.clone(), state.offset),
                None => return failed(&state.start_errors),
            }
        };
        let client = match client_id() {
            Ok(client) => client,
            Err(error) => return failed(&[Diagnostic::new("client_id", format!("cannot make a client id: {error}"))]),
        };
        let bundle = match engine.bundle_for(&client).await {
            Ok(bundle) => bundle,
            Err(BundleError::NoGoodBuild(errors)) => return failed(&errors),
            Err(BundleError::Lower(error)) => return failed(&error.diagnostics()),
        };
        let numbered = NativeDevBundle { build: offset + bundle.build, build_text: bundle.build_text.clone(), map: bundle.map.clone() };
        let head = head_line(&self.session, &numbered, platform, &client, self.secret.expose());
        let bytes = (head.len() + numbered.build_text.len()) as u64;
        *sent.lock().unwrap_or_else(PoisonError::into_inner) = Some(SentBundle { build: numbered.build, bytes, map: numbered.map.clone() });
        mark.served(&client);
        BundleAnswer::Code { head, text: numbered.build_text }
    }

    /// One warning for each platform and each production value of `query` (spec 7). The stock iOS binary asks with
    /// `bytecode=hermes` and runs the plain text (fact N1), so that pair gets none.
    fn warn_production_values(&self, platform: ClientPlatform, query: Option<&str>) {
        let pairs: Vec<&str> = query.unwrap_or_default().split('&').collect();
        for value in PRODUCTION_VALUES {
            if !pairs.contains(&value) || (platform == ClientPlatform::Ios && value == "bytecode=hermes") {
                continue;
            }
            if self.warned.lock().unwrap_or_else(PoisonError::into_inner).insert((platform, value)) {
                tracing::warn!(
                    "a bundle request of {} has {value}; the dev server makes only a plain development bundle",
                    platform.as_str()
                );
            }
        }
    }

    /// `GET /assets/<path>?platform=<p>` (spec 7): the file of the engine of `<p>` whose path is exactly the
    /// percent-decoded path (correction 10). No file of the disk is read.
    async fn asset(&self, path: &str, platform: Result<Platform, String>) -> Response {
        let Ok(platform) = platform else { return finish(StatusCode::BAD_REQUEST.into_response()) };
        let Some(gate) = ClientPlatform::of(platform).and_then(|client| self.gates.get(&client)) else {
            return finish(StatusCode::NOT_FOUND.into_response());
        };
        let Some(key) = lookup_key(path).and_then(|key| key.strip_prefix("assets/").map(str::to_string)) else {
            return finish(StatusCode::NOT_FOUND.into_response());
        };
        let found = gate.state.read().await.assets.get(&key).cloned();
        let response = match found {
            Some(bytes) => ([(header::CONTENT_TYPE, content_type(&key))], Body::from(axum::body::Bytes::from_owner(SharedBytes(bytes))))
                .into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        };
        finish(response)
    }
}

/// The bytes of an asset, with no copy.
struct SharedBytes(Arc<[u8]>);

impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// The work of the native engines for one batch (Review 15, item 3): the loop sends it to the native worker after the
/// web task, the backend procedure and the web frames of the batch, so the web never waits for a native task.
pub(super) struct NativeJob {
    classified: Vec<(FileChange, Classes)>,
    classes: Classes,
    changed: Vec<String>,
    schema_changed: bool,
    started: Instant,
    /// The engine number of each new engine of a Config batch. The loop gives them: the numbers of the web and the
    /// native engines of a session are one sequence.
    numbers: BTreeMap<ClientPlatform, u64>,
    /// The link paths of the packages that come from outside the app, after the batch's re-scan of the roots.
    links: LinkMap,
}

/// What the loop gives the native worker, in order.
pub(super) enum NativeMessage {
    /// The work of a batch.
    Job(NativeJob),
    /// A patch ran on a client of `platform` (a `delivered` frame). The worker records it with the engine (Review 16,
    /// item 1): the loop never waits for the lock of an engine, which a task of the worker holds.
    Delivered { platform: ClientPlatform, file: String },
}

/// The session's side of the native engines: the queue of the worker, and what the loop reads.
#[derive(Default)]
pub(super) struct NativeSide {
    jobs: Option<mpsc::UnboundedSender<NativeMessage>>,
    worker: Option<tokio::task::JoinHandle<()>>,
    /// The native engines of the `ready` event (after their first builds).
    ready: Vec<NativeReady>,
    /// The errors of each first build that failed, for the `failed` events after `ready`.
    first_failures: Vec<(ClientPlatform, Vec<Diagnostic>)>,
    /// The module files of the native engines after their last tasks (the merge of a batch reads them).
    modules: Arc<Mutex<BTreeMap<ClientPlatform, BTreeSet<PathBuf>>>>,
}

/// The native engines of a session, in a task of their own (Review 15, item 3): one task of one engine at a time, in
/// the order of the batches and of spec 6 (`android`, then `ios`). The worker holds the lock of an engine while a task
/// of the engine runs, so a bundle request gets the build of that task.
pub(super) struct NativeWorker {
    natives: BTreeMap<ClientPlatform, NativeEngine>,
    app: PathBuf,
    data: PathBuf,
    site: Arc<RwLock<DevSite>>,
    clients: Arc<Clients>,
    stock: Arc<StockSockets>,
    maps: Arc<Mutex<NativeMaps>>,
    events: broadcast::Sender<Event>,
    modules: Arc<Mutex<BTreeMap<ClientPlatform, BTreeSet<PathBuf>>>>,
    /// The Fast Refresh option of the session, for each new native engine.
    fast_refresh: bool,
    /// The watch of the session: it carries the server entries of the manifests for the guard of each native engine.
    watch: CompileWatch,
    #[cfg(feature = "test-support")]
    hooks: NativeHooks,
}

impl NativeWorker {
    fn emit(&self, event: Event) {
        // No receiver is no error.
        let _ = self.events.send(event);
    }

    /// Runs the messages of `jobs` one at a time, until the session drops the sender.
    async fn run(mut self, mut jobs: mpsc::UnboundedReceiver<NativeMessage>) {
        while let Some(message) = jobs.recv().await {
            match message {
                NativeMessage::Job(job) => {
                    let work = self.native_work(&job.classified, job.classes, &job.numbers, &job.links).await;
                    self.native_results(&job.changed, job.classes, work, job.schema_changed, job.started).await;
                }
                NativeMessage::Delivered { platform, file } => self.delivered(platform, &file).await,
            }
        }
    }

    /// A patch ran on a native client of `platform`: its engine records it. No task runs now (the worker runs one
    /// message at a time), so the lock of the engine is free.
    async fn delivered(&self, platform: ClientPlatform, file: &str) {
        let Some(engine) = self.natives.get(&platform) else { return };
        let state = engine.gate.state.read().await;
        if let Some(dev) = &state.engine {
            dev.delivered(file).await;
        }
    }

    /// The options of a new native engine of `platform` with the number `number`. Fast Refresh is the option of the
    /// session (`--no-fast-refresh`); the engine can turn it off for itself (two copies of `react-refresh`).
    fn native_options(&self, platform: Platform, number: u64) -> NativeDevOptions {
        NativeDevOptions {
            platform,
            env: process_environment(),
            fast_refresh: self.fast_refresh,
            react_compiler: ReactCompiler::FromApp,
            cache: Some(self.data.join("cache")),
            maps: true,
            watch: self.watch.clone(),
            engine: number,
        }
    }

    /// Starts the engine of `client` with the number `number` and its first build. A build error is the state `failed`
    /// of the engine.
    ///
    /// # Errors
    ///
    /// The setup of the engine failed.
    async fn start_engine(&mut self, gate: Arc<NativeGate>, client: ClientPlatform, platform: Platform, number: u64) -> anyhow::Result<()> {
        {
            write_site(&self.site).set_engine(client, number);
            let mut state = gate.state.write().await;
            let (engine, task) = DevNative::start(&self.app, self.native_options(platform, number))
                .await
                .map_err(|error| anyhow::anyhow!("the {platform} engine did not start: {}", printable(&error.to_string())))?;
            state.engine = Some(engine);
            let mut record = NativeEngine {
                gate: gate.clone(),
                platform,
                number,
                good: 0,
                offset: 0,
                first: BuildState::Ok,
                errors: None,
                error_shown: false,
                ever_good: false,
                first_good: false,
                modules: BTreeSet::new(),
                missing: MissingSet::default(),
                asset_files: UsedAssets::default(),
            };
            log_warnings(&task.warnings);
            if task.build.is_err() {
                record.first = BuildState::Failed;
            }
            self.natives.insert(client, record);
            self.after_native_task(client, &mut state, Ok(&task));
        }
        Ok(())
    }

    /// The record of a task of the engine of `platform`, while the loop holds the lock of the engine: the count of
    /// good builds, the errors, the assets, the module files, and the state that a `hello` of the platform is checked
    /// against. So a bundle request after the lock has the build of this task, and its `hello` gets `ready`.
    fn after_native_task(&mut self, platform: ClientPlatform, state: &mut GateState, task: Result<&NativeTask, &[Diagnostic]>) {
        let Some(engine) = self.natives.get_mut(&platform) else { return };
        engine.first_good = false;
        match task.map(|task| &task.build) {
            Ok(Ok(output)) => {
                // The engine's own number: a task that changes nothing that a phone runs keeps it (ruling 2 of Task 16).
                let good = state.engine.as_ref().map_or(engine.good + 1, DevNative::build);
                engine.first_good = !engine.ever_good;
                engine.ever_good = true;
                engine.good = good;
                engine.errors = None;
                state.assets.clone_from(&output.assets);
            }
            // Review 15, item 1: a task that failed before it built (a full build whose route scan failed, a new engine
            // whose setup failed) keeps its own errors.
            Ok(Err(errors)) => engine.errors = Some(errors.clone()),
            Err(errors) => engine.errors = Some(errors.to_vec()),
        }
        state.offset = engine.offset;
        if let Some(dev) = &state.engine {
            engine.modules = dev.module_files();
            engine.missing = dev.missing();
            engine.asset_files = dev.asset_files();
            self.modules.lock().unwrap_or_else(PoisonError::into_inner).insert(platform, engine.modules.clone());
        }
        let build = engine.build();
        let error = engine.errors.as_ref().map(|errors| ErrorBody { kind: ErrorKind::Build, errors: page_errors(&self.app, errors) });
        write_site(&self.site).set_native_build(platform, build);
        self.clients.set_state(platform, PageState { build, error, route_errors: BTreeMap::new() });
    }

    /// The tasks of the native engines for one batch, in the order of spec 6. The classes of 5d decide the work: Config
    /// makes a new engine, Routes is a full build, a Web or Style path is a change only when `missing::pick` keeps it (a
    /// module, a file of a used asset, a missing path; plan nb-g40) or it makes a style module stale (R6); Public and
    /// Server are no work.
    async fn native_work(
        &mut self,
        classified: &[(FileChange, Classes)],
        classes: Classes,
        numbers: &BTreeMap<ClientPlatform, u64>,
        links: &LinkMap,
    ) -> Vec<(ClientPlatform, NativeWork)> {
        let mut done = Vec::new();
        let platforms: Vec<ClientPlatform> = ORDER.iter().copied().filter(|platform| self.natives.contains_key(platform)).collect();
        for platform in platforms {
            let Some(engine) = self.natives.get(&platform) else { continue };
            let gate = engine.gate.clone();
            let native = engine.platform;
            let modules = engine.modules.clone();
            let assets = engine.asset_files.clone();
            // As on web (`missing::pick`, plan nb-g40, R1): the engine gets a module (under the id that it has, also
            // through a link), a file of a used asset (a scale file, R12), or a path that a failed import would read;
            // a file of `public/` too only then (R11). Any other path is no work: the engine would scan it as an entry.
            let candidates: Vec<FileChange> =
                classified.iter().filter(|(_, c)| c.web || c.style).map(|(change, _)| change.clone()).collect();
            let picked =
                missing::pick(&candidates, &modules, &|path: &Path| assets.holds(path), &engine.missing, links, CaseRule::default());
            let mut changes = picked.kept.clone();
            let drops = picked.drops_a_resolution();
            let style_dropped = picked.dropped.iter().any(|dropped| classified.iter().any(|(change, c)| change == dropped && c.style));
            let style_scan = if !picked.dropped.is_empty() {
                let state = gate.state.read().await;
                if drops && let Some(dev) = &state.engine {
                    dev.note_dropped();
                }
                // R6: a dropped input of a native style module can change it: a path of the class Style, a stylesheet
                // that Tailwind read for the module, or a file below a base of the module's own scan (the class Style
                // knows only the web stylesheet, which a session with no web page has not made), in any form of the
                // path (R5). The inputs are copied under the lock; the scan runs after it, off the worker thread, once
                // for the batch: the task takes its result (`change_checked`) and does not scan again.
                let inputs = state.engine.as_ref().map(DevNative::style_inputs);
                drop(state);
                let covered = |inputs: &StyleInputs| {
                    picked.dropped.iter().any(|dropped| links.forms(&dropped.path).iter().any(|form| inputs.covers(form)))
                };
                match inputs {
                    Some(inputs) if style_dropped || covered(&inputs) => Some(stale_entries(inputs).await),
                    _ => None,
                }
            } else {
                None
            };
            let style_entries = style_scan.as_ref().map_or_default(StyleScan::stale);
            for path in style_entries.iter().flat_map(|entry| links.module_paths(entry, &modules)) {
                if !changes.iter().any(|change| change.path == path) {
                    changes.push(FileChange { path, kind: ChangeKind::Update });
                }
            }
            if !classes.config && !classes.routes && changes.is_empty() {
                done.push((platform, NativeWork::Nothing));
                continue;
            }
            let mut state = gate.state.write().await;
            let number = numbers.get(&platform).copied();
            let work = if let (true, Some(number)) = (classes.config, number) {
                self.new_native_engine(platform, native, number, &mut state).await
            } else {
                match &state.engine {
                    Some(dev) if classes.routes => match dev.full_build().await {
                        Ok(task) => NativeWork::Task(Box::new(task)),
                        Err(error) => NativeWork::Failed(error.diagnostics()),
                    },
                    Some(dev) => NativeWork::Task(Box::new(match style_scan {
                        Some(scan) => dev.change_checked(&changes, scan).await,
                        None => dev.change(&changes).await,
                    })),
                    None => NativeWork::Failed(state.start_errors.clone()),
                }
            };
            match &work {
                NativeWork::Task(task) => self.after_native_task(platform, &mut state, Ok(task)),
                NativeWork::Failed(errors) => self.after_native_task(platform, &mut state, Err(errors)),
                NativeWork::Nothing => {}
            }
            #[cfg(feature = "test-support")]
            self.hooks.task_held(platform).await;
            drop(state);
            done.push((platform, work));
        }
        done
    }

    /// Closes the engine of `platform` and starts a new one with its first build, while the loop holds the lock.
    async fn new_native_engine(&mut self, platform: ClientPlatform, native: Platform, number: u64, state: &mut GateState) -> NativeWork {
        if let Some(old) = state.engine.take()
            && let Err(error) = old.close().await
        {
            tracing::warn!(error = %printable(&error.to_string()), "the {native} engine did not close cleanly");
        }
        write_site(&self.site).set_engine(platform, number);
        self.maps.lock().unwrap_or_else(PoisonError::into_inner).engine_closed(native);
        let options = self.native_options(native, number);
        if let Some(engine) = self.natives.get_mut(&platform) {
            // The new engine counts its good builds from 0: its numbers come after those of the old one.
            engine.offset = engine.build();
            engine.good = 0;
            engine.number = number;
        }
        match DevNative::start(&self.app, options).await {
            Ok((dev, task)) => {
                state.engine = Some(dev);
                state.start_errors.clear();
                NativeWork::Task(Box::new(task))
            }
            Err(error) => {
                state.start_errors = error.diagnostics();
                NativeWork::Failed(state.start_errors.clone())
            }
        }
    }

    /// The frames and the event of each native engine for a batch, after the backend procedure (`schema_changed`).
    async fn native_results(
        &mut self,
        changed: &[String],
        classes: Classes,
        work: Vec<(ClientPlatform, NativeWork)>,
        schema_changed: bool,
        started: Instant,
    ) {
        for (platform, work) in work {
            match work {
                NativeWork::Nothing if schema_changed => self.native_schema_reload(platform).await,
                NativeWork::Nothing => {}
                NativeWork::Failed(errors) => self.native_failed(platform, changed.to_vec(), errors),
                NativeWork::Task(task) => match &task.build {
                    Err(errors) => self.native_failed(platform, changed.to_vec(), errors.clone()),
                    Ok(_) => self.native_good(platform, changed.to_vec(), classes, &task, schema_changed, started).await,
                },
            }
        }
    }

    /// A failed task of the engine of `platform`: the error to each client of the platform, and the `failed` event. The
    /// bundle stays the last good one (spec 16).
    fn native_failed(&mut self, platform: ClientPlatform, changed: Vec<String>, errors: Vec<Diagnostic>) {
        log_errors(&errors);
        if let Some(engine) = self.natives.get_mut(&platform) {
            engine.error_shown = true;
        }
        let body = ErrorBody { kind: ErrorKind::Build, errors: page_errors(&self.app, &errors) };
        for client in self.clients.ids_of(platform) {
            self.clients.send(&client, ServerFrame::Error(body.clone()));
        }
        self.emit(Event::failed(platform, changed, errors));
    }

    /// A schema change with no task of the engine of `platform`: a new build number, and `reload` to each client of the
    /// platform (spec 18).
    async fn native_schema_reload(&mut self, platform: ClientPlatform) {
        let Some(engine) = self.natives.get_mut(&platform) else { return };
        engine.offset += 1;
        let gate = engine.gate.clone();
        let mut state = gate.state.write().await;
        self.after_native_task_offset(platform, &mut state);
        drop(state);
        let build = self.natives.get(&platform).map_or(0, NativeEngine::build);
        let open = self.clients.ids_of(platform);
        for client in &open {
            self.clients.send(client, ServerFrame::Reload { build, reason: "schema version".to_string() });
        }
        if open.is_empty() {
            self.reload_by_message(platform);
        }
    }

    /// The reload of `platform` when it has no dev socket (spec 16, ruling R13): the JavaScript of its bundle did not
    /// start (a red screen) or its socket is lost, so React Native's `/message` socket gets the reload frame.
    fn reload_by_message(&self, platform: ClientPlatform) {
        if let Some(native) = platform.native() {
            let sockets = self.stock.reload(native);
            tracing::debug!(sockets, "the {native} reload went by /message");
        }
    }

    /// The state of `platform` after a change of its offset only.
    fn after_native_task_offset(&mut self, platform: ClientPlatform, state: &mut GateState) {
        let Some(engine) = self.natives.get(&platform) else { return };
        state.offset = engine.offset;
        let build = engine.build();
        let error = engine.errors.as_ref().map(|errors| ErrorBody { kind: ErrorKind::Build, errors: page_errors(&self.app, errors) });
        write_site(&self.site).set_native_build(platform, build);
        self.clients.set_state(platform, PageState { build, error, route_errors: BTreeMap::new() });
    }

    /// A good task of the engine of `platform`: one frame to each client of the platform by the table of spec 10 (with
    /// the facts of this engine), the clients that went away leave the engine, and the `built` event.
    async fn native_good(
        &mut self,
        platform: ClientPlatform,
        changed: Vec<String>,
        classes: Classes,
        task: &NativeTask,
        schema_changed: bool,
        started: Instant,
    ) {
        let Some(engine) = self.natives.get_mut(&platform) else { return };
        let build = engine.build();
        let gate = engine.gate.clone();
        let was_error = std::mem::take(&mut engine.error_shown);
        let (number, reload_class) = (engine.number, classes.config || classes.routes || engine.first_good);
        // The engine answers for itself: it turns Fast Refresh off after its first build when the bundle has two copies
        // of `react-refresh`.
        let fast_refresh = gate.state.read().await.engine.as_ref().is_some_and(DevNative::fast_refresh);
        let facts = Facts { failed: false, reload_class, schema_changed, fast_refresh, css_changed: false };
        let open = self.clients.ids_of(platform);
        let decisions: Vec<(String, Decision, Option<&ClientUpdate>)> = open
            .iter()
            .map(|client| {
                let update = task.updates.iter().find(|update| update.client() == client.as_str());
                let decision = match update {
                    Some(update) => decide(facts, page_update(update)),
                    None if task.page_change == PageChange::Code && !facts.reload_class => Decision::Reload(JOINED_DURING_A_BUILD),
                    None => decide(facts, PageUpdate::Noop),
                };
                (client.clone(), decision, update)
            })
            .collect();
        let action = if decisions.is_empty() {
            let page = match task.page_change {
                PageChange::Code => PageUpdate::Patch,
                PageChange::Reload(_) => PageUpdate::FullReload,
                PageChange::None => PageUpdate::Noop,
            };
            decide(facts, page).action().unwrap_or(Action::None)
        } else {
            decisions.iter().filter_map(|(_, decision, _)| decision.action()).max().unwrap_or(Action::None)
        };
        // The patches of this engine go into the site before the frames that name them (each in the ring of its own
        // engine, so a web patch and a native patch of one change both stay served).
        {
            let mut site = write_site(&self.site);
            let mut maps = self.maps.lock().unwrap_or_else(PoisonError::into_inner);
            for update in &task.updates {
                if let ClientUpdate::Patch { patch, .. } = update {
                    // No map goes to the site: it would serve the map, and a map holds the source of the app.
                    site.add_patch(platform, &patch.file, &patch.code, None);
                    if let (Some(native), Some(map)) = (platform.native(), &patch.map) {
                        maps.patch(native, payload_url(number, &patch.file), Arc::from(map.as_str()));
                    }
                }
            }
        }
        for (client, decision, update) in &decisions {
            if was_error {
                self.clients.send(client, ServerFrame::Clear { kind: ErrorKind::Build });
            }
            match (decision, update) {
                (Decision::Reload(reason), _) => {
                    self.clients.send(client, ServerFrame::Reload { build, reason: (*reason).to_string() });
                }
                (Decision::Update { js: true, .. }, Some(ClientUpdate::Patch { patch, .. })) => {
                    let js = JsUpdate {
                        url: payload_url(number, &patch.file),
                        seq: patch.seq,
                        changed_ids: style_module_runs_first(&patch.changed_ids),
                    };
                    self.clients.send(client, ServerFrame::Update { build, js: Some(js), css: None });
                }
                _ => {}
            }
        }
        if open.is_empty() && action == Action::Reload {
            self.reload_by_message(platform);
        }
        // A client of the engine whose socket is not open (a phone that went, or one that loaded a bundle and did not
        // connect) leaves the engine: its next `hello` has an older build and gets `reload`.
        let away: Vec<&str> =
            task.updates.iter().map(ClientUpdate::client).filter(|client| !open.iter().any(|open| open == client)).collect();
        if !away.is_empty() {
            let state = gate.state.read().await;
            if let Some(dev) = &state.engine {
                for client in away {
                    dev.remove_client(client).await;
                }
            }
        }
        log_warnings(&task.warnings);
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.emit(Event::Built {
            platform,
            build,
            changed,
            action,
            duration_ms,
            warnings: task.warnings.clone(),
            react_compiler: CompilerCounts::from(&task.react_compiler),
        });
    }
}

impl DevSession {
    /// Starts the native engines of the session and their first builds, after the first web build, then the worker of
    /// their later tasks. A build error is the state `failed` of the engine.
    ///
    /// # Errors
    ///
    /// The setup of an engine failed.
    pub(super) async fn start_native(&mut self, platforms: &[(ClientPlatform, Platform)]) -> anyhow::Result<()> {
        let mut worker = NativeWorker {
            natives: BTreeMap::new(),
            app: self.app.clone(),
            data: self.data.clone(),
            site: self.shared.site.clone(),
            clients: self.shared.clients.clone(),
            stock: self.shared.native.stock.clone(),
            maps: self.shared.native.maps.clone(),
            events: self.events.clone(),
            modules: self.natives.modules.clone(),
            fast_refresh: self.fast_refresh,
            watch: self.watch.clone(),
            #[cfg(feature = "test-support")]
            hooks: self.native_hooks.clone(),
        };
        for (client, platform) in platforms {
            let Some(gate) = self.shared.native.gates.get(client).cloned() else { continue };
            self.engine += 1;
            worker.start_engine(gate, *client, *platform, self.engine).await?;
        }
        self.natives.ready = ORDER
            .iter()
            .filter_map(|platform| {
                worker.natives.get(platform).map(|engine| NativeReady { platform: *platform, build: engine.build(), state: engine.first })
            })
            .collect();
        self.natives.first_failures =
            worker.natives.iter().filter_map(|(platform, engine)| Some((*platform, engine.errors.clone()?))).collect();
        if !worker.natives.is_empty() {
            let (jobs, receiver) = mpsc::unbounded_channel();
            self.natives.jobs = Some(jobs);
            self.natives.worker = Some(ferrobase_log::spawn(worker.run(receiver)));
        }
        Ok(())
    }

    /// The `failed` event of each native engine whose first build failed, after `ready`.
    pub(super) fn native_first_failures(&self) {
        for (platform, errors) in &self.natives.first_failures {
            self.emit(Event::failed(*platform, Vec::new(), errors.clone()));
        }
    }

    /// The native engines of the `ready` event.
    pub(super) fn native_ready(&self) -> Vec<NativeReady> {
        self.natives.ready.clone()
    }

    /// The module files of the native engines after their last tasks, for the merge of a batch.
    pub(super) fn native_modules(&self) -> Vec<PathBuf> {
        self.natives.modules.lock().unwrap_or_else(PoisonError::into_inner).values().flatten().cloned().collect()
    }

    /// Gives the native worker the work of a batch, after the web frames of the batch (Review 15, item 3): a native task
    /// never holds the web. A Config batch gets the number of each new engine here, so the numbers of a session stay
    /// one sequence.
    pub(super) fn native_job(
        &mut self,
        classified: Vec<(FileChange, Classes)>,
        classes: Classes,
        changed: Vec<String>,
        schema_changed: bool,
        started: Instant,
    ) {
        let Some(jobs) = &self.natives.jobs else { return };
        let mut numbers = BTreeMap::new();
        if classes.config {
            for platform in ORDER.iter().filter(|platform| self.shared.native.gates.contains_key(platform)) {
                self.engine += 1;
                numbers.insert(*platform, self.engine);
            }
        }
        // A worker that ended (a panic) takes no job; its engines stay at their last build.
        let links = self.layout.link_map();
        if jobs.send(NativeMessage::Job(NativeJob { classified, classes, changed, schema_changed, started, numbers, links })).is_err() {
            tracing::error!("the native engines stopped: a change is not built for a phone");
        }
    }

    /// A native client of `platform` connected (`connected`) or left. A binary whose fingerprint is not the debug
    /// fingerprint of the app is a warning (spec 20, F3): in the event, in the log and on the phone. The client stays
    /// registered: a JavaScript change must not need a new binary.
    pub(super) fn native_client(&self, client: String, platform: ClientPlatform, state: NativeState, fingerprint: Option<String>) {
        let warning = match state {
            NativeState::Connected => fingerprint.as_deref().and_then(|theirs| self.fingerprint_warning(platform, theirs)),
            NativeState::Gone => None,
        };
        if let Some(message) = &warning {
            tracing::warn!(client = %printable(&client), platform = platform.as_str(), "{message}");
            self.shared.clients.send(&client, ServerFrame::Warn { message: message.clone() });
        }
        self.emit(Event::Native { client, platform, state, fingerprint, warning });
    }

    /// The warning for a binary of `platform` with the fingerprint `theirs`, or `None` when it is the debug fingerprint of
    /// the app, or when the session has none for the platform (the computation failed).
    fn fingerprint_warning(&self, platform: ClientPlatform, theirs: &str) -> Option<String> {
        let ours = self.fingerprints.get(&platform)?;
        (ours != theirs).then(|| {
            format!("the debug binary was built for another native set ({}, now {ours}): build the debug binary again", printable(theirs))
        })
    }

    /// Computes the debug fingerprints again after a Config batch (a `package.json` and the other config files are inputs
    /// of the fingerprint). It runs off the runtime's threads: the dev sockets stay served while it runs.
    pub(super) async fn refresh_fingerprints(&mut self) {
        let platforms: Vec<ClientPlatform> = self.shared.native.gates.keys().copied().collect();
        let mut fresh = debug_fingerprints(&self.app, &platforms).await;
        // Fail open, but one bad save (an unreadable `package.json`) must not clear the compare: a platform that cannot
        // be computed keeps its last good value, and `debug_fingerprints` has logged the error (Review 36, item 3).
        for (platform, last) in std::mem::take(&mut self.fingerprints) {
            fresh.entry(platform).or_insert(last);
        }
        self.fingerprints = fresh;
    }

    /// A patch ran on a native client: the worker gives it to the engine after the task that runs (Review 16, item 1).
    /// The loop does not wait: a task holds the lock of its engine.
    pub(super) fn native_delivered(&self, platform: ClientPlatform, file: String) {
        let Some(jobs) = &self.natives.jobs else { return };
        // A worker that ended (a panic) records nothing; its engines run no task again.
        if jobs.send(NativeMessage::Delivered { platform, file }).is_err() {
            tracing::warn!("the native engines stopped: a delivered patch is not recorded");
        }
    }

    /// Stops the native worker (a task that runs is cancelled: its build, in a task of the engine, ends before the
    /// engine closes) and closes each native engine at the end of the loop.
    pub(super) async fn close_native(&mut self) {
        drop(self.natives.jobs.take());
        if let Some(worker) = self.natives.worker.take() {
            worker.abort();
            // A cancelled worker is the end that the stop asked for; a panic of it was logged by the runtime.
            let _ = worker.await;
        }
        for (platform, gate) in self.shared.native.gates.iter() {
            let mut state = gate.state.write().await;
            if let Some(dev) = state.engine.take()
                && let Err(error) = dev.close().await
            {
                tracing::warn!(error = %printable(&error.to_string()), "the {} engine did not close cleanly", platform.as_str());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;

    use super::{json_answer, style_module_runs_first};

    /// A value that cannot be written as JSON.
    struct Unwritable;

    impl serde::Serialize for Unwritable {
        fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("cannot be written"))
        }
    }

    /// Review 27: an answer that cannot be written is 500, never an empty 200.
    #[test]
    fn an_answer_that_cannot_be_written_is_500() {
        assert_eq!(json_answer(&Unwritable).status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(json_answer(&serde_json::json!({"a": 1})).status(), StatusCode::OK);
    }

    fn ids(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| (*id).to_string()).collect()
    }

    #[test]
    fn the_style_module_is_last_in_changed_ids_so_the_runtime_runs_it_first() {
        let sorted = style_module_runs_first(&ids(&["global.css", "app/a.tsx", "app/b.tsx"]));
        assert_eq!(sorted, ids(&["app/a.tsx", "app/b.tsx", "global.css"]));
    }

    #[test]
    fn ids_with_no_style_module_keep_their_order() {
        let given = ids(&["app/b.tsx", "app/a.tsx"]);
        assert_eq!(style_module_runs_first(&given), given);
    }
}
