//! The dev session (spec 6): one loop from a change batch to the events and the frames of the pages.
//!
//! The loop takes the batches of the change source, the events of the dev sockets and the requests of the lazy path,
//! one at a time: a batch, a client event and a lazy compile never run at the same time. For one merged batch it runs
//! the web task (a new engine for a config change, a full build for a route change, else the changed files), reads
//! `public/` again, runs the styles step, and then sends one frame to each page by the table of spec 10, and one event.
//! The router of the session reads the site, the current backend and the sockets; it sends each lazy request to the
//! loop, which owns the engine.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, PoisonError, RwLock},
    time::Instant,
};

use anyhow::Context;
use axum::{
    Router,
    extract::{Query, Request, WebSocketUpgrade},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use ferrobase_build::{
    Diagnostic, ReactCompilerReport,
    dev::{
        ClientUpdate, DevOptions, DevOutput, DevStyles, DevStylesheet, DevWeb, ExternalIds, LazyError, PageChange, StyleStep, Task,
        payload_url,
    },
    process_environment,
};
use ferrobase_sync::server::{Hub, upgrade_on};
use tokio::sync::{broadcast, mpsc, oneshot};

use super::change::{ChangeKind, ChangeSource, FileChange, Waiting, merge};
use super::classify::{Classes, Layout, app_path, classify};
use super::clients::{ClientEvent, Clients, DEV_SHELL, PageState, is_client_id};
use super::events::{BuildState, CompilerCounts, Event};
use super::frames::{CssUpdate, ErrorBody, ErrorKind, JsUpdate, ServerFrame, page_errors};
use super::guard;
use super::rules::{Action, Decision, Facts, PageUpdate, decide};
use super::site::DevSite;
use crate::backend::{Backend, BackendInputs, StartFailure, start_backend};
use crate::{Settings, build_command::printable, dev_users::DevUser, lock_data_dir};

/// What a dev session is made from.
pub struct SessionOptions {
    /// The app directory.
    pub app: PathBuf,
    /// The data directory: the database, and the React Compiler cache in `cache`.
    pub data: PathBuf,
    /// The users that `--dev-user` adds.
    pub dev_users: Vec<DevUser>,
    /// Whether the build prepares React Fast Refresh (`--no-fast-refresh` turns it off).
    pub fast_refresh: bool,
    /// The settings of the backend.
    pub settings: Settings,
    /// The port of the listener, which the caller bound before the start: the request checks need it
    /// (`guard::check`).
    pub port: u16,
}

/// The capacity of the event channel: a receiver that falls behind by more loses the oldest events.
const EVENTS: usize = 1024;

/// The reason of the reload of a page that joined while the task ran: the engine gave it no update.
const JOINED_DURING_A_BUILD: &str = "joined during a build";

/// The reason of the reload of a page that comes back after a build in which the engine dropped its state.
const AWAY_DURING_A_BUILD: &str = "a build happened while the page was away";

/// The reason of the reload of a page whose route did not open, after the next good build.
const ROUTE_FAILED: &str = "a route of the page did not open";

/// What one turn of the loop did. The test hook `DevSession::turns` (feature `test-support`) records them: the order of
/// the turns shows that a batch that waits is not held off by client events and lazy requests (review of Task 23).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// A change batch.
    Batch,
    /// An event of a dev socket.
    Client,
    /// A lazy request that the loop compiled.
    Lazy,
    /// A lazy request whose connection had closed: the loop dropped it.
    LazyDropped,
}

/// What the loop takes next.
enum Work {
    Client(ClientEvent),
    Lazy(LazyRequest),
    Batch(Option<Waiting>),
}

/// The most lazy requests that wait for the loop; a request after them waits for a place (review of Task 23).
const LAZY_QUEUE: usize = 64;

/// The answer of the loop to a lazy request.
enum LazyAnswer {
    /// The code of the chunk.
    Code(String),
    /// No such route, or no such page.
    NotFound,
    /// The compile failed: the page got an `error` frame.
    Failed,
}

/// A request of `/__ferrobase/dev/lazy`, for the loop.
struct LazyRequest {
    id: String,
    client: String,
    answer: oneshot::Sender<LazyAnswer>,
}

/// The query of `/__ferrobase/dev/lazy`.
#[derive(serde::Deserialize)]
struct LazyQuery {
    id: String,
    client: String,
}

