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
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    task::Poll,
    time::Instant,
};

use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use ferrobase_build::{
    BundleError, CompileWatch, DevNative, Diagnostic, NativeDevBundle, NativeDevOptions, NativeTask, Platform, ReactCompiler,
    dev::{ChangeKind, ClientUpdate, FileChange, PageChange},
    head_line, process_environment,
};
use futures_util::{Stream, StreamExt};
use tokio::sync::broadcast;

use super::{DevSession, JOINED_DURING_A_BUILD, log_errors, log_warnings, page_update, write_site};
use crate::build_command::printable;
use crate::dev::classify::Classes;
use crate::dev::clients::PageState;
use crate::dev::events::{BuildState, CompilerCounts, Event, NativeReady, NativeState};
use crate::dev::frames::{ClientPlatform, ErrorBody, ErrorKind, ServerFrame, page_errors};
use crate::dev::multipart::{PROGRESS_INTERVAL, boundary, multipart};
use crate::dev::native::{BundleAnswer, BundleErrorBody, STATUS_BODY, is_bundle_path, is_refused_path, plain, query_platform};
use crate::dev::native_sockets::StockSockets;
use crate::dev::rules::{Action, Decision, Facts, PageUpdate, decide};
use crate::dev::secret::SessionSecret;
use crate::static_files::{content_type, lookup_key};
#[cfg(feature = "test-support")]
use crate::test_hooks::NativeHooks;

/// The engine of each native platform of a session, shared by the loop and the router.
pub(crate) type NativeGates = Arc<BTreeMap<ClientPlatform, Arc<NativeGate>>>;

/// The order of the native tasks of one batch (spec 6 of 5e: `android`, then `ios`).
const ORDER: [ClientPlatform; 2] = [ClientPlatform::Android, ClientPlatform::Ios];

/// The paths of the stock binary that a later task answers (Task 27); until then 404.
const LATER: [&str; 1] = ["/symbolicate"];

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
}

/// The loop's record of the engine of one native platform.
pub(super) struct NativeEngine {
    pub(super) gate: Arc<NativeGate>,
    platform: Platform,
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
    #[cfg(feature = "test-support")]
    pub(super) hooks: NativeHooks,
}

/// `response` with `Cache-Control: no-store` and the headers of the guard.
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
type Sent = Arc<Mutex<Option<(u64, u64)>>>;

impl NativeRoutes {
    /// The answer of a stock React Native path (spec 7), or `None` for a path that the site answers.
    pub(super) async fn answer(&self, method: &Method, uri: &Uri, headers: &HeaderMap) -> Option<Response> {
        let path = uri.path();
        if is_refused_path(path) || LATER.contains(&path) {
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
            return Some(self.bundle(uri.query(), headers).await);
        }
        if path.starts_with("/assets/") {
            // An asset with no `platform` is of the web site (spec 7).
            let platform = query_platform(uri.query())?;
            return Some(self.asset(path, platform).await);
        }
        None
    }

    /// `GET /<name>.bundle` (spec 7).
    async fn bundle(&self, query: Option<&str>, headers: &HeaderMap) -> Response {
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
        for pair in query.unwrap_or_default().split('&') {
            if let Some(app) = pair.strip_prefix("app=") {
                self.stock.bundle_asked(platform, app);
            }
        }
        let started = Instant::now();
        let sent: Sent = Arc::default();
        let is_multipart =
            headers.get_all(header::ACCEPT).iter().any(|value| value.to_str().is_ok_and(|value| value.contains("multipart/mixed")));
        let answer = {
            let routes = self.clone();
            let sent = sent.clone();
            async move { routes.bundle_answer(&gate, platform, &sent).await }
        };
        let response = if is_multipart { self.multipart_answer(answer) } else { plain(answer.await) };
        let events = self.events.clone();
        on_body_end(response, move || {
            let taken = *sent.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((build, bytes)) = taken {
                let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                // No receiver is no error.
                let _ = events.send(Event::Bundle { platform: client, build, bytes, duration_ms, multipart: is_multipart });
            }
        })
    }