/// What the router shares with the loop.
#[derive(Clone)]
struct Shared {
    port: u16,
    clients: Arc<Clients>,
    site: Arc<RwLock<DevSite>>,
    /// The hub of the backend that runs; `None` while no backend runs (`/ws` is 503).
    hub: Arc<tokio::sync::RwLock<Option<Arc<Hub>>>>,
    lazy: mpsc::Sender<LazyRequest>,
}

/// One dev session: the parts of spec 6.
pub struct DevSession {
    app: PathBuf,
    fast_refresh: bool,
    data: PathBuf,
    source: Box<dyn ChangeSource>,
    /// The lock of the data directory, held until the session ends.
    _lock: std::fs::File,
    events: broadcast::Sender<Event>,
    shared: Shared,
    client_events: mpsc::Receiver<ClientEvent>,
    lazy_requests: mpsc::Receiver<LazyRequest>,
    backend: Option<Backend>,
    /// The inputs of the backend that runs (the backend procedure of Task 24 compares them).
    #[expect(dead_code, reason = "the backend procedure (Task 24) compares the inputs of a new load with these")]
    inputs: BackendInputs,
    /// The `seq` of the database at the start.
    seq: u64,
    web: Option<DevWeb>,
    /// The number of the engine: each `DevWeb::start` adds 1.
    engine: u64,
    external: ExternalIds,
    /// The errors of the last start of an engine that failed; the batches give them again until a config change.
    start_errors: Vec<Diagnostic>,
    styles: DevStyles,
    sheet: Option<DevStylesheet>,
    /// The output of the last web task that built (also when the styles step of its batch failed).
    output: Option<DevOutput>,
    css_files: Vec<PathBuf>,
    layout: Layout,
    build: u64,
    /// The errors of the last batch, when it failed.
    error: Option<Vec<Diagnostic>>,
    /// The state of the first build.
    first: BuildState,
    /// The clients that the engine has, and whether their socket is open (spec D34: a page that connects again keeps
    /// its state until the next build).
    pages: BTreeMap<String, bool>,
    /// The clients that the engine dropped while their socket was closed: a page that comes back with such an id
    /// reloads.
    stale: BTreeSet<String>,
    /// The pages whose route did not open: they reload after the next good build.
    lazy_failed: BTreeSet<String>,
    /// Each turn of the loop, in order (a test hook).
    #[cfg(feature = "test-support")]
    turns: Arc<std::sync::Mutex<Vec<Turn>>>,
}

fn write_site(site: &RwLock<DevSite>) -> std::sync::RwLockWriteGuard<'_, DevSite> {
    site.write().unwrap_or_else(PoisonError::into_inner)
}

fn read_site(site: &RwLock<DevSite>) -> std::sync::RwLockReadGuard<'_, DevSite> {
    site.read().unwrap_or_else(PoisonError::into_inner)
}

/// A random session id: 16 bytes as hex.
fn session_id() -> anyhow::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("cannot make a session id: {e}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The layout of `app` for the classes: its linked packages, and the files of the last loads.
fn layout_of(app: &Path) -> anyhow::Result<Layout> {
    let mut layout = Layout { app: app.to_path_buf(), ..Layout::default() };
    for package in crate::app::packages(app)? {
        let is_link = std::fs::symlink_metadata(&package.dir).is_ok_and(|meta| meta.file_type().is_symlink());
        if !is_link {
            continue;
        }
        let real = package.dir.canonicalize().with_context(|| format!("the linked package {}", package.dir.display()))?;
        if real.starts_with(app) {
            layout.inside.push((real, package.name.to_string()));
        } else {
            layout.linked.push((real, package.name.to_string()));
        }
    }
    Ok(layout)
}

impl DevSession {
    /// Locks the data directory, starts the backend and the first web build, and reads `public/`. `Err` is a failure
    /// that is no build error of the app. A web build error is a session with `BuildState::Failed`.
    ///
    /// # Errors
    ///
    /// The app directory or the data directory cannot be used, the data directory is locked, the backend does not
    /// load or start, or no session id can be made.
    pub async fn start(options: SessionOptions, source: Box<dyn ChangeSource>) -> anyhow::Result<DevSession> {
        let SessionOptions { app, data, dev_users, fast_refresh, settings, port } = options;
        let app = app.canonicalize().with_context(|| format!("the app directory {}", app.display()))?;
        let lock = lock_data_dir(&data)?;
        tracing::info!(data = %data.display(), "data directory locked");
        tracing::warn!("ferrobase dev is a server for development only: it gives the source of the app to each local page");
        let inputs = BackendInputs::load(&app).await?;
        let (inputs, started) = {
            let data = data.clone();
            tokio::task::spawn_blocking(move || {
                let started = start_backend(&inputs, &data, &dev_users, &settings);
                (inputs, started)
            })
            .await
            .context("the start of the backend did not end")?
        };
        let backend = started.map_err(StartFailure::into_error)?;
        let session = session_id()?;
        let (clients, client_events) = Clients::new(session.clone(), port);
        let (lazy, lazy_requests) = mpsc::channel(LAZY_QUEUE);
        let shared = Shared {
            port,
            clients,
            site: Arc::new(RwLock::new(DevSite::new(&session))),
            hub: Arc::new(tokio::sync::RwLock::new(Some(backend.hub.clone()))),
            lazy,
        };
        let mut layout = layout_of(&app)?;
        layout.server_read.clone_from(&inputs.read);
        let mut dev = DevSession {
            app,
            fast_refresh,
            data,
            source,
            _lock: lock,
            events: broadcast::channel(EVENTS).0,
            shared,
            client_events,
            lazy_requests,
            seq: backend.seq,
            backend: Some(backend),
            inputs,
            web: None,
            engine: 0,
            external: ExternalIds::default(),
            start_errors: Vec::new(),
            styles: DevStyles::default(),
            sheet: None,
            output: None,
            css_files: Vec::new(),
            layout,
            build: 1,
            error: None,
            first: BuildState::Ok,
            pages: BTreeMap::new(),
            stale: BTreeSet::new(),
            lazy_failed: BTreeSet::new(),
            #[cfg(feature = "test-support")]
            turns: Arc::default(),
        };
        match dev.first_build().await {
            Ok(()) => dev.publish(),
            Err(errors) => {
                dev.first = BuildState::Failed;
                dev.build = 0;
                dev.fail(Vec::new(), errors);
            }
        }
        Ok(dev)
    }

    /// The events of the session (spec 5), from now on.
    #[must_use]
    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    /// The dev sockets of the session (their test hooks).
    #[must_use]
    pub fn clients(&self) -> Arc<Clients> {
        self.shared.clients.clone()
    }

    /// The turns of the loop, in order. A test hook.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn turns(&self) -> Arc<std::sync::Mutex<Vec<Turn>>> {
        self.turns.clone()
    }

    /// Records one turn of the loop (a test hook; nothing in the product).
    fn record(&self, turn: Turn) {
        #[cfg(feature = "test-support")]
        self.turns.lock().unwrap_or_else(PoisonError::into_inner).push(turn);
        #[cfg(not(feature = "test-support"))]
        let _ = turn;
    }

    /// The router: the guard for each request (`guard::check`, and `guard::protect` on each answer), `/ws` on the
    /// current backend, the dev paths of spec 13, then the site.
    pub fn router(&self) -> Router {
        let shared = self.shared.clone();
        let port = shared.port;
        Router::new()
            .route(
                "/ws",
                any({
                    let hub = shared.hub.clone();
                    move |request: Request| {
                        let hub = hub.clone();
                        async move { sync_socket(&hub, request).await }
                    }
                }),
            )
            .route(
                "/__ferrobase/dev/ws",
                get({
                    let clients = shared.clients.clone();
                    move |headers: HeaderMap, upgrade: WebSocketUpgrade| {
                        let clients = clients.clone();
                        async move { clients.upgrade(headers, upgrade).await }
                    }
                }),
            )
            .route("/__ferrobase/dev/client.js", get(shell))
            .route(
                "/__ferrobase/dev/lazy",
                get({
                    let lazy = shared.lazy.clone();
                    move |Query(query): Query<LazyQuery>| {
                        let lazy = lazy.clone();
                        async move { lazy_chunk(&lazy, query).await }
                    }
                }),
            )
            .fallback({
                let site = shared.site.clone();
                move |method: Method, uri: Uri, headers: HeaderMap| {
                    let site = site.clone();
                    async move { read_site(&site).respond(&method, &uri, &headers) }
                }
            })
            .layer(middleware::from_fn(move |request: Request, next: Next| async move {
                let mut response = match guard::check(request.headers(), port) {
                    Ok(()) => next.run(request).await,
                    Err(status) => status.into_response(),
                };
                guard::protect(response.headers_mut());
                response
            }))
    }

    /// The `ready` event for the address `url`.
    #[must_use]
    pub fn ready(&self, url: &str) -> Event {
        Event::Ready {
            url: url.to_string(),
            seq: self.seq,
            mode: "dev",
            session: self.shared.clients.session().to_string(),
            build: self.build,
            state: self.first,
        }
    }

    /// The loop. Ends with `Ok` when the change source ended; then it closes the engine and stops the backend.
    ///
    /// # Errors
    ///
    /// The backend did not stop.
    pub async fn run(mut self) -> anyhow::Result<()> {
        if let Some(errors) = self.error.clone() {
            // The `failed` event of the first build, after `ready`.
            self.emit(Event::failed(Vec::new(), errors));
        }
        // A batch that waits goes next after each turn that was no batch (review of Task 23): the events of the sockets
        // and the lazy requests go first otherwise, but they cannot hold off the batches.
        let mut batch_first = false;
        loop {
            let next = if batch_first {
                tokio::select! {
                    biased;
                    waiting = self.source.next() => Work::Batch(waiting),
                    Some(event) = self.client_events.recv() => Work::Client(event),
                    Some(request) = self.lazy_requests.recv() => Work::Lazy(request),
                }
            } else {
                tokio::select! {
                    biased;
                    Some(event) = self.client_events.recv() => Work::Client(event),
                    Some(request) = self.lazy_requests.recv() => Work::Lazy(request),
                    waiting = self.source.next() => Work::Batch(waiting),
                }
            };
            batch_first = !matches!(next, Work::Batch(_));
            match next {
                Work::Client(event) => {
                    self.client_event(event).await;
                    self.record(Turn::Client);
                }
                // The page went away before the loop took its request: nothing to compile.
                Work::Lazy(request) if request.answer.is_closed() => self.record(Turn::LazyDropped),
                Work::Lazy(request) => {
                    let answer = self.lazy(&request.id, &request.client).await;
                    // A request whose connection closed has no one to answer.
                    let _ = request.answer.send(answer);
                    self.record(Turn::Lazy);
                }
                Work::Batch(Some(waiting)) => {
                    self.batch(waiting).await;
                    self.record(Turn::Batch);
                }
                Work::Batch(None) => break,
            }
        }
        self.shared.clients.close_all();
        if let Some(web) = self.web.take()
            && let Err(error) = web.close().await
        {
            tracing::warn!(error = %printable(&error.to_string()), "the web engine did not close cleanly");
        }
        // No upgrade reaches the old hub after this; the lock is not held while the backend stops.
        *self.shared.hub.write().await = None;
        if let Some(backend) = self.backend.take() {
            backend.stop().await.with_context(|| format!("the backend on {} did not stop", self.data.display()))?;
        }
        Ok(())
    }

    fn emit(&self, event: Event) {
        // No receiver is no error: the command or a test subscribes when it wants the events.
        let _ = self.events.send(event);
    }

    /// The options of a new engine.
    fn dev_options(&self) -> DevOptions {
        DevOptions {
            env: process_environment(),
            fast_refresh: self.fast_refresh,
            cache: Some(self.data.join("cache")),
            engine: self.engine,
            external_ids: self.external.clone(),
            ..DevOptions::default()
        }
    }

    /// Closes the engine and starts a new one (spec 8, "A new engine"). Each page that is open is a client of the new
    /// engine; a page whose socket is closed comes back to a reload.
    async fn new_engine(&mut self) -> Result<Task, Vec<Diagnostic>> {
        if let Some(web) = self.web.take()
            && let Err(error) = web.close().await
        {
            tracing::warn!(error = %printable(&error.to_string()), "the web engine did not close cleanly");
        }
        self.engine += 1;
        write_site(&self.shared.site).set_engine(self.engine);
        let pages = std::mem::take(&mut self.pages);
        match DevWeb::start(&self.app, self.dev_options()).await {
            Ok((web, task)) => {
                // The stale ids are those of the last engine only (review of Task 23): a config batch always gives a new
                // build number, so a page of an older engine comes back with an older build, which the sockets refuse.
                self.stale.clear();
                for (client, connected) in pages {
                    if connected {
                        web.register_client(&client).await;
                        self.pages.insert(client, true);
                    } else {
                        self.stale.insert(client);
                    }
                }
                self.web = Some(web);
                self.start_errors.clear();
                Ok(task)
            }
            Err(error) => {
                // No engine runs. A page that is connected stays a page: the engine of the fix registers it, and it
                // gets that batch's frame. Only a page that is away when the engine goes cannot come back to its
                // state (review of Task 23).
                for (client, connected) in pages {
                    if connected {
                        self.pages.insert(client, true);
                    } else {
                        self.stale.insert(client);
                    }
                }
                self.start_errors = error.diagnostics();
                Err(self.start_errors.clone())
            }
        }
    }

    /// Reads `public/` again.
    fn read_public(&mut self) -> Result<(), Vec<Diagnostic>> {
        write_site(&self.shared.site).read_public(&self.app).map_err(|error| error.diagnostics())
    }

    /// The first engine, its build, `public/` and the stylesheet.
    async fn first_build(&mut self) -> Result<(), Vec<Diagnostic>> {
        let output = self.new_engine().await?.build?;
        self.css_files.clone_from(&output.css_files);
        self.output = Some(output);
        self.read_public()?;
        self.run_styles().await.map(|_| ())
    }

    /// The styles step for the CSS files of the last output: `true` when the stylesheet changed.
    async fn run_styles(&mut self) -> Result<bool, Vec<Diagnostic>> {
        let css_files = self.css_files.clone();
        let step = self.styles.run(&self.app, &css_files).await;
        self.styles_result(step)
    }

    fn styles_result(&mut self, step: Result<StyleStep, ferrobase_build::BuildError>) -> Result<bool, Vec<Diagnostic>> {
        match step {
            Ok(StyleStep::Unchanged) => Ok(false),
            Ok(StyleStep::Changed(sheet)) => {
                self.layout.style_read = sheet.iter().flat_map(|sheet| sheet.read.iter().cloned()).collect();
                self.layout.scan_dirs = sheet.iter().flat_map(|sheet| sheet.scan_dirs.iter().cloned()).collect();
                self.sheet = sheet;
                Ok(true)
            }
            Err(error) => Err(error.diagnostics()),
        }
    }

    /// The site, the sockets and the page agree on the build (review of Task 22): the page of the site has `build`, and
    /// a page that loads it says `hello` with the build of the sockets.
    fn publish(&mut self) {
        let mut site = write_site(&self.shared.site);
        match &self.output {
            Some(output) => site.set_build(output, self.sheet.as_ref(), self.build),
            None => site.set_stylesheet(self.sheet.as_ref(), self.build),
        }
        let error = self.error.as_ref().map(|errors| ErrorBody { kind: ErrorKind::Build, errors: page_errors(&self.app, errors) });
        self.shared.clients.set_state(PageState { build: site.build(), error });
    }

    /// A failed batch (rule 1 of spec 10): the site keeps its files, each page gets the error, and the `failed` event.
    fn fail(&mut self, changed: Vec<String>, errors: Vec<Diagnostic>) {
        for error in &errors {
            tracing::error!("error: {}", printable(&error.to_string()));
        }
        self.error = Some(errors.clone());
        self.publish();
        let body = ErrorBody { kind: ErrorKind::Build, errors: page_errors(&self.app, &errors) };
        for client in self.shared.clients.ids() {
            self.shared.clients.send(&client, ServerFrame::Error(body.clone()));
        }
        self.emit(Event::failed(changed, errors));
    }

    /// The paths that the session knows, for the merge: the modules of the engine and the files of the classes.
    fn known(&self) -> BTreeSet<PathBuf> {
        let mut known = self.web.as_ref().map(DevWeb::module_files).unwrap_or_default();
        known.extend(self.layout.server_read.iter().cloned());
        known.extend(self.layout.style_read.iter().cloned());
        known
    }

    /// One merged batch: steps 1 to 9 of the loop.
    async fn batch(&mut self, waiting: Waiting) {
        let started = Instant::now();
        let changes = merge(waiting, &self.known());
        let classified: Vec<(FileChange, Classes)> = changes
            .into_iter()
            .map(|change| {
                let classes = classify(&self.layout, &change);
                (change, classes)
            })
            .filter(|(_, classes)| !classes.is_empty())
            .collect();
        if classified.is_empty() {
            return;
        }
        let classes = classified.iter().fold(Classes::default(), |all, (_, classes)| all.union(*classes));
        let changed: Vec<String> = classified.iter().filter_map(|(change, _)| app_path(&self.layout, &change.path)).collect();
        match self.work(&classified, classes).await {
            Ok((task, css_changed)) => self.good(changed, classes, task.as_ref(), css_changed, started).await,
            Err(errors) => self.fail(changed, errors),
        }
        // Step 9, the backend procedure, is Task 24's.
    }

    /// Steps 2 to 5: the web task, `public/` and the styles step. The task, and whether the stylesheet changed.
    async fn work(&mut self, classified: &[(FileChange, Classes)], classes: Classes) -> Result<(Option<Task>, bool), Vec<Diagnostic>> {
        let mut full = false;
        let task = if classes.config {
            full = true;
            Some(self.new_engine().await?)
        } else {
            let Some(web) = &self.web else {
                return Err(self.start_errors.clone());
            };
            if classes.routes {
                full = true;
                Some(web.full_build().await.map_err(|error| error.diagnostics())?)
            } else {
                // A `Delete` of a path that is no module of the engine (a directory with no known file below it, a
                // file that no build read) is nothing for the engine: its build would scan the path as an entry and
                // fail with "Cannot resolve entry module" (the correction after Task 15).
                let modules = web.module_files();
                let changes: Vec<FileChange> = classified
                    .iter()
                    .filter(|(change, c)| c.web && (change.kind != ChangeKind::Delete || modules.contains(&change.path)))
                    .map(|(change, _)| change.clone())
                    .collect();
                if changes.is_empty() { None } else { Some(web.change(&changes).await) }
            }
        };
        let mut css_files_changed = false;
        let mut built = None;
        if let Some(task) = &task {
            match &task.build {
                Ok(output) => {
                    css_files_changed = output.css_files != self.css_files;
                    built = Some(output.clone());
                }
                Err(errors) => return Err(errors.clone()),
            }
        }
        // The site and the CSS file list get the new output only when `public/` and the styles step succeed too: a
        // failed batch keeps the files of the last good batch, and the next batch runs the styles step again (review
        // of Task 23).
        let previous_css = match &built {
            Some(output) => std::mem::replace(&mut self.css_files, output.css_files.clone()),
            None => self.css_files.clone(),
        };
        let rest = async {
            if classes.public {
                self.read_public()?;
            }
            if classes.style || css_files_changed || full {
                return self.run_styles().await;
            }
            Ok(false)
        }
        .await;
        match rest {
            Ok(css_changed) => {
                if built.is_some() {
                    self.output = built;
                }
                Ok((task, css_changed))
            }
            Err(errors) => {
                self.css_files = previous_css;
                Err(errors)
            }
        }
    }

    /// Steps 7 and 8: a good batch.
    async fn good(&mut self, changed: Vec<String>, classes: Classes, task: Option<&Task>, css_changed: bool, started: Instant) {
        let was_error = self.error.take().is_some();
        let facts = Facts {
            failed: false,
            reload_class: classes.config || classes.routes || classes.public,
            schema_changed: false,
            fast_refresh: self.web.as_ref().is_some_and(DevWeb::fast_refresh),
            css_changed,
        };
        let page_change = task.map_or(PageChange::None, |task| task.page_change.clone());
        let ids = self.shared.clients.ids();
        let decisions: Vec<(String, Decision, Option<&ClientUpdate>)> = ids
            .into_iter()
            .map(|client| {
                let update = task.and_then(|task| task.updates.iter().find(|update| update.client() == client));
                let decision = match update {
                    Some(update) => decide(facts, page_update(update)),
                    None if page_change == PageChange::Code && !facts.reload_class => Decision::Reload(JOINED_DURING_A_BUILD),
                    None => decide(facts, PageUpdate::Noop),
                };
                // A page whose route did not open reloads after a good build. Its reload is part of the action, so
                // that it carries a new build number (review of Task 23).
                let decision = if self.lazy_failed.contains(&client) && !matches!(decision, Decision::Reload(_)) {
                    Decision::Reload(ROUTE_FAILED)
                } else {
                    decision
                };
                (client, decision, update)
            })
            .collect();
        let action = if decisions.is_empty() {
            let page = match page_change {
                PageChange::Code => PageUpdate::Patch,
                PageChange::Reload(_) => PageUpdate::FullReload,
                PageChange::None => PageUpdate::Noop,
            };
            decide(facts, page).action().unwrap_or(Action::None)
        } else {
            decisions.iter().filter_map(|(_, decision, _)| decision.action()).max().unwrap_or(Action::None)
        };
        let bumped = action != Action::None;
        if bumped {
            self.build += 1;
        }
        self.publish();
        let engine = self.engine;
        if let Some(task) = task {
            let mut site = write_site(&self.shared.site);
            for update in &task.updates {
                if let ClientUpdate::Patch { patch, .. } = update {
                    site.add_patch(&patch.file, &patch.code, patch.map_file.as_deref().zip(patch.map.as_deref()));
                }
            }
        }
        let href = read_site(&self.shared.site).stylesheet().map(str::to_string);
        for (client, decision, update) in &decisions {
            let mut frames = Vec::new();
            if was_error {
                frames.push(ServerFrame::Clear { kind: ErrorKind::Build });
            }
            if self.lazy_failed.remove(client) && !was_error {
                // The page shows the error of its route.
                frames.push(ServerFrame::Clear { kind: ErrorKind::Build });
            }
            match *decision {
                Decision::Reload(reason) => frames.push(ServerFrame::Reload { build: self.build, reason: reason.to_string() }),
                Decision::Update { js, css } => {
                    let js = match update {
                        Some(ClientUpdate::Patch { patch, .. }) if js => {
                            Some(JsUpdate { url: payload_url(engine, &patch.file), seq: patch.seq, changed_ids: patch.changed_ids.clone() })
                        }
                        _ => None,
                    };
                    let css = if css { href.clone().map(|href| CssUpdate { href }) } else { None };
                    if css.is_none() && js.is_none() {
                        // The stylesheet went (no CSS file is left): a page cannot swap to no link.
                        frames.push(ServerFrame::Reload { build: self.build, reason: "the stylesheet changed".to_string() });
                    } else {
                        frames.push(ServerFrame::Update { build: self.build, js, css });
                    }
                }
                Decision::Nothing | Decision::Error => {}
            }
            for frame in frames {
                self.shared.clients.send(client, frame);
            }
        }
        self.drop_away_pages(task, bumped).await;
        let mut warnings = task.map(|task| task.warnings.clone()).unwrap_or_default();
        warnings.extend(self.sheet.iter().filter(|_| css_changed).flat_map(|sheet| sheet.warnings.clone()));
        let report = task.map_or_else(ReactCompilerReport::default, |task| task.react_compiler.clone());
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.emit(Event::Built {
            build: self.build,
            changed,
            action,
            duration_ms,
            warnings,
            react_compiler: CompilerCounts::from(&report),
        });
    }

    /// After a build (spec D34, review of Task 22): the engine drops each client whose socket is closed, when the build
    /// number grew or the engine gave the client an update; the page reloads when it comes back.
    async fn drop_away_pages(&mut self, task: Option<&Task>, bumped: bool) {
        let away: Vec<String> = self
            .pages
            .iter()
            .filter(|(client, connected)| {
                !**connected
                    && (bumped
                        || task.is_some_and(|task| {
                            task.updates
                                .iter()
                                .any(|update| update.client() == client.as_str() && !matches!(update, ClientUpdate::Noop { .. }))
                        }))
            })
            .map(|(client, _)| client.clone())
            .collect();
        for client in away {
            self.pages.remove(&client);
            if let Some(web) = &self.web {
                web.remove_client(&client).await;
            }
            self.stale.insert(client);
        }
    }

    /// Step 10: an event of a dev socket.
    async fn client_event(&mut self, event: ClientEvent) {
        match event {
            ClientEvent::Joined { client } => {
                if self.stale.remove(&client) {
                    self.shared.clients.send(&client, ServerFrame::Reload { build: self.build, reason: AWAY_DURING_A_BUILD.to_string() });
                    return;
                }
                if let Some(connected) = self.pages.get_mut(&client) {
                    *connected = true;
                    return;
                }
                if let Some(web) = &self.web {
                    web.register_client(&client).await;
                }
                self.pages.insert(client, true);
            }
            ClientEvent::Gone { client } => {
                if let Some(connected) = self.pages.get_mut(&client) {
                    *connected = false;
                }
                self.lazy_failed.remove(&client);
            }
            ClientEvent::Delivered { file } => {
                if let Some(web) = &self.web {
                    web.delivered(&file).await;
                }
            }
            ClientEvent::Applied { client, build, result } => self.emit(Event::Applied { client, build, result }),
        }
    }

    /// A lazy request: the chunk of the route `id` for the page `client`.
    async fn lazy(&mut self, id: &str, client: &str) -> LazyAnswer {
        if !self.pages.get(client).copied().unwrap_or(false) || !self.shared.clients.ids().iter().any(|open| open == client) {
            return LazyAnswer::NotFound;
        }
        let Some(web) = &self.web else { return LazyAnswer::NotFound };
        let chunk = match web.lazy(id, client).await {
            Ok(chunk) => chunk,
            Err(LazyError::Unknown) => return LazyAnswer::NotFound,
            Err(LazyError::Failed(errors)) => {
                let errors = blocked_by_another_route(id, &web.lazy_ids(), errors);
                let body = ErrorBody { kind: ErrorKind::Build, errors: page_errors(&self.app, &errors) };
                self.shared.clients.send(client, ServerFrame::Error(body));
                self.lazy_failed.insert(client.to_string());
                return LazyAnswer::Failed;
            }
        };
        write_site(&self.shared.site).add_lazy_chunk(&chunk.file, &chunk.code, chunk.map_file.as_deref().zip(chunk.map.as_deref()));
        if self.error.is_none() {
            // The compile added the route to the build: its assets and its CSS files are in the output now.
            let css_files_changed = chunk.output.css_files != self.css_files;
            self.css_files.clone_from(&chunk.output.css_files);
            self.output = Some(chunk.output.clone());
            if css_files_changed {
                let started = Instant::now();
                let css_files = self.css_files.clone();
                let step = self.styles.run(&self.app, &css_files).await;
                match self.styles_result(step) {
                    Ok(css_changed) => self.good(Vec::new(), Classes::default(), None, css_changed, started).await,
                    Err(errors) => self.fail(Vec::new(), errors),
                }
            } else {
                self.publish();
            }
        }
        LazyAnswer::Code(chunk.code)
    }
}