    /// The multipart form of a bundle answer: the boundary, the ticks, and the check that the bundle does not hold the
    /// boundary (a part that held it would end early for React Native's reader).
    fn multipart_answer(&self, answer: impl Future<Output = BundleAnswer> + Send + 'static) -> Response {
        #[cfg(feature = "test-support")]
        let (test_boundary, test_ticks) = (self.hooks.take_boundary(), self.hooks.take_ticks());
        #[cfg(not(feature = "test-support"))]
        let (test_boundary, test_ticks): (Option<String>, Option<tokio::sync::mpsc::Receiver<()>>) = (None, None);
        let drawn = match test_boundary.map_or_else(boundary, Ok) {
            Ok(drawn) => drawn,
            Err(error) => {
                tracing::error!(%error, "no multipart boundary: the random source failed");
                return finish(StatusCode::INTERNAL_SERVER_ERROR.into_response());
            }
        };
        let checked = {
            let drawn = drawn.clone();
            async move {
                match answer.await {
                    BundleAnswer::Code { head, text } if text.contains(&drawn) || head.contains(&drawn) => {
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
            finish(StatusCode::INTERNAL_SERVER_ERROR.into_response())
        })
    }

    /// The bundle of the last good build of the engine of `gate`, after the task that runs: the head line of a new
    /// client, then the lowered text; else the JSON error with 500.
    async fn bundle_answer(&self, gate: &NativeGate, platform: Platform, sent: &Sent) -> BundleAnswer {
        let failed = |errors: &[Diagnostic]| BundleAnswer::Error {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            body: BundleErrorBody::build_failed(errors, &self.app),
        };
        let state = gate.state.read().await;
        let Some(engine) = &state.engine else { return failed(&state.start_errors) };
        let client = match client_id() {
            Ok(client) => client,
            Err(error) => return failed(&[Diagnostic::new("client_id", format!("cannot make a client id: {error}"))]),
        };
        let bundle = match engine.bundle_for(&client).await {
            Ok(bundle) => bundle,
            Err(BundleError::NoGoodBuild(errors)) => return failed(&errors),
            Err(BundleError::Lower(error)) => return failed(&error.diagnostics()),
        };
        let numbered =
            NativeDevBundle { build: state.offset + bundle.build, build_text: bundle.build_text.clone(), map: bundle.map.clone() };
        let head = head_line(&self.session, &numbered, platform, &client, self.secret.expose());
        let bytes = (head.len() + numbered.build_text.len()) as u64;
        *sent.lock().unwrap_or_else(PoisonError::into_inner) = Some((numbered.build, bytes));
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

impl DevSession {
    /// The options of a new native engine of `platform` with the number `number`. Fast Refresh is off for a native
    /// engine in stage 1 (Task 23 turns it on).
    fn native_options(&self, platform: Platform, number: u64) -> NativeDevOptions {
        NativeDevOptions {
            platform,
            env: process_environment(),
            fast_refresh: false,
            react_compiler: ReactCompiler::FromApp,
            cache: Some(self.data.join("cache")),
            maps: false,
            watch: CompileWatch::default(),
            engine: number,
        }
    }

    /// Starts the native engines of the session and their first builds, after the first web build. A build error is
    /// the state `failed` of the engine.
    ///
    /// # Errors
    ///
    /// The setup of an engine failed.
    pub(super) async fn start_native(&mut self, platforms: &[(ClientPlatform, Platform)]) -> anyhow::Result<()> {
        for (client, platform) in platforms {
            let Some(gate) = self.shared.native.gates.get(client).cloned() else { continue };
            self.engine += 1;
            let number = self.engine;
            write_site(&self.shared.site).set_engine(*client, number);
            let mut state = gate.state.write().await;
            let (engine, task) = DevNative::start(&self.app, self.native_options(*platform, number))
                .await
                .map_err(|error| anyhow::anyhow!("the {platform} engine did not start: {}", printable(&error.to_string())))?;
            state.engine = Some(engine);
            let mut record = NativeEngine {
                gate: gate.clone(),
                platform: *platform,
                good: 0,
                offset: 0,
                first: BuildState::Ok,
                errors: None,
                error_shown: false,
                ever_good: false,
                first_good: false,
                modules: BTreeSet::new(),
            };
            log_warnings(&task.warnings);
            if task.build.is_err() {
                record.first = BuildState::Failed;
            }
            self.natives.insert(*client, record);
            self.after_native_task(*client, &mut state, Ok(&task));
        }
        Ok(())
    }

    /// The `failed` event of each native engine whose first build failed, after `ready`.
    pub(super) fn native_first_failures(&self) {
        for (platform, engine) in &self.natives {
            if let Some(errors) = &engine.errors {
                self.emit(Event::failed(*platform, Vec::new(), errors.clone()));
            }
        }
    }

    /// The native engines of the `ready` event.
    pub(super) fn native_ready(&self) -> Vec<NativeReady> {
        ORDER
            .iter()
            .filter_map(|platform| {
                self.natives.get(platform).map(|engine| NativeReady { platform: *platform, build: engine.build(), state: engine.first })
            })
            .collect()
    }

    /// The module files of the native engines, for the merge of a batch.
    pub(super) fn native_modules(&self) -> impl Iterator<Item = &PathBuf> {
        self.natives.values().flat_map(|engine| engine.modules.iter())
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
        }
        let build = engine.build();
        let error = engine.errors.as_ref().map(|errors| ErrorBody { kind: ErrorKind::Build, errors: page_errors(&self.app, errors) });
        write_site(&self.shared.site).set_native_build(platform, build);
        self.shared.clients.set_state(platform, PageState { build, error, route_errors: BTreeMap::new() });
    }

    /// The tasks of the native engines for one batch, in the order of spec 6. The classes of 5d decide the work: Config
    /// makes a new engine, Routes is a full build, a Web or Style path is a change; Public and Server are no work.
    pub(super) async fn native_work(
        &mut self,
        classified: &[(FileChange, Classes)],
        classes: Classes,
    ) -> Vec<(ClientPlatform, NativeWork)> {
        let mut done = Vec::new();
        let platforms: Vec<ClientPlatform> = ORDER.iter().copied().filter(|platform| self.natives.contains_key(platform)).collect();
        for platform in platforms {
            let Some(engine) = self.natives.get(&platform) else { continue };
            let gate = engine.gate.clone();
            let native = engine.platform;
            let modules = engine.modules.clone();
            let changes: Vec<FileChange> = classified
                .iter()
                // A file of `public/` is also of the class Web (web code can import it), but no work of a native engine
                // unless the engine's graph has it.
                .filter(|(change, c)| {
                    (c.web || c.style)
                        && (!c.public || modules.contains(&change.path))
                        && (change.kind != ChangeKind::Delete || modules.contains(&change.path))
                })
                .map(|(change, _)| change.clone())
                .collect();
            if !classes.config && !classes.routes && changes.is_empty() {
                done.push((platform, NativeWork::Nothing));
                continue;
            }
            let mut state = gate.state.write().await;
            let work = if classes.config {
                self.new_native_engine(platform, native, &mut state).await
            } else {
                match &state.engine {
                    Some(dev) if classes.routes => match dev.full_build().await {
                        Ok(task) => NativeWork::Task(Box::new(task)),
                        Err(error) => NativeWork::Failed(error.diagnostics()),
                    },
                    Some(dev) => NativeWork::Task(Box::new(dev.change(&changes).await)),
                    None => NativeWork::Failed(state.start_errors.clone()),
                }
            };
            match &work {
                NativeWork::Task(task) => self.after_native_task(platform, &mut state, Ok(task)),
                NativeWork::Failed(errors) => self.after_native_task(platform, &mut state, Err(errors)),
                NativeWork::Nothing => {}
            }
            #[cfg(feature = "test-support")]
            self.native_hooks.task_held(platform).await;
            drop(state);
            done.push((platform, work));
        }
        done
    }

    /// Closes the engine of `platform` and starts a new one with its first build, while the loop holds the lock.
    async fn new_native_engine(&mut self, platform: ClientPlatform, native: Platform, state: &mut GateState) -> NativeWork {
        if let Some(old) = state.engine.take()
            && let Err(error) = old.close().await
        {
            tracing::warn!(error = %printable(&error.to_string()), "the {native} engine did not close cleanly");
        }
        self.engine += 1;
        let number = self.engine;
        write_site(&self.shared.site).set_engine(platform, number);
        let options = self.native_options(native, number);
        if let Some(engine) = self.natives.get_mut(&platform) {
            // The new engine counts its good builds from 0: its numbers come after those of the old one.
            engine.offset = engine.build();
            engine.good = 0;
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
    pub(super) async fn native_results(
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
        for client in self.shared.clients.ids_of(platform) {
            self.shared.clients.send(&client, ServerFrame::Error(body.clone()));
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
        let open = self.shared.clients.ids_of(platform);
        for client in &open {
            self.shared.clients.send(client, ServerFrame::Reload { build, reason: "schema version".to_string() });
        }
        if open.is_empty() {
            self.reload_by_message(platform);
        }
    }

    /// The reload of `platform` when it has no dev socket (spec 16, ruling R13): the JavaScript of its bundle did not
    /// start (a red screen) or its socket is lost, so React Native's `/message` socket gets the reload frame.
    fn reload_by_message(&self, platform: ClientPlatform) {
        if let Some(native) = platform.native() {
            let sockets = self.shared.native.stock.reload(native);
            tracing::debug!(sockets, "the {native} reload went by /message");
        }
    }

    /// The state of `platform` after a change of its offset only.
    fn after_native_task_offset(&mut self, platform: ClientPlatform, state: &mut GateState) {
        let Some(engine) = self.natives.get(&platform) else { return };
        state.offset = engine.offset;
        let build = engine.build();
        let error = engine.errors.as_ref().map(|errors| ErrorBody { kind: ErrorKind::Build, errors: page_errors(&self.app, errors) });
        write_site(&self.shared.site).set_native_build(platform, build);
        self.shared.clients.set_state(platform, PageState { build, error, route_errors: BTreeMap::new() });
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
        let facts = Facts {
            failed: false,
            reload_class: classes.config || classes.routes || engine.first_good,
            schema_changed,
            fast_refresh: false,
            css_changed: false,
        };
        let open = self.shared.clients.ids_of(platform);
        let decisions: Vec<(String, Decision)> = open
            .iter()
            .map(|client| {
                let update = task.updates.iter().find(|update| update.client() == client.as_str());
                let decision = match update {
                    Some(update) => decide(facts, page_update(update)),
                    None if task.page_change == PageChange::Code && !facts.reload_class => Decision::Reload(JOINED_DURING_A_BUILD),
                    None => decide(facts, PageUpdate::Noop),
                };
                (client.clone(), decision)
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
            decisions.iter().filter_map(|(_, decision)| decision.action()).max().unwrap_or(Action::None)
        };
        for (client, decision) in &decisions {
            if was_error {
                self.shared.clients.send(client, ServerFrame::Clear { kind: ErrorKind::Build });
            }
            // Stage 1 has no Fast Refresh on native, so a decision is a reload or nothing (Task 23 adds the update).
            if let Decision::Reload(reason) = decision {
                self.shared.clients.send(client, ServerFrame::Reload { build, reason: (*reason).to_string() });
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

    /// A native client of `platform` connected (`connected`) or left.
    pub(super) fn native_client(&self, client: String, platform: ClientPlatform, state: NativeState, fingerprint: Option<String>) {
        self.emit(Event::Native { client, platform, state, fingerprint, warning: None });
    }

    /// A patch ran on a native client: its engine records it.
    pub(super) async fn native_delivered(&mut self, platform: ClientPlatform, file: &str) {
        let Some(engine) = self.natives.get(&platform) else { return };
        let state = engine.gate.state.read().await;
        if let Some(dev) = &state.engine {
            dev.delivered(file).await;
        }
    }

    /// Closes each native engine at the end of the loop.
    pub(super) async fn close_native(&mut self) {
        for engine in self.natives.values() {
            let mut state = engine.gate.state.write().await;
            if let Some(dev) = state.engine.take()
                && let Err(error) = dev.close().await
            {
                tracing::warn!(error = %printable(&error.to_string()), "the {} engine did not close cleanly", engine.platform);
            }
        }
    }
}