/// The update of the engine for one page, as the table of spec 10 names it.
fn page_update(update: &ClientUpdate) -> PageUpdate {
    match update {
        ClientUpdate::Patch { .. } => PageUpdate::Patch,
        ClientUpdate::FullReload { .. } => PageUpdate::FullReload,
        ClientUpdate::Noop { .. } => PageUpdate::Noop,
    }
}

/// The errors of a failed lazy compile of the route `id`: when an error is in another route (a route that a page holds
/// and that is broken, review of Task 2), the first error says that the asked route cannot open while that file has an
/// error.
fn blocked_by_another_route(id: &str, lazy_ids: &[String], mut errors: Vec<Diagnostic>) -> Vec<Diagnostic> {
    let route = id.strip_suffix("?rolldown-lazy=1").unwrap_or(id);
    let other = errors.iter().find_map(|error| {
        let file = error.file.as_deref()?;
        (file != route && lazy_ids.iter().any(|known| known.strip_suffix("?rolldown-lazy=1") == Some(file))).then(|| file.to_string())
    });
    if let Some(file) = other {
        let mut first = Diagnostic::new(
            "route_blocked",
            format!("The route {route} cannot open while {file} has an error: {file} is another route, which a page holds"),
        );
        first.file = Some(file);
        errors.insert(0, first);
    }
    errors
}

/// `/ws`: the sync socket of the backend that runs; 503 while none runs.
async fn sync_socket(hub: &tokio::sync::RwLock<Option<Arc<Hub>>>, request: Request) -> Response {
    // The guard of the read lock is dropped before the upgrade: the backend procedure takes the write lock to change
    // the hub.
    let current = hub.read().await.clone();
    match current {
        Some(hub) => upgrade_on(hub, request).await,
        None => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

/// `GET /__ferrobase/dev/client.js`: the shell.
async fn shell() -> Response {
    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("text/javascript; charset=utf-8")),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        DEV_SHELL,
    )
        .into_response()
}

/// `GET /__ferrobase/dev/lazy`: 400 for a client id that is no UUID; else the loop's answer.
async fn lazy_chunk(lazy: &mpsc::Sender<LazyRequest>, query: LazyQuery) -> Response {
    if !is_client_id(&query.client) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let (answer, answered) = oneshot::channel();
    // A full queue makes the request wait for a place; a connection that closes meanwhile drops this future.
    if lazy.send(LazyRequest { id: query.id, client: query.client, answer }).await.is_err() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    match answered.await {
        Ok(LazyAnswer::Code(code)) => (
            [
                (header::CONTENT_TYPE, HeaderValue::from_static("text/javascript; charset=utf-8")),
                (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            ],
            code,
        )
            .into_response(),
        Ok(LazyAnswer::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Ok(LazyAnswer::Failed) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        // The loop ended.
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}
