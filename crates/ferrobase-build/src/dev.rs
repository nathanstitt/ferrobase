//! Web dev mode: the web build of `crate::web` in its dev mode, run by one dev engine of `rolldown_dev` with its own
//! watcher off and its output in memory.
//!
//! The caller gives each batch of changed files to the engine ([`DevWeb::change`]). One task of the engine runs the
//! plugin's `watchChange` hook, the HMR stage (one update for each registered client), and then an incremental build
//! of the whole app (`RebuildStrategy::Always`). The engine gives its results through three callbacks; [`DevWeb`]
//! collects them, and after the task it reads the plugin's own findings, as a bundle run of the production build
//! does.
//!
//! The dev build always shims a missing export (a second bundle run, as the production build does, is not possible
//! inside one engine). Rolldown then reports a missing export only as `SHIMMED_EXPORT`, with no importer; `exports`
//! finds the importers and gives the diagnostics of `ferrobase build`, so a missing export of app code is the same
//! error at the same place in both.
//!
//! The routes are lazy (`dev_mode.lazy`, fact U3): the first build reads no route file, and a page gets each route by
//! [`DevWeb::lazy`], compiled for it. A route enters the engine's graph when a page first asks for it (or when its
//! file changes), so its errors, its CSS files and its assets are known from then on.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use rolldown::{BundlerConfig, InputItem, plugin::__inner::Pluginable};
use rolldown_common::{ClientHmrUpdate, HmrUpdate, LAZY_PROXY_QUERY, Output, WatcherChangeKind};
use rolldown_dev::DevEngine;
use rolldown_error::BuildDiagnostic;
use rolldown_utils::indexmap::FxIndexMap;

use crate::absorbed::{AbsorbedAliases, Side};
use crate::assets::AssetSink;
use crate::client_packages::{ClientOwners, check_client_packages};
use crate::diagnostic::Diagnostic;
use crate::env::{BuildEnv, ClientTarget, EnvMode, PublicEnv, client_defines};
use crate::error::BuildError;
use crate::output::{ReactCompiler, SourceMaps};
use crate::react_compiler::{CompileWatch, ReactCompilerReport, Step, cache::Cache, off_report, setting};
use crate::resolve::Tsconfig;
use crate::routes::{RouteScan, scan_routes_with};
use crate::uniwind::Uniwind;
use crate::web::{
    self, BuildInputs, Mode, PluginState, Resolutions, RouteState, app_name, is_dependency_missing_export, react_compiler_step,
};

mod core;
pub(crate) mod exports;
mod html;
pub(crate) mod preamble;
mod styles;

pub(crate) use self::core::{EngineCore, lock};
pub use html::{dev_index_html, dev_shell_html};
pub use styles::{DevStyles, DevStylesheet, StyleStep};

/// The runtime part of the dev client: the `implement` text. Rolldown adds it to its runtime module, after the class
/// `DevRuntime` (fact R7).
pub const DEV_RUNTIME: &str = include_str!("dev/runtime.js");

/// The kind of a file change, as the engine and the session name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChangeKind {
    /// A new file.
    Create,
    /// A file that was written.
    Update,
    /// A file that was removed.
    Delete,
}

/// One changed file: a canonical absolute path and its kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// The canonical absolute path of the file.
    pub path: PathBuf,
    /// What happened to it.
    pub kind: ChangeKind,
}

/// Removes from `resolved` the imports of each deleted file of `changes` (its module id is its path). A deleted module is
/// never transformed again, so nothing else removes them.
pub(crate) fn forget_deleted_edges(resolved: &Mutex<Resolutions>, changes: &[FileChange]) {
    let mut resolved = lock(resolved);
    for change in changes.iter().filter(|change| change.kind == ChangeKind::Delete) {
        resolved.remove(change.path.to_string_lossy().as_ref());
    }
}

/// The options of the dev build.
#[derive(Debug, Clone, Default)]
pub struct DevOptions {
    /// The process environment, for the public env values.
    pub env: BuildEnv,
    /// Whether the build prepares React Fast Refresh.
    pub fast_refresh: bool,
    /// Whether the build runs React Compiler.
    pub react_compiler: ReactCompiler,
    /// The directory of the React Compiler cache, if any.
    pub cache: Option<PathBuf>,
    /// The React Compiler compiles that run now.
    pub watch: CompileWatch,
    /// The number of this engine in the dev session (a new engine gets a new number). It is in the URL of each payload
    /// ([`payload_url`]), so a payload of a new engine never answers a page of an old one.
    pub engine: u64,
    /// The tokens of the lazy ids of files outside the app. The session gives the same table to each of its engines.
    pub external_ids: ExternalIds,
}

/// The lazy ids of files outside the app (a dynamic import of a linked workspace package), as a page sees them: the
/// opaque token `@ext/<n>` for the n-th such id of the session (the ruling after Task 22). A page never sees the path of
/// a file outside the app; [`DevWeb::lazy`] maps the token back through this table. A clone shares the table. It also
/// holds the page names of the other module ids outside the app (`crate::page_ids`, final review of 4e, I3).
#[derive(Debug, Clone, Default)]
pub struct ExternalIds(Arc<Mutex<Vec<String>>>, crate::page_ids::PageNames);

/// The start of a token of [`ExternalIds`].
const EXTERNAL_PREFIX: &str = "@ext/";

impl ExternalIds {
    /// The token of the engine's lazy id `engine_id`; a new id gets the next number.
    fn token(&self, engine_id: &str) -> String {
        let mut ids = lock(&self.0);
        let number = ids.iter().position(|id| id == engine_id).unwrap_or_else(|| {
            ids.push(engine_id.to_string());
            ids.len() - 1
        });
        format!("{EXTERNAL_PREFIX}{number}")
    }

    /// The engine's lazy id of the token `token`, as this table gave it; `None` for any other text.
    fn engine_id(&self, token: &str) -> Option<String> {
        let number: usize = token.strip_prefix(EXTERNAL_PREFIX)?.parse().ok()?;
        if format!("{EXTERNAL_PREFIX}{number}") != token {
            return None;
        }
        lock(&self.0).get(number).cloned()
    }
}

/// The path below which the dev server serves the patches and the lazy chunks.
pub const PAYLOAD_PATH: &str = "/__ferrobase/dev/payload/";

/// The path at which the dev server serves the refresh script ([`DevWeb::refresh_script`]).
pub const REFRESH_PATH: &str = "/__ferrobase/dev/refresh.js";

/// The URL of the payload `file` (a patch, a lazy chunk or a map) of the engine `engine`:
/// `/__ferrobase/dev/payload/<engine>/<file>`.
#[must_use]
pub fn payload_url(engine: u64, file: &str) -> String {
    format!("{PAYLOAD_PATH}{engine}/{file}")
}

/// The client id of the observer. `Task::updates` never has it, and no page can use it.
///
/// The engine makes an update only for a registered client, so with no page connected a task would not say what a
/// page gets (spec 10). The engine always has this client, which is no page.
pub const OBSERVER: &str = "ferrobase-observer";

/// What a page would get from this task: the strongest update of the clients of the task (each page and the
/// observer client, which the engine always has).
///
/// The observer holds the modules of the first build only, never a route (the routes are lazy, and it asks for none).
/// So with no page connected, a change of a route module gives `None` (the ruling of Task 2 for Task 12: no route is
/// compiled at the start); with a page, the page's own update counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageChange {
    /// No page runs other code.
    None,
    /// A page gets a patch.
    Code,
    /// A page loads again, for this reason.
    Reload(String),
}

/// What one task of the engine gave.
#[derive(Debug)]
pub struct Task {
    /// The output of the whole app, or the errors of the task.
    pub build: Result<DevOutput, Vec<Diagnostic>>,
    /// One update for each registered client, in the order of the client ids. Never one for [`OBSERVER`].
    pub updates: Vec<ClientUpdate>,
    /// What a page would get from this task.
    pub page_change: PageChange,
    /// The warnings of the task.
    pub warnings: Vec<Diagnostic>,
    /// The counts of the modules that this task compiled.
    pub react_compiler: ReactCompilerReport,
    /// The modules for which the plugin's `transform` hook ran in this task, relative to the app, sorted.
    pub transformed: Vec<String>,
}

/// The files of one build, by the path that the site serves (`assets/entry.js`, `assets/entry.js.map`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevOutput {
    /// The bytes of each file, by `assets/<name>`. Shared: the site of a dev session holds the same bytes, not a copy.
    pub files: BTreeMap<String, Arc<[u8]>>,
    /// The entry chunk, `assets/entry.js`.
    pub entry: String,
    /// The CSS files that code imports, canonical, in import order.
    pub css_files: Vec<PathBuf>,
}

/// What one client must do after a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientUpdate {
    /// Run the patch.
    Patch {
        /// The client id.
        client: String,
        /// The patch.
        patch: Patch,
    },
    /// Load the page again.
    FullReload {
        /// The client id.
        client: String,
        /// Why, in the engine's words.
        reason: String,
    },
    /// Nothing to do.
    Noop {
        /// The client id.
        client: String,
    },
}

/// The code of a hot update for one client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patch {
    /// The file name of the patch.
    pub file: String,
    /// The code: `registerGraph` and `registerFactory` calls, then the statement that reports the patch as run
    /// (`__rolldown_runtime__.payloadDelivered("<file>");`, fact R10), before the comment of the map.
    pub code: String,
    /// The source map of the patch.
    pub map: Option<String>,
    /// The file name of the source map.
    pub map_file: Option<String>,
    /// The sequence number of the patch for its client, from 1.
    pub seq: u32,
    /// The stable ids of the changed modules.
    pub changed_ids: Vec<String>,
}

/// A lazy route, compiled for one client: the modules that the client does not hold, as factories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LazyChunk {
    /// The file name of the chunk (`lazy_compile_<n>.js`).
    pub file: String,
    /// The code: `registerGraph` and `registerFactory` calls, then the statement that reports the chunk as run (as
    /// in [`Patch::code`]).
    pub code: String,
    /// The source map of the chunk.
    pub map: Option<String>,
    /// The file name of the source map.
    pub map_file: Option<String>,
    /// The output of the build that the compile changed: it holds the route's CSS files and assets, which no build
    /// read before a page asked for the route.
    pub output: DevOutput,
    /// The warnings of that build (a missing export of a dependency, an env name).
    pub warnings: Vec<Diagnostic>,
}

/// The sizes of what a session keeps from task to task (for the tests and the measurement test of a long session).
#[cfg(feature = "test-support")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Kept {
    /// The module ids that the engine's graph holds or held.
    pub engine_modules: usize,
    /// The routes that a page that is not removed holds (each route once).
    pub held_routes: usize,
    /// The importers in the record of resolutions.
    pub resolution_importers: usize,
    /// The resolutions in the record (importer and specifier).
    pub resolutions: usize,
    /// The modules in the parse cache of the importer search.
    pub parsed_modules: usize,
    /// The lazy chunks that a page holds (each chunk once).
    pub lazy_chunks: usize,
    /// The kept lazy chunks of an older source, which no new page can get.
    pub old_lazy_chunks: usize,
    /// The bytes of the code and the maps of the kept lazy chunks.
    pub lazy_chunk_bytes: usize,
}

/// The record of a client in the engine (its ship map, or the modules that its entry ran): each module id with its
/// stamp, sorted.
type Stamps = Vec<(arcstr::ArcStr, u32)>;

/// What the engine records for the pages that run a kept chunk.
#[derive(Clone)]
enum Carried {
    /// The page of the compile has not reported the chunk as run.
    Waiting,
    /// The modules of the chunk and their stamps: the engine records them for each other page that runs the chunk.
    Known(Stamps),
    /// The report of the page of the compile did not show them (another payload ran between the compile and the
    /// report, or the engine had dropped the payload): the chunk goes to no other page.
    Unknown,
}

/// A lazy chunk that the engine compiled, kept while a page holds it (final review, item 1). A page whose record is
/// the record of the compile, with the same source, gets this chunk and its name: the compile would give the same
/// code.
struct KeptChunk {
    /// The proxy id of the route (the engine's id).
    proxy: String,
    /// The generation of the source at the compile.
    generation: u64,
    code: String,
    map: Option<String>,
    map_file: Option<String>,
    /// The client of the compile and its record then.
    compiled_for: String,
    shipped: Stamps,
    evaluated: Stamps,
    carried: Carried,
    /// The clients that got the chunk and are not removed. With none, the chunk is kept only while it can go to a new
    /// page (a reload is a new page): at most [`KEPT_UNHELD`] such chunks, of the current source.
    holders: HashSet<String>,
    /// When a page last got the chunk (a count of [`Core::uses`]): the oldest chunk that no page holds goes first.
    used: u64,
}

/// The most lazy chunks that no page holds and that the engine keeps for the next pages of their routes.
const KEPT_UNHELD: usize = 16;

/// Why [`DevWeb::lazy`] gave no chunk.
#[derive(Debug)]
pub enum LazyError {
    /// No lazy route of the build has this id.
    Unknown,
    /// The compile, or the build that it changed, failed with these errors.
    Failed(Vec<Diagnostic>),
}

/// The web build of an app in dev mode: one dev engine, the plugin's shared state, and the React Compiler step.
///
/// Each call that runs the engine (`change`, `full_build`, `lazy`) runs in a task of its own that the caller only
/// waits for. Rolldown runs the modules of a build in tasks of its own (`tokio::spawn`): a build that stops half way,
/// because the future of its call was dropped (a page that went away), leaves those tasks running on a graph that the
/// next build changes, and the engine panics or hangs. So a dropped call never stops a build; its results go to no
/// caller.
pub struct DevWeb {
    core: Arc<Core>,
}

/// The engine and its state, which the task of each call shares. What the web and the native build both keep is in
/// [`EngineCore`] (`Deref`: `engine`, `pending`, `turn`, `clients`, `builds`); this holds the web build's own.
struct Core {
    base: EngineCore,
    app: PathBuf,
    /// The watch of the start: each full build reads the client packages from it again.
    watch: CompileWatch,
    /// The option of the start.
    fast_refresh: bool,
    /// With Fast Refresh: the refresh script of the dev page ([`REFRESH_PATH`]), read once at the start.
    refresh_script: Option<Arc<str>>,
    /// The number of this engine in the session ([`DevOptions::engine`]), for the URLs of its payloads.
    engine_number: u64,
    /// The tokens of the lazy ids outside the app ([`DevOptions::external_ids`]).
    external: ExternalIds,
    state: PluginState,
    /// The React Compiler step, or the state of its report when the setting is off.
    step: Result<Arc<Step>, &'static str>,
    /// The importer search of the missing exports, and what it parsed.
    exports: Mutex<exports::Cache>,
    /// The event "a lazy compile ended" (for a test of a dropped call).
    compiled: tokio::sync::Notify,
    /// The count of the `lazy` calls that waited for the engine's rebuild (for a test of ruling (b) of Task 2).
    waits: std::sync::atomic::AtomicUsize,
    /// Raised by each `change` and `full_build`: the source can differ from that of an earlier visit.
    generation: std::sync::atomic::AtomicU64,
    /// For each route that a visit compiled and judged with no error, by proxy id: the generation of the source then.
    judged: Mutex<std::collections::HashMap<String, u64>>,
    /// The output and the warnings of the last build of the engine that built (`take_task`). A repeat visit gives
    /// these: a first visit of another route since its own first visit can have added files and stylesheets.
    current: Mutex<Option<(DevOutput, Vec<Diagnostic>)>>,
    /// The lazy chunks that pages hold, by file name (final review, item 1).
    chunks: Mutex<HashMap<String, KeptChunk>>,
    /// Raised each time a page gets a kept chunk.
    uses: std::sync::atomic::AtomicU64,
    /// The count of the lazy compiles that the engine ran (for a test of a shared chunk).
    #[cfg(feature = "test-support")]
    compiles: std::sync::atomic::AtomicUsize,
    /// Held for writing by a test: a `lazy` call then waits before it records the route (`DevWeb::hold_lazy_ends`).
    #[cfg(feature = "test-support")]
    lazy_gate: Arc<tokio::sync::RwLock<()>>,
    /// The count of the modules that the last patch of the observer carried (for a test of its record of modules).
    #[cfg(feature = "test-support")]
    observer_factories: std::sync::atomic::AtomicUsize,
}

/// The entries of a record of the engine, sorted.
fn stamps<'a>(record: impl IntoIterator<Item = (&'a arcstr::ArcStr, &'a u32)>) -> Stamps {
    let mut stamps: Stamps = record.into_iter().map(|(id, stamp)| (id.clone(), *stamp)).collect();
    stamps.sort_unstable();
    stamps
}

impl std::ops::Deref for Core {
    type Target = EngineCore;

    fn deref(&self) -> &EngineCore {
        &self.base
    }
}

/// The result of the task of a call; a panic of the task is a panic of the call, as it was before the task.
pub(crate) async fn joined<T>(task: tokio::task::JoinHandle<T>) -> T {
    match task.await {
        Ok(value) => value,
        // Nothing aborts the task, so only a panic (or the end of the runtime, which drops the caller too) ends it.
        Err(error) => match error.try_into_panic() {
            Ok(panic) => std::panic::resume_unwind(panic),
            Err(error) => std::panic::panic_any(format!("the task of a dev build call ended: {error}")),
        },
    }
}

impl DevWeb {
    /// Starts the engine for `app` and runs the first build. `Err` is a failure of the setup (the app directory, the
    /// React Compiler setting, the routes); a build error of the app is `Ok` with `Task::build` an `Err`.
    ///
    /// # Errors
    ///
    /// `BuildError::AppDir` when `app` cannot be made canonical; the errors of the React Compiler setting and cache,
    /// of the route scan, of the tsconfig, of the env files and of the uniwind setup, as `build_web` gives them; and
    /// `BuildError::Bundler` when the engine cannot start.
    pub async fn start(app: &Path, options: DevOptions) -> Result<(DevWeb, Task), BuildError> {
        let (core, task) = Core::start(app, None, options).await?;
        Ok((DevWeb { core: Arc::new(core) }, task))
    }

    /// As `start`, with the plain file `entry` (relative to `dir`) as the only entry and no routes, for the tests of the
    /// runtime.
    ///
    /// # Errors
    ///
    /// The errors of `start`.
    #[doc(hidden)]
    pub async fn start_plain_for_tests(dir: &Path, entry: &str, options: DevOptions) -> Result<(DevWeb, Task), BuildError> {
        let (core, task) = Core::start(dir, Some(entry), options).await?;
        Ok((DevWeb { core: Arc::new(core) }, task))
    }

    /// One task for `changes`. Waits until the task ended.
    pub async fn change(&self, changes: &[FileChange]) -> Task {
        let core = self.core.clone();
        let changes = changes.to_vec();
        joined(ferrobase_spawn::spawn(async move { core.change(&changes).await })).await
    }

    /// Reads the routes again and builds everything in the same engine.
    ///
    /// # Errors
    ///
    /// A route error of `scan_routes`, and `BuildError::Bundler` when the engine is closed.
    pub async fn full_build(&self) -> Result<Task, BuildError> {
        let core = self.core.clone();
        joined(ferrobase_spawn::spawn(async move { core.full_build().await })).await
    }

    /// The lazy chunk of the proxy module `id` for the client `client`. Reads no file for an id that is no lazy route
    /// of the build.
    ///
    /// The compile adds the route to the engine's graph and links nothing; the engine then rebuilds the app with the
    /// route in it. This call waits for that build and judges it as a task: a missing export of the route is found
    /// there (rule D35), and an error of that build is an error of the compile, and the route leaves the build again.
    /// A route that an earlier call judged with no error, with no `change` or `full_build` since, gives the output and
    /// the warnings of the last build that built and does not wait (ruling (b) of Task 2); the engine's rebuild still
    /// runs.
    ///
    /// A chunk is shared by route and content (final review, item 1): when such a judged route was compiled for a page
    /// whose record in the engine (its ship map and the modules that its entry ran) is the record of this page, and
    /// that page reported the chunk as run, this page gets the same chunk, with its name, and nothing compiles. Each
    /// new page of a route with no edit is such a page. The page reports the chunk with [`DevWeb::delivered_by`]. The
    /// engine keeps a chunk until no page holds it ([`DevWeb::remove_client`]).
    ///
    /// # Errors
    ///
    /// `id` is the id as a page sees it (D31): `<file>?rolldown-lazy=1` relative to the app, or the token `@ext/<n>` of
    /// a file outside the app ([`ExternalIds`]).
    ///
    /// `LazyError::Unknown` for an id that is not one of `lazy_ids` or of a dynamic import of the build (an absolute
    /// id and an id that leaves the app too), and for the client [`OBSERVER`]; `LazyError::Failed` with the errors of
    /// the compile (the plugin's first, as in a task) or of the build that follows it.
    pub async fn lazy(&self, id: &str, client: &str) -> Result<LazyChunk, LazyError> {
        let Some(engine_id) = engine_lazy_id(&self.core.app, &self.core.external, id) else {
            return Err(LazyError::Unknown);
        };
        if client == OBSERVER || !(self.lazy_ids().iter().any(|known| known == id) || self.core.is_proxy(&engine_id).await) {
            return Err(LazyError::Unknown);
        }
        let core = self.core.clone();
        let client = client.to_string();
        joined(ferrobase_spawn::spawn(async move { core.lazy(&engine_id, &client).await })).await
    }

    /// The proxy ids that `lazy` accepts for the routes, as a page sees them (relative to the app): one for each route
    /// file, sorted.
    #[must_use]
    pub fn lazy_ids(&self) -> Vec<String> {
        self.core.lazy_ids()
    }

    /// The page that the patch or lazy chunk `file` was made for reports that it ran: its modules are then the page's,
    /// and a later patch for the page carries them when they change. A name that the engine did not make does nothing.
    pub async fn delivered(&self, file: &str) {
        let compiled_for = lock(&self.core.chunks).get(file).map(|chunk| chunk.compiled_for.clone());
        match compiled_for {
            Some(client) => self.delivered_by(&client, file).await,
            None => self.core.engine.notify_payload_delivered(file).await,
        }
    }

    /// The page `client` reports that the patch or lazy chunk `file` ran. For a lazy chunk that the page got as a
    /// shared chunk ([`DevWeb::lazy`]), the engine records the chunk's modules for the page, as it does for the page
    /// of the compile. A chunk that the page did not get does nothing.
    pub async fn delivered_by(&self, client: &str, file: &str) {
        self.core.delivered_by(client, file).await;
    }

    /// Registers the client `client`: the HMR stage of each later task gives it one update. [`OBSERVER`] is always
    /// registered; a call with it does nothing.
    pub async fn register_client(&self, client: &str) {
        self.core.base.register_client(client).await;
    }

    /// Whether `path` is a source file of a native platform (`*.native.*`, `*.ios.*`, `*.android.*`), which the web
    /// build resolves for no import with no suffix. A change of one that [`DevWeb::module_files`] does not hold is
    /// nothing for the engine: the engine scans each changed file as an entry, and the file would join the web build,
    /// which the production web build never does (Review 16, item 7).
    #[must_use]
    pub fn native_only(path: &Path) -> bool {
        crate::resolve::is_native_source(path)
    }

    /// The file of each module that the engine's graph holds or held: each module id that is an absolute path, with no
    /// query. The session merges the changes of a batch with these (a `Delete` of a directory is a `Delete` of each). It
    /// gives the engine a changed path only when the path is one of these or is in [`DevWeb::missing`] (plan nb-g40, R1):
    /// the engine scans each path that it gets as an entry, so a file that no module uses would fail the build.
    #[must_use]
    pub fn module_files(&self) -> BTreeSet<PathBuf> {
        self.core
            .engine
            .get_module_ids()
            .iter()
            .map(ToString::to_string)
            .filter_map(|id| {
                let file = id.split_once('?').map_or(id.as_str(), |(file, _)| file);
                Path::new(file).is_absolute().then(|| PathBuf::from(file))
            })
            .collect()
    }

    /// What the failed imports of app code of the last tasks would read (plan nb-g40, R2, R3): the paths, and the roots
    /// below which a new file can repair one. A pair leaves the record when its import resolves, when its importer is
    /// read again or deleted, and at a full build. A library's own failed import is not in it: no change that the
    /// session sees can repair it.
    #[must_use]
    pub fn missing(&self) -> crate::MissingSet {
        lock(&self.core.state.missing).set()
    }

    /// Says that the session dropped a change that it did not give the engine: a `Create`, a `Delete`, or a change of a
    /// file named `package.json` (plan nb-g40, R10). The next `change` or `full_build` clears the resolver cache first.
    pub fn note_dropped(&self) {
        self.core.base.note_dropped();
    }

    /// Whether the build prepares React Fast Refresh (the option of the start).
    #[must_use]
    pub fn fast_refresh(&self) -> bool {
        self.core.fast_refresh
    }

    /// With Fast Refresh: the refresh script that the dev page runs as a module before the entry, at [`REFRESH_PATH`]
    /// (spec 22, the blocker fix of Task 30). It puts the app's `react-refresh` into React's global hook, so no order of
    /// the chunks can start `react-dom` first. `None` with no Fast Refresh.
    #[must_use]
    pub fn refresh_script(&self) -> Option<Arc<str>> {
        self.core.refresh_script.clone()
    }

    /// Makes each `lazy` call wait, after its compile and its build, before it records the route for its client, until
    /// the guard is dropped. A test hook, for a client that goes while its call runs.
    #[cfg(feature = "test-support")]
    pub async fn hold_lazy_ends(&self) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        self.core.lazy_gate.clone().write_owned().await
    }

    /// Removes the client `client` (a page that closed; a reload is a new client): it gets no more updates, the engine
    /// drops its payloads that wait, and it holds no route any more. A route that no other page holds then leaves
    /// the build at its next failure, as a route that no page ever held. [`OBSERVER`] is never removed; a call with it
    /// does nothing.
    ///
    /// Returns the file names of the lazy chunks that no page holds after the removal: the caller stops serving them.
    pub async fn remove_client(&self, client: &str) -> Vec<String> {
        if !self.core.base.remove_client(client).await {
            return Vec::new();
        }
        let mut chunks = lock(&self.core.chunks);
        let mut released: Vec<String> = chunks
            .iter_mut()
            .filter_map(|(file, chunk)| (chunk.holders.remove(client) && chunk.holders.is_empty()).then(|| file.clone()))
            .collect();
        self.core.prune(&mut chunks);
        released.sort();
        released
    }

    /// The count of the modules that the last patch of [`OBSERVER`] carried (for a test).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn observer_patch_modules(&self) -> usize {
        self.core.observer_factories.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The count of the `lazy` calls that waited for the rebuild after their compile (for a test).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn lazy_waits(&self) -> usize {
        self.core.waits.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The count of the builds of the engine that ended (for a test).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn builds_ended(&self) -> usize {
        self.core.builds.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Waits until a lazy compile ended, also of a call whose future is dropped later (for a test). A compile that
    /// ended before the wait began counts.
    #[cfg(feature = "test-support")]
    pub async fn lazy_compile_ended(&self) {
        self.core.compiled.notified().await;
    }

    /// The count of the parses of the importer search since the start (for the measurement test).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn importer_parses(&self) -> usize {
        lock(&self.core.exports).parses
    }

    /// The count of the importers of the module `file` in the engine's graph (for the measurement test).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn importers_of(&self, file: &Path) -> usize {
        self.core.engine.get_module_info(&file.to_string_lossy()).map_or(0, |info| info.importers.len())
    }

    /// The count of the files of the asset sink and of their bytes (for the measurement test of a long session).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn sink_size(&self) -> (usize, usize) {
        self.core.state.assets.size()
    }

    /// The sizes of what the session keeps (for the tests and the measurement test of a long session).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn kept(&self) -> Kept {
        let core = &self.core;
        let resolved = lock(&core.state.resolved);
        let generation = core.generation.load(std::sync::atomic::Ordering::SeqCst);
        let chunks = lock(&core.chunks);
        Kept {
            engine_modules: core.engine.get_module_ids().len(),
            held_routes: lock(&core.clients).values().flatten().collect::<HashSet<_>>().len(),
            resolution_importers: resolved.len(),
            resolutions: resolved.values().map(BTreeMap::len).sum(),
            parsed_modules: lock(&core.exports).len(),
            lazy_chunks: chunks.len(),
            old_lazy_chunks: chunks.values().filter(|chunk| chunk.generation != generation).count(),
            lazy_chunk_bytes: chunks.values().map(|chunk| chunk.code.len() + chunk.map.as_ref().map_or(0, String::len)).sum(),
        }
    }

    /// The count of the lazy compiles that the engine ran (for a test).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn lazy_compiles(&self) -> usize {
        self.core.compiles.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Closes the engine. A call whose future was dropped still has its task; the close waits for its build.
    ///
    /// # Errors
    ///
    /// `BuildError::Bundler` when the plugins' `closeBundle` hook fails.
    pub async fn close(self) -> Result<(), BuildError> {
        let _turn = self.core.turn.lock().await;
        self.core.engine.close().await.map_err(BuildError::Bundler)
    }
}

impl Core {
    /// The body of [`DevWeb::start`]; with `plain`, of [`DevWeb::start_plain_for_tests`].
    async fn start(app: &Path, plain: Option<&str>, options: DevOptions) -> Result<(Core, Task), BuildError> {
        let app = app.canonicalize().map_err(|source| BuildError::AppDir { path: app.to_path_buf(), source })?;
        let react_compiler = setting(&app, options.react_compiler)?;
        let cache = Cache::open(react_compiler, options.cache.as_deref(), &[], &app)?;
        let client = options.watch.client_packages();
        let build = options.watch.build_identity();
        check_client_packages(&app, &client)?;
        let scan = if plain.is_some() { RouteScan::default() } else { scan_routes_with(&app, ClientTarget::Web, &client)? };
        let tsconfig = Tsconfig::load(&app)?;
        let public = PublicEnv::load(&app, &options.env, EnvMode::Development)?;
        let uniwind = Uniwind::detect(&app)?;
        let absorbed = AbsorbedAliases::of_app(&app, Side::Web)?;
        let runtime = if options.fast_refresh { preamble::refresh_runtime(&app)? } else { None };
        let (fast_refresh, unavailable) = fast_refresh_state(options.fast_refresh, runtime.as_deref());
        // A name only: the engine writes nothing (`skip_write`).
        let out = app.join(".ferrobase-dev");
        let inputs = BuildInputs {
            app: &app,
            out: &out,
            minify: false,
            source_maps: &SourceMaps::Served,
            scan: &scan,
            client: &client,
            build: &build,
            tsconfig: tsconfig.as_ref(),
            public: &public,
            uniwind: uniwind.as_ref(),
            absorbed: &absorbed,
            react_compiler,
            cache: cache.as_ref(),
            watch: &options.watch,
            mode: Mode::Dev { fast_refresh },
            refresh_runtime: runtime.as_deref(),
        };
        let step = react_compiler_step(&inputs)?;
        let routes = RouteState::of(&app, &scan, &client, &build, options.watch.package_imports())?;
        let help_warnings = routes.help_warnings.clone();
        let state = PluginState::new(AssetSink::memory(), routes);
        let plugin = web::plugin(&inputs, &state, step.as_ref().ok().cloned())?;
        let defines = client_defines(ClientTarget::Web, &app_name(&app), &public, EnvMode::Development);
        let mut bundler_options = web::options(&inputs, true, Arc::default(), defines);
        if let Some(entry) = plain {
            bundler_options.input = Some(vec![InputItem { name: Some("entry".into()), import: format!("./{entry}") }]);
        }
        let base = EngineCore::new(BundlerConfig::new(bundler_options, vec![Arc::new(Pluginable::new(plugin))]))?;
        let refresh_script = match runtime.as_deref().filter(|_| fast_refresh) {
            Some(runtime) => Some(Arc::<str>::from(preamble::refresh_script(runtime)?)),
            None => None,
        };
        let dev = Core {
            base,
            app,
            watch: options.watch.clone(),
            fast_refresh,
            refresh_script,
            engine_number: options.engine,
            external: options.external_ids,
            state,
            step,
            exports: Mutex::default(),
            compiled: tokio::sync::Notify::new(),
            waits: std::sync::atomic::AtomicUsize::new(0),
            generation: std::sync::atomic::AtomicU64::new(0),
            judged: Mutex::default(),
            current: Mutex::default(),
            chunks: Mutex::default(),
            uses: std::sync::atomic::AtomicU64::new(0),
            #[cfg(feature = "test-support")]
            compiles: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "test-support")]
            lazy_gate: Arc::default(),
            #[cfg(feature = "test-support")]
            observer_factories: std::sync::atomic::AtomicUsize::new(0),
        };
        dev.run().await?;
        dev.settle(None).await;
        let mut task = dev.take_task().await;
        // The first build: no page holds an earlier output.
        task.page_change = PageChange::None;
        task.warnings.splice(0..0, scan.warnings.iter().map(|w| Diagnostic::new("route_warning", w.clone())).chain(help_warnings));
        task.warnings.extend(unavailable);
        Ok((dev, task))
    }

    /// The body of [`DevWeb::change`].
    async fn change(&self, changes: &[FileChange]) -> Task {
        let changed: FxIndexMap<PathBuf, WatcherChangeKind> = changes
            .iter()
            .map(|change| {
                let kind = match change.kind {
                    ChangeKind::Create => WatcherChangeKind::Create,
                    ChangeKind::Update => WatcherChangeKind::Update,
                    ChangeKind::Delete => WatcherChangeKind::Delete,
                };
                (change.path.clone(), kind)
            })
            .collect();
        let _turn = self.turn.lock().await;
        self.begin().await;
        self.new_generation();
        forget_deleted(&self.state.missing, |path| lock(&self.state.routes).owners.canonical_forms(path), changes);
        let deletes_a_module = changes
            .iter()
            .any(|change| change.kind == ChangeKind::Delete && self.engine.get_module_info(&change.path.to_string_lossy()).is_some());
        // A deleted module is never transformed again, so its old imports would stay in the map and the import chain of a
        // later refusal could start at it.
        forget_deleted_edges(&self.state.resolved, changes);
        self.clear_resolver_cache_if_dropped().await;
        self.engine.ensure_task_with_changed_files(changed).await;
        self.settle(None).await;
        if !deletes_a_module {
            return self.finish_change().await;
        }
        // The HMR stage of the task starts the update of a deleted module from its importers, so its result is right.
        // The build after it scans each changed file again, as an entry, and a deleted file cannot be resolved
        // ("Cannot resolve entry module"): its result says nothing about the files (an editor rename or a `git
        // checkout` is such a batch, review of Task 1), so it is dropped.
        let hmr_failed = {
            let mut pending = lock(&self.pending);
            pending.output = None;
            pending.hmr_error.is_some()
        };
        if hmr_failed {
            // The errors of the HMR stage are the task's: an importer of the deleted module fails as in production.
            // No full build runs: a full build that fails makes the engine run the next change as a full build with
            // no HMR stage, and the page would get nothing (review of Task 12, p1, p2, p4). After this failed task the
            // engine runs the HMR stage again for the next change, with the files that failed.
            return self.finish_change().await;
        }
        // The updates are kept, and one full build reads the graph again from the entry: an importer of the deleted
        // module resolves the module that took its place, or fails as in production, and the deleted module leaves the
        // module table. A closed engine runs nothing; the task then has no output, which is its error.
        if self.trigger_full_build().is_ok() {
            let _ = self.engine.wait_for_ongoing_bundle().await;
        }
        self.settle(None).await;
        self.finish_change().await
    }

    /// The task of a change. After a good task, the failed imports of each importer that left the graph leave the record
    /// (plan nb-g40, R3), so that they do not count against its cap: a module of the graph that the task built has no
    /// failed import, and a lazy route and each pair of its lazy compiles stay while its proxy is imported. After a failed task the graph can be
    /// partial, so the record stays as it is.
    async fn finish_change(&self) -> Task {
        let task = self.take_task().await;
        if task.build.is_ok() {
            let imported = |id: &str| {
                self.engine
                    .get_module_info(id)
                    .is_some_and(|info| info.is_entry || !info.importers.is_empty() || !info.dynamic_importers.is_empty())
            };
            // The engine is asked with no lock of the record held.
            let ids = lock(&self.state.missing).importers();
            let live: BTreeSet<String> =
                ids.into_iter().filter(|id| imported(id) || imported(&format!("{id}{LAZY_PROXY_QUERY}"))).collect();
            // A module that a failed lazy compile brought in has no importer in the graph (the compile's modules were
            // reverted): its pair stays while the proxy of that compile's entry is imported.
            lock(&self.state.missing)
                .retain_importers(|importer, origin| live.contains(importer) || origin.is_some_and(|entry| live.contains(entry)));
        }
        task
    }

    /// The source can differ from that of an earlier visit: a new generation, and the kept chunks that no page holds go.
    fn new_generation(&self) {
        self.generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.prune(&mut lock(&self.chunks));
    }

    /// Starts a full build of the engine. Its scan resolves each import again, so the roots of the one-copy backstop
    /// start empty; a partial scan keeps them (`OneCopyRoots::clear_roots`).
    fn trigger_full_build(&self) -> rolldown_error::BuildResult<()> {
        self.state.one_copy.clear_roots();
        self.engine.trigger_full_build()
    }

    /// The start of a turn: what an earlier call left behind is dropped. A call whose future was dropped (a page that
    /// went away) can leave a running build, its results in `pending` and the plugin's findings; they belong to no
    /// caller.
    async fn begin(&self) {
        // A closed engine has nothing running; the call that follows gives the error.
        let _ = self.engine.wait_for_ongoing_bundle().await;
        let _ = self.take_task().await;
        self.settle(None).await;
    }

    /// The end of each run of the engine (a task, a lazy compile, the build that follows it).
    ///
    /// Rolldown marks the load of each module complete one time, and checks it with a `debug_assert!`
    /// (`rolldown_plugin-1.3.2/src/plugin_driver/mod.rs:190`). It clears the mark only for the files that a scan names
    /// as changed. A module whose load failed, or that a failed scan loaded and then dropped, keeps its mark, and a
    /// later scan that loads it as a new module marks it again. So the marks of every module that a run can have
    /// loaded are cleared, when no build runs: nothing waits on them then (no plugin of the build calls `this.load`),
    /// and the next load of each starts from no mark.
    ///
    /// "Every module" is the union of three lists, because a module can be in one only: each module that the graph of
    /// the engine holds or held (Rolldown records a module there when its load starts, also one that then fails); each
    /// module that our `load` hook saw; and each proxy of a lazy import (Rolldown's lazy plugin loads a proxy, so our
    /// hook never sees it). A `data:` module and a helper of Oxc's runtime are in the graph's list.
    ///
    /// The call waits for a running build first: a build that runs on (the rebuild after a visit that did not wait,
    /// ruling (b) of Task 2) could mark a module after its mark was cleared, and the mark would stay.
    ///
    /// After a failed lazy compile, `failed_proxy` is its proxy: it is marked as not asked for again. Else each later
    /// scan retries the proxy (Rolldown keeps it in its list of files to scan again), loads the broken route through it,
    /// and fails with the route's error, so no other route could open until the fix.
    async fn settle(&self, failed_proxy: Option<&str>) {
        // A closed engine runs nothing.
        let _ = self.engine.wait_for_ongoing_bundle().await;
        let mut ids: BTreeSet<String> = std::mem::take(&mut *lock(&self.state.loaded));
        ids.extend(self.engine.get_module_ids().iter().map(ToString::to_string));
        let bundler = self.engine.bundler();
        let bundler = bundler.lock().await;
        if let Some(context) = &bundler.lazy_compilation_context {
            ids.extend(context.lazy_entries.iter().map(|entry| entry.key().to_string()));
        }
        if let Some(handle) = &bundler.last_bundle_handle {
            let driver = handle.plugin_driver();
            for id in ids {
                driver.invalidate_context_load_module(&id.as_str().into());
            }
        }
        if let (Some(proxy), Some(context)) = (failed_proxy, &bundler.lazy_compilation_context) {
            context.fetched_entries.remove(proxy);
        }
    }

    /// The body of [`DevWeb::full_build`].
    async fn full_build(&self) -> Result<Task, BuildError> {
        let client = self.watch.client_packages();
        let build = self.watch.build_identity();
        check_client_packages(&self.app, &client)?;
        let scan = scan_routes_with(&self.app, ClientTarget::Web, &client)?;
        let state = RouteState::of(&self.app, &scan, &client, &build, self.watch.package_imports())?;
        let help_warnings = state.help_warnings.clone();
        let _turn = self.turn.lock().await;
        self.begin().await;
        self.new_generation();
        // The full build resolves each import again: a failed one records itself again.
        lock(&self.state.missing).clear();
        *lock(&self.state.routes) = state;
        self.clear_resolver_cache_if_dropped().await;
        self.trigger_full_build().map_err(BuildError::Bundler)?;
        self.engine.wait_for_ongoing_bundle().await.map_err(BuildError::Bundler)?;
        self.settle(None).await;
        let mut task = self.take_task().await;
        task.warnings.splice(0..0, scan.warnings.iter().map(|w| Diagnostic::new("route_warning", w.clone())).chain(help_warnings));
        Ok(task)
    }

    /// The body of [`DevWeb::lazy`], for an id that `lazy_ids` holds.
    async fn lazy(&self, id: &str, client: &str) -> Result<LazyChunk, LazyError> {
        let _turn = self.turn.lock().await;
        self.begin().await;
        // The record that the compile reads (`DevEngine::compile_lazy_entry` takes the same two maps).
        let record = self.record_of(client).await;
        if let Some(chunk) = self.shared_chunk(id, client, record.as_ref()).await {
            return Ok(chunk);
        }
        #[cfg(feature = "test-support")]
        self.compiles.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _origin = LazyOrigin::start(&self.state.missing, id);
        // A compile resolves the imports of the route: a change that the session dropped clears the cache first, as
        // before a task (plan nb-g40, R10).
        self.clear_resolver_cache_if_dropped().await;
        // The compile queues a rebuild before it returns, and the rebuild's `build_start` can empty the one-copy backstop
        // before the files of the compile are judged (below): the hold keeps them.
        let one_copy = self.state.one_copy.hold();
        let compiled = match self.engine.compile_lazy_entry(id.to_string(), client.to_string()).await {
            Ok(compiled) => compiled,
            Err(error) => {
                let errors = match self.state.take_error() {
                    Some(error) => error.diagnostics(),
                    None => dedup(error.into_vec().iter().map(|d| Diagnostic::from_rolldown(d, &self.app)).collect()),
                };
                // The proxy is marked as not asked for (see `settle`). A route that a page holds stays in the graph all
                // the same, and its fix reaches the page (`u3_a_route_that_a_page_holds_stays_when_its_compile_fails_for_another_page`).
                self.settle(Some(id)).await;
                // The compile ran no task: what the plugin found while it ran belongs to no later task.
                let _ = self.take_task().await;
                return Err(LazyError::Failed(errors));
            }
        };
        // A lazy compile runs no `build_end`, and the build that the engine queued after it starts the files of the
        // one-copy backstop empty: the files that the compile recorded are judged now, from the hold. The route then leaves the build, as
        // after a failed build with it (below).
        if let Err(error) = one_copy.report() {
            let _ = self.engine.ensure_latest_bundle_output().await;
            self.settle(None).await;
            let _ = self.take_task().await;
            self.after_failure(id).await;
            return Err(LazyError::Failed(error.diagnostics()));
        }
        // The chunk loads from `/__ferrobase/dev/lazy?id=…`, where a relative map name would resolve to no payload.
        let map_url = compiled.sourcemap_filename.as_deref().map(|map| payload_url(self.engine_number, map));
        let code = with_delivery(&page_lazy_ids(&compiled.code, &self.app, &self.external), &compiled.filename, map_url.as_deref());
        let map = compiled.sourcemap.as_deref().map(page_map);
        self.compiled.notify_one();
        let generation = self.generation.load(std::sync::atomic::Ordering::SeqCst);
        // Ruling (b) of Task 2: a route that a visit judged, with no change since, has the same diagnostics. The call
        // does not wait for the rebuild that the engine queued after the compile; the rebuild still runs, and the next
        // call waits for it (`begin`). The route is in the last build that built, and the queued rebuild has the same
        // graph, so the call gives that build's output: a first visit of another route can have changed it since.
        let judged = lock(&self.judged).get(id) == Some(&generation);
        let current = if judged { lock(&self.current).clone() } else { None };
        if let Some((output, warnings)) = current {
            // Another page than the one of the first visit can ask: this page holds the route now too.
            self.hold(client, id).await;
            let chunk = LazyChunk { file: compiled.filename, code, map, map_file: compiled.sourcemap_filename, output, warnings };
            self.keep_chunk(id, generation, client, record, &chunk);
            return Ok(chunk);
        }
        self.waits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // When the build with the route fails, a route that no page holds leaves the build again (`after_failure`), as
        // after a failed compile: else each later build would hold it and fail with its error, and no other route could
        // open.
        if let Err(error) = self.engine.ensure_latest_bundle_output().await {
            let _ = self.take_task().await;
            self.after_failure(id).await;
            return Err(LazyError::Failed(error.into_vec().iter().map(|d| Diagnostic::from_rolldown(d, &self.app)).collect()));
        }
        self.settle(None).await;
        let task = self.take_task().await;
        if task.build.is_err() {
            self.after_failure(id).await;
        }
        match task.build {
            Ok(output) => {
                lock(&self.judged).insert(id.to_string(), generation);
                self.hold(client, id).await;
                let chunk = LazyChunk {
                    file: compiled.filename,
                    code,
                    map,
                    map_file: compiled.sourcemap_filename,
                    output,
                    warnings: task.warnings,
                };
                self.keep_chunk(id, generation, client, record, &chunk);
                Ok(chunk)
            }
            Err(errors) => Err(LazyError::Failed(errors)),
        }
    }

    /// The record of the registered client `client`: its ship map and the modules that its entry ran, sorted.
    async fn record_of(&self, client: &str) -> Option<(Stamps, Stamps)> {
        let clients = self.engine.clients.lock().await;
        let session = clients.get(client)?;
        Some((stamps(session.shipped.iter()), stamps(session.top_level_evaluated.iter())))
    }

    /// The kept chunk of the proxy `id` for a page with the record `record` (final review, item 1): a chunk of a route
    /// that a visit judged with no change since (as in ruling (b) of Task 2), whose compile read the same record, and
    /// whose modules are known. The page then holds the chunk and the route. `None` when the route must compile.
    async fn shared_chunk(&self, id: &str, client: &str, record: Option<&(Stamps, Stamps)>) -> Option<LazyChunk> {
        let (shipped, evaluated) = record?;
        let generation = self.generation.load(std::sync::atomic::Ordering::SeqCst);
        if lock(&self.judged).get(id) != Some(&generation) {
            return None;
        }
        let (output, warnings) = lock(&self.current).clone()?;
        let (file, code, map, map_file) = {
            let mut chunks = lock(&self.chunks);
            let (file, chunk) = chunks.iter_mut().find(|(_, chunk)| {
                chunk.proxy == id
                    && chunk.generation == generation
                    && matches!(chunk.carried, Carried::Known(_))
                    && chunk.shipped == *shipped
                    && chunk.evaluated == *evaluated
            })?;
            chunk.holders.insert(client.to_string());
            chunk.used = self.uses.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            (file.clone(), chunk.code.clone(), chunk.map.clone(), chunk.map_file.clone())
        };
        self.hold(client, id).await;
        Some(LazyChunk { file, code, map, map_file, output, warnings })
    }

    /// Keeps the chunk that the compile of the proxy `id` gave the client `client`, whose record was `record`.
    fn keep_chunk(&self, id: &str, generation: u64, client: &str, record: Option<(Stamps, Stamps)>, chunk: &LazyChunk) {
        // A client that the engine does not know has no record: its chunk is kept for it, and goes to no other page.
        let (shipped, evaluated, carried) = match record {
            Some((shipped, evaluated)) => (shipped, evaluated, Carried::Waiting),
            None => (Vec::new(), Vec::new(), Carried::Unknown),
        };
        // A client removed while its call ran holds nothing (as in `hold`): its chunk goes at once.
        let holders = if lock(&self.clients).contains_key(client) { HashSet::from([client.to_string()]) } else { HashSet::new() };
        let kept = KeptChunk {
            proxy: id.to_string(),
            generation,
            code: chunk.code.clone(),
            map: chunk.map.clone(),
            map_file: chunk.map_file.clone(),
            compiled_for: client.to_string(),
            shipped,
            evaluated,
            carried,
            holders,
            used: self.uses.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
        };
        let mut chunks = lock(&self.chunks);
        chunks.insert(chunk.file.clone(), kept);
        self.prune(&mut chunks);
    }

    /// Drops each kept chunk that no page holds and that no new page can get (of an older source, or with modules
    /// that are not known), and the oldest of the others past [`KEPT_UNHELD`].
    fn prune(&self, chunks: &mut HashMap<String, KeptChunk>) {
        let generation = self.generation.load(std::sync::atomic::Ordering::SeqCst);
        chunks
            .retain(|_, chunk| !chunk.holders.is_empty() || (chunk.generation == generation && matches!(chunk.carried, Carried::Known(_))));
        let mut unheld: Vec<(u64, String)> =
            chunks.iter().filter(|(_, chunk)| chunk.holders.is_empty()).map(|(file, chunk)| (chunk.used, file.clone())).collect();
        if let Some(over) = unheld.len().checked_sub(KEPT_UNHELD).filter(|over| *over > 0) {
            unheld.sort_unstable();
            for (_, file) in &unheld[..over] {
                chunks.remove(file);
            }
        }
    }

    /// The body of [`DevWeb::delivered_by`].
    async fn delivered_by(&self, client: &str, file: &str) {
        let kept = lock(&self.chunks)
            .get(file)
            .map(|chunk| (chunk.holders.contains(client), chunk.compiled_for == client, chunk.carried.clone(), chunk.shipped.clone()));
        let Some((holder, compiled_for, carried, basis)) = kept else {
            self.engine.notify_payload_delivered(file).await;
            return;
        };
        if !holder {
            return;
        }
        match (compiled_for, carried) {
            (true, Carried::Waiting) => {
                // The engine records the chunk's modules for the page of the compile; what it added is what the chunk
                // carries, when the page's ship map is still the one that the compile read.
                let before = self.record_of(client).await.map(|(shipped, _)| shipped);
                self.engine.notify_payload_delivered(file).await;
                let after = self.record_of(client).await.map(|(shipped, _)| shipped);
                let carried = match (before, after) {
                    (Some(before), Some(after)) if before == basis => {
                        let added: Stamps = after.into_iter().filter(|entry| before.binary_search(entry).is_err()).collect();
                        if added.is_empty() { Carried::Unknown } else { Carried::Known(added) }
                    }
                    _ => Carried::Unknown,
                };
                if let Some(chunk) = lock(&self.chunks).get_mut(file) {
                    chunk.carried = carried;
                }
            }
            (true, _) => self.engine.notify_payload_delivered(file).await,
            (false, Carried::Known(carried)) => {
                // As `notify_payload_delivered` writes it: each stamp only goes up.
                let mut clients = self.engine.clients.lock().await;
                if let Some(session) = clients.get_mut(client) {
                    for (id, stamp) in carried {
                        session.shipped.entry(id).and_modify(|held| *held = (*held).max(stamp)).or_insert(stamp);
                    }
                }
            }
            (false, _) => {}
        }
    }

    /// After the build with the route of the proxy `id` failed: a route that a page holds stays in the build (its error
    /// is the error of the pages that hold it, and its fix reaches them as a patch); any other route leaves it.
    async fn after_failure(&self, id: &str) {
        let held = lock(&self.clients).values().any(|routes| routes.contains(id));
        if held {
            self.settle(None).await;
        } else {
            self.drop_route(id).await;
        }
    }

    /// The page `client` holds the route of the proxy `id`: a visit gave it the route.
    /// For a registered client only: the check and the insert are under the lock that `remove_client` takes, so a
    /// client that goes while its call runs holds nothing after it.
    async fn hold(&self, client: &str, id: &str) {
        #[cfg(feature = "test-support")]
        let _gate = self.lazy_gate.read().await;
        if let Some(routes) = lock(&self.clients).get_mut(client) {
            routes.insert(id.to_string());
        }
    }

    /// Takes the route of the proxy `id` out of the build again, after the build with it failed. The failure can be a
    /// rule of ours (a missing export of app code, rule D35) on a build that Rolldown passed: then the module table
    /// holds the route, and an incremental build keeps each module of the table, also one that is no longer reached
    /// (a task that names the proxy as changed loads the proxy again as the stub, and the next build still fails with
    /// the route's error). So the proxy is marked as not asked for, and one full build reads the graph again from the
    /// entry, with no route that no page asked for. Its results belong to no caller.
    async fn drop_route(&self, id: &str) {
        self.settle(Some(id)).await;
        // A closed engine runs nothing; the next call gives the error.
        if self.trigger_full_build().is_ok() {
            let _ = self.engine.wait_for_ongoing_bundle().await;
        }
        self.settle(None).await;
        let _ = self.take_task().await;
    }

    /// Whether `id` is a lazy proxy that the engine made: each dynamic `import()` of the graph is one (fact R13), so a
    /// page asks for the module of a dynamic import of app code as it asks for a route. An id that no import made is
    /// none, and no file is read for it.
    async fn is_proxy(&self, id: &str) -> bool {
        let bundler = self.engine.bundler();
        let bundler = bundler.lock().await;
        bundler.lazy_compilation_context.as_ref().is_some_and(|context| context.lazy_entries.contains(id))
    }

    /// The body of [`DevWeb::lazy_ids`].
    fn lazy_ids(&self) -> Vec<String> {
        let routes = lock(&self.state.routes);
        routes
            .files
            .iter()
            .map(|file| match page_file(file) {
                Some(file) => format!("{file}{LAZY_PROXY_QUERY}"),
                // A route file of a companion above the app (`../node_modules/<npm>/…`) or of a package outside the app
                // (`ferrobase:packages/file/…`, whose source is outside the app): a page sees a token of its source, as
                // for any file outside the app (`page_lazy_ids`).
                None => self.external.token(&format!("{}{LAZY_PROXY_QUERY}", routes.source_of(&self.app, file).display())),
            })
            .collect()
    }

    /// What the last task gave, each part taken, with the observer's update in place of an update in the task: its
    /// patch is reported as run, so that its record of the modules follows the output.
    ///
    /// A task that built with no update of the observer ran no HMR stage: it was a full build. That is a call of
    /// `full_build`, the full build after a delete, or a change that the engine ran as a full build (after a full build
    /// that failed, the engine runs the next change so, with no updates). No page can know what changed then, so each
    /// registered client with no update gets a reload, and `page_change` is that reload (review of Task 12).
    async fn take_task(&self) -> Task {
        let mut task = self.collect();
        let (observer, mut pages): (Vec<ClientUpdate>, Vec<ClientUpdate>) =
            std::mem::take(&mut task.updates).into_iter().partition(|update| update.client() == OBSERVER);
        let full_build = self.reload_after_full_build(task.build.is_ok(), &observer, &mut pages);
        task.updates = pages;
        task.page_change = page_change(observer.iter().chain(&task.updates), full_build);
        #[cfg(feature = "test-support")]
        for update in &observer {
            if let ClientUpdate::Patch { patch, .. } = update {
                self.observer_factories.store(patch.code.matches("registerFactory(").count(), std::sync::atomic::Ordering::SeqCst);
            }
        }
        self.observer_ran(&observer).await;
        task
    }

    /// What the last task gave: the callbacks' results, the plugin's findings and the React Compiler tally, each taken.
    /// Its `page_change` is `None`; `take_task` sets it.
    fn collect(&self) -> Task {
        let pending = self.take_pending();
        let app = self.app.as_path();
        let (react_compiler, mut warnings) = match &self.step {
            Ok(step) => step.finish(),
            Err(state) => (off_report(state), Vec::new()),
        };
        let transformed = std::mem::take(&mut *lock(&self.state.transformed)).into_iter().collect();
        let plugin_error = self.state.take_error();
        let env_report = std::mem::take(&mut *lock(&self.state.env_report));
        let updates = pending.updates.into_iter().map(|update| client_update(&self.app, &self.external, update)).collect();
        let mut errors: Vec<Diagnostic> = Vec::new();
        let mut rolldown_warnings = pending.asset_warnings;
        match pending.output {
            Some(Ok(output)) => {
                rolldown_warnings.extend(output.warnings);
                let mut assets = output.assets;
                assets.extend(pending.assets);
                if let Some(error) = pending.hmr_error {
                    errors.extend(error.into_vec().iter().map(|d| Diagnostic::from_rolldown(d, app)));
                }
                let (shims, rolldown_warnings): (Vec<BuildDiagnostic>, Vec<BuildDiagnostic>) =
                    rolldown_warnings.into_iter().partition(|w| w.kind().to_string() == "SHIMMED_EXPORT");
                let owners = lock(&self.state.routes).owners.clone();
                let explained = self.explain(&shims, &owners);
                if let Some(error) = plugin_error {
                    return Task {
                        build: Err(error.diagnostics()),
                        updates,
                        page_change: PageChange::None,
                        warnings,
                        react_compiler,
                        transformed,
                    };
                }
                // `ferrobase build` runs with no shims first. A missing export fails that run: when the importer of one
                // is app code, the build stops with every missing export as an error and none of the run's warnings;
                // when all are of library code, they are warnings, and the second run, with shims, gives the rest of
                // the warnings (a member of a namespace is then a shim, not an `IMPORT_IS_UNDEFINED`).
                let (missing, undefined): (Vec<BuildDiagnostic>, Vec<BuildDiagnostic>) =
                    explained.found.into_iter().partition(|d| d.kind().to_string() == "MISSING_EXPORT");
                let library_shims: Vec<Diagnostic> = explained
                    .shims
                    .iter()
                    .filter_map(|(exporter, name)| {
                        shims.iter().find(|d| d.exporter().as_ref() == Some(exporter) && d.binding().as_ref() == Some(name))
                    })
                    .map(|shim| Diagnostic { code: "missing_export".into(), ..Diagnostic::from_rolldown(shim, app) })
                    .collect();
                let app_fails = !explained.unexplained.is_empty()
                    || !explained.peer_missing.is_empty()
                    || missing.iter().any(|d| !is_dependency_missing_export(d, app, &owners));
                if app_fails {
                    errors.extend(explained.peer_missing);
                    errors.extend(missing.iter().map(|d| Diagnostic::from_rolldown(d, app)));
                    errors.extend(explained.unexplained);
                    errors.extend(library_shims);
                    return Task {
                        build: Err(dedup(errors)),
                        updates,
                        page_change: PageChange::None,
                        warnings,
                        react_compiler,
                        transformed,
                    };
                }
                let first_run_failed = !missing.is_empty() || !library_shims.is_empty();
                warnings.extend(missing.iter().map(|d| Diagnostic::from_rolldown(d, app)));
                warnings.extend(library_shims);
                let undefined = if first_run_failed { Vec::new() } else { undefined };
                for warning in undefined.into_iter().chain(rolldown_warnings) {
                    match sort_warning(&warning, app, &owners) {
                        Kind::Dropped => {}
                        Kind::Error => errors.push(Diagnostic::from_rolldown(&warning, app)),
                        Kind::Warning => warnings.push(Diagnostic::from_rolldown(&warning, app)),
                    }
                }
                warnings.extend(env_report.warnings(ClientTarget::Web));
                if !errors.is_empty() {
                    return Task {
                        build: Err(dedup(errors)),
                        updates,
                        page_change: PageChange::None,
                        warnings,
                        react_compiler,
                        transformed,
                    };
                }
                let output = self.output(&assets);
                *lock(&self.current) = Some((output.clone(), warnings.clone()));
                Task { build: Ok(output), updates, page_change: PageChange::None, warnings, react_compiler, transformed }
            }
            Some(Err(error)) => {
                let build = match plugin_error {
                    Some(error) => error.diagnostics(),
                    None => dedup(error.into_vec().iter().map(|d| Diagnostic::from_rolldown(d, app)).collect()),
                };
                Task { build: Err(build), updates, page_change: PageChange::None, warnings, react_compiler, transformed }
            }
            None => {
                // The plugin's finding first, as for a failed build: the HMR stage's error is then "the plugin threw".
                let error = match (plugin_error, pending.hmr_error) {
                    (Some(error), _) => error.diagnostics(),
                    (None, Some(error)) => dedup(error.into_vec().iter().map(|d| Diagnostic::from_rolldown(d, app)).collect()),
                    (None, None) => vec![Diagnostic::new("dev_engine", "the dev engine ended the task with no output")],
                };
                Task { build: Err(error), updates, page_change: PageChange::None, warnings, react_compiler, transformed }
            }
        }
    }

    /// The importers of the missing exports that `shims` (Rolldown's `SHIMMED_EXPORT` warnings) name: see `exports`.
    fn explain(&self, shims: &[BuildDiagnostic], owners: &ClientOwners) -> exports::Explained {
        let shims: Vec<(String, String)> = shims.iter().filter_map(|shim| shim.exporter().zip(shim.binding())).collect();
        if shims.is_empty() {
            return exports::Explained::default();
        }
        let graph = EngineGraph { engine: &self.engine, resolved: &self.state.resolved };
        exports::explain(&shims, &graph, &self.app, owners, owners.imports(), &mut lock(&self.exports))
    }

    /// The files of `assets` and of the asset sink, by `assets/<name>`. The sink first drops the assets of the modules
    /// that no module imports any more (fact U8: else it keeps one file for each asset that a task ever added).
    fn output(&self, assets: &[Output]) -> DevOutput {
        // A module is live while a module imports it, statically or by `import()`. A dynamic import reaches a module
        // through its lazy proxy (fact R13), and the engine records no importer for the module that a lazy compile
        // added: the importer is then the proxy's.
        let imported =
            |id: &str| self.engine.get_module_info(id).is_some_and(|info| !info.importers.is_empty() || !info.dynamic_importers.is_empty());
        self.state.assets.keep_live(|module| imported(module) || imported(&format!("{module}{LAZY_PROXY_QUERY}")));
        let mut files: BTreeMap<String, Arc<[u8]>> =
            self.state.assets.files().into_iter().map(|(name, bytes)| (name, bytes.into())).collect();
        for output in assets {
            match output {
                Output::Chunk(chunk) => {
                    files.insert(
                        format!("assets/{}", chunk.filename),
                        page_lazy_ids(&chunk.code, &self.app, &self.external).as_bytes().into(),
                    );
                    if let Some(map) = &chunk.map {
                        files
                            .entry(format!("assets/{}.map", chunk.filename))
                            .or_insert_with(|| page_map(&map.to_json_string()).into_bytes().into());
                    }
                }
                // Rolldown gives the map of a chunk as an asset too.
                Output::Asset(asset) if asset.filename.ends_with(".map") => {
                    let map = page_map(&String::from_utf8_lossy(asset.source.as_bytes()));
                    files.insert(format!("assets/{}", asset.filename), map.into_bytes().into());
                }
                Output::Asset(asset) => {
                    files.insert(format!("assets/{}", asset.filename), asset.source.as_bytes().into());
                }
            }
        }
        let css_files = lock(&self.state.css_order).iter().map(|file| canonical(file)).collect();
        DevOutput { files, entry: "assets/entry.js".to_string(), css_files }
    }
}

/// What the dev build does with a warning of Rolldown.
pub(crate) enum Kind {
    Dropped,
    Error,
    Warning,
}

/// The rules of the production build (`build_web_in_span`): a directive and a broken map are dropped; an unresolved
/// import is an error; a missing export (found by `exports`) is a warning when its importer is library code and an
/// error when it is app code.
pub(crate) fn sort_warning(warning: &BuildDiagnostic, app: &Path, owners: &ClientOwners) -> Kind {
    match warning.kind().to_string().as_str() {
        "MODULE_LEVEL_DIRECTIVE" | "SOURCEMAP_BROKEN" => Kind::Dropped,
        "UNRESOLVED_IMPORT" => Kind::Error,
        "MISSING_EXPORT" if is_dependency_missing_export(warning, app, owners) => Kind::Warning,
        "MISSING_EXPORT" => Kind::Error,
        _ => Kind::Warning,
    }
}

/// The engine's graph and the plugin's record of the resolutions, for `exports`.
pub(crate) struct EngineGraph<'a> {
    pub(crate) engine: &'a DevEngine,
    pub(crate) resolved: &'a Mutex<Resolutions>,
}

impl exports::Graph for EngineGraph<'_> {
    fn importers(&self, id: &str) -> Option<Vec<String>> {
        self.engine.get_module_info(id).map(|info| info.importers.iter().map(ToString::to_string).collect())
    }

    fn code(&self, id: &str) -> Option<String> {
        self.engine.get_module_info(id).and_then(|info| info.code.as_ref().map(ToString::to_string))
    }

    fn resolved(&self, importer: &str, specifier: &str) -> Option<String> {
        lock(self.resolved).get(importer).and_then(|imports| imports.get(specifier).cloned())
    }
}

/// While it lives, each failed import that the record gets is marked with the lazy entry `id` whose compile runs (plan
/// nb-g40, R3): `Core::finish_change` keeps such a pair while the entry's proxy is imported. The mark ends on each way
/// out of the compile (a drop).
struct LazyOrigin<'a> {
    missing: &'a Mutex<crate::resolve::MissingImports>,
}

impl<'a> LazyOrigin<'a> {
    fn start(missing: &'a Mutex<crate::resolve::MissingImports>, id: &str) -> Self {
        lock(missing).set_origin(Some(id.to_string()));
        Self { missing }
    }
}

impl Drop for LazyOrigin<'_> {
    fn drop(&mut self) {
        lock(self.missing).set_origin(None);
    }
}

/// Plan nb-g40, R3: the failed imports of each importer that `changes` delete, or that lies below a deleted directory,
/// leave the record of the engine. A deleted link of a package (R5) also names the canonical paths below its target
/// (`canonical_forms`: `ClientOwners::canonical_forms` of the build), where the ids of the package's modules are. It is
/// called before the record is locked.
pub(crate) fn forget_deleted(
    missing: &Mutex<crate::resolve::MissingImports>,
    canonical_forms: impl Fn(&Path) -> Vec<PathBuf>,
    changes: &[FileChange],
) {
    let deleted: Vec<PathBuf> = changes
        .iter()
        .filter(|change| change.kind == ChangeKind::Delete)
        .flat_map(|change| std::iter::once(change.path.clone()).chain(canonical_forms(&change.path)))
        .collect();
    let mut missing = lock(missing);
    for path in &deleted {
        missing.forget_below(path);
    }
}

pub(crate) fn dedup(mut found: Vec<Diagnostic>) -> Vec<Diagnostic> {
    let mut seen = BTreeSet::new();
    found.retain(|d| seen.insert((d.code.clone(), d.file.clone(), d.line, d.column, d.message.clone())));
    found
}

fn client_update(app: &Path, external: &ExternalIds, update: ClientHmrUpdate) -> ClientUpdate {
    let client = update.client_id;
    match update.update {
        HmrUpdate::Patch(patch) => ClientUpdate::Patch {
            client,
            patch: Patch {
                // A patch loads from its payload URL, beside its map: the relative name of the map resolves to it.
                code: with_delivery(&page_lazy_ids(&patch.code, app, external), &patch.filename, None),
                file: patch.filename,
                map: patch.sourcemap.map(|map| page_map(&map)),
                map_file: patch.sourcemap_filename,
                seq: patch.seq,
                changed_ids: patch.changed_ids.iter().map(|id| crate::page_ids::page_module_id(id, app, &external.1)).collect(),
            },
        },
        HmrUpdate::FullReload { reason } => ClientUpdate::FullReload { client, reason },
        HmrUpdate::Noop => ClientUpdate::Noop { client },
    }
}

impl ClientUpdate {
    /// The client id of the update.
    #[must_use]
    pub fn client(&self) -> &str {
        match self {
            ClientUpdate::Patch { client, .. } | ClientUpdate::FullReload { client, .. } | ClientUpdate::Noop { client } => client,
        }
    }
}

/// The reason of the reload after a full build.
pub(crate) const FULL_BUILD: &str = "full build";

/// The strongest of `updates`: a reload (the reason of the first), then a patch; else a reload "full build" when
/// `reload_for_full_build`; else nothing.
pub(crate) fn page_change<'a>(updates: impl Iterator<Item = &'a ClientUpdate> + Clone, reload_for_full_build: bool) -> PageChange {
    if let Some(reason) = updates.clone().find_map(|update| match update {
        ClientUpdate::FullReload { reason, .. } => Some(reason),
        _ => None,
    }) {
        return PageChange::Reload(reason.clone());
    }
    if updates.clone().any(|update| matches!(update, ClientUpdate::Patch { .. })) {
        return PageChange::Code;
    }
    if reload_for_full_build {
        return PageChange::Reload(FULL_BUILD.to_string());
    }
    PageChange::None
}

/// `code` with the statement that reports the payload `file` as run (`__rolldown_runtime__.payloadDelivered`, fact
/// R10) on its own line: before the comment of the map when the code has one, else at the end. The comment stays the
/// last line, so the map still applies, and no line before the statement moves. With `map_url`, the comment names the
/// map by that URL (a lazy chunk, which does not load from the payload path).
pub(crate) fn with_delivery(code: &str, file: &str, map_url: Option<&str>) -> String {
    const COMMENT: &str = "//# sourceMappingURL=";
    let statement = format!("__rolldown_runtime__.payloadDelivered({});\n", serde_json::Value::String(file.to_string()));
    let body = code.trim_end_matches('\n');
    let (before, comment) = match body.rfind('\n') {
        Some(at) if body[at + 1..].starts_with(COMMENT) => (&body[..=at], &body[at + 1..]),
        None if body.starts_with(COMMENT) => ("", body),
        _ => return format!("{body}\n{statement}"),
    };
    match map_url {
        Some(url) => format!("{before}{statement}{COMMENT}{url}\n"),
        None => format!("{before}{statement}{comment}\n"),
    }
}

/// `code` with each string literal that is an engine's lazy proxy id (an absolute path with `?rolldown-lazy=1`, fact
/// R13) written as a page sees it (D31): for a file of `app`, `"<file>?rolldown-lazy=1"`; for a file outside the app,
/// the token of `external` (`"@ext/<n>"`). Spaces after the literal give it the length of the old one in UTF-16 units
/// (the columns of a source map), so that no column after it moves and the source map stays right. [`DevWeb::lazy`]
/// maps it back.
///
/// Then each other module id outside the app gets its page name (`crate::page_ids::page_module_ids`).
fn page_lazy_ids(code: &str, app: &Path, external: &ExternalIds) -> String {
    crate::page_ids::page_module_ids(&lazy_ids(code, app, external), app, &external.1)
}

/// The lazy proxy ids of [`page_lazy_ids`].
fn lazy_ids(code: &str, app: &Path, external: &ExternalIds) -> String {
    let prefix = format!("{}/", app.display());
    let mut out = String::with_capacity(code.len());
    // `code[..done]` is in `out`; the search goes on from `from`.
    let mut done = 0;
    let mut from = 0;
    while let Some(found) = code[from..].find(LAZY_PROXY_QUERY) {
        let end = from + found + LAZY_PROXY_QUERY.len();
        from = end;
        let Some(quote) = code[end..].chars().next().filter(|c| matches!(c, '"' | '\'')) else {
            continue;
        };
        let Some(open) = code[done..end].rfind(quote).map(|at| done + at) else {
            continue;
        };
        let id = &code[open + 1..end];
        let page_id = if let Some(virtual_id) = crate::packages_module::lazy_virtual_id(id) {
            // A help module of `ferrobase:packages` has a virtual id, which the literal writes with the escape `\0`: the page
            // gets a token for it, as for a file outside the app.
            external.token(&virtual_id)
        } else if !id.starts_with('/') || id.contains(['\\', '"', '\'', '\n']) {
            continue;
        } else {
            match id.strip_prefix(&prefix).and_then(page_file) {
                Some(file) => file.to_string(),
                None => external.token(id),
            }
        };
        out.push_str(&code[done..=open]);
        out.push_str(&page_id);
        out.push(quote);
        // A source map counts the columns of a line in UTF-16 units (review of Task 22): the padding keeps that count. An
        // absolute id has at least 18 units (`/x?rolldown-lazy=1`), a token fewer while the session has fewer than 10^13
        // of them: the length is kept.
        out.extend(std::iter::repeat_n(' ', id.encode_utf16().count().saturating_sub(page_id.encode_utf16().count())));
        done = end + 1;
        from = done;
    }
    out.push_str(&code[done..]);
    out
}

/// The source map `map` (JSON) with no source text for a lazy proxy module (D31): its text is Rolldown's template,
/// which never runs and names the target by its absolute path. A map with no lazy proxy stays as it is.
fn page_map(map: &str) -> String {
    if !map.contains(LAZY_PROXY_QUERY) {
        return map.to_string();
    }
    let Ok(mut value) = ferrobase_json::from_str::<serde_json::Value>(map) else {
        return map.to_string();
    };
    let proxies: Vec<bool> = value["sources"].as_array().map_or_default(|sources| {
        sources.iter().map(|source| source.as_str().is_some_and(|source| source.ends_with(LAZY_PROXY_QUERY))).collect()
    });
    if let Some(texts) = value.get_mut("sourcesContent").and_then(serde_json::Value::as_array_mut) {
        for (text, proxy) in texts.iter_mut().zip(proxies) {
            if proxy {
                *text = serde_json::Value::Null;
            }
        }
    }
    value.to_string()
}

/// The engine's id of the lazy proxy that a page names `page_id` (relative to `app`, or a token of `external`): `None`
/// for an id that is no proxy, is absolute, leaves the app, or is a token that `external` did not give.
fn engine_lazy_id(app: &Path, external: &ExternalIds, page_id: &str) -> Option<String> {
    if page_id.starts_with(EXTERNAL_PREFIX) {
        return external.engine_id(page_id);
    }
    let file = page_id.strip_suffix(LAZY_PROXY_QUERY)?;
    let path = Path::new(file);
    if file.is_empty() || path.components().any(|part| !matches!(part, std::path::Component::Normal(_))) {
        return None;
    }
    Some(format!("{}/{file}{LAZY_PROXY_QUERY}", app.display()))
}

/// `file` (relative to the app) when a page may name it as it is: normal parts only. A route file of a companion above
/// the app (`../node_modules/<npm>/…`) is no such file: the page gets a token for it, as `engine_lazy_id` refuses `..`.
/// A `ferrobase:packages/file/…` name of a package outside the app is none either: its source is outside the app.
fn page_file(file: &str) -> Option<&str> {
    if file.starts_with(crate::packages_module::FILE_PREFIX) {
        return None;
    }
    let path = Path::new(file.split_once('?').map_or(file, |(path, _)| path));
    path.components().all(|part| matches!(part, std::path::Component::Normal(_))).then_some(file)
}

/// The canonical form of a path, or the path as it is when it cannot be made canonical.
fn canonical(path: &str) -> PathBuf {
    Path::new(path).canonicalize().unwrap_or_else(|_| PathBuf::from(path))
}

/// Whether the build prepares Fast Refresh, from the option and the refresh runtime that the app has
/// (`preamble::refresh_runtime`), and the warning of the first task when the option is on and the app has none (spec 9).
pub(crate) fn fast_refresh_state(option: bool, runtime: Option<&Path>) -> (bool, Option<Diagnostic>) {
    match (option, runtime) {
        (true, Some(_)) => (true, None),
        (true, None) => (
            false,
            Some(Diagnostic::new(
                "fast_refresh_unavailable",
                "the app has no react-refresh package with its development build (react-native brings it), so each JavaScript change reloads the page",
            )),
        ),
        (false, _) => (false, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Spec 9: with no `react-refresh`, Fast Refresh is off and the first task has one warning. The whole build with no
    /// package is not a test: the example's `node_modules` has it, and a tree without it would be a second install.
    #[test]
    fn an_app_with_no_react_refresh_has_no_refresh_code_and_one_warning() {
        let (on, warning) = fast_refresh_state(true, None);
        assert!(!on);
        let warning = warning.expect("one warning");
        assert_eq!(warning.code, "fast_refresh_unavailable");
        assert_eq!(
            warning.message,
            "the app has no react-refresh package with its development build (react-native brings it), so each JavaScript change reloads the page"
        );
        assert_eq!(fast_refresh_state(false, None), (false, None));
        let runtime = Path::new("/a/node_modules/react-refresh/runtime.js");
        assert_eq!(fast_refresh_state(true, Some(runtime)), (true, None));
        assert_eq!(fast_refresh_state(false, Some(runtime)), (false, None));
    }

    #[test]
    fn the_delivery_statement_is_before_the_map_comment_or_at_the_end() {
        let statement = "__rolldown_runtime__.payloadDelivered(\"hmr_patch_1.js\");";
        assert_eq!(
            with_delivery("a();\n//# sourceMappingURL=hmr_patch_1.js.map\n", "hmr_patch_1.js", None),
            format!("a();\n{statement}\n//# sourceMappingURL=hmr_patch_1.js.map\n")
        );
        assert_eq!(with_delivery("a();\nb();", "hmr_patch_1.js", None), format!("a();\nb();\n{statement}\n"));
        assert_eq!(
            with_delivery("//# sourceMappingURL=x.map", "hmr_patch_1.js", None),
            format!("{statement}\n//# sourceMappingURL=x.map\n")
        );
        // A name with a quote stays one string of JavaScript.
        assert!(with_delivery("a();", "a\"b.js", None).ends_with("payloadDelivered(\"a\\\"b.js\");\n"));
    }

    /// D31: a lazy proxy id of a file of the app becomes relative, and one of a file outside the app becomes a token of
    /// the session; each is padded with spaces so no column after it moves. Any other text stays.
    #[test]
    fn a_lazy_id_is_written_relative_or_as_a_token_with_the_same_length() {
        let app = Path::new("/w/app");
        let external = ExternalIds::default();
        let code = r#"a("x", "/w/app/app/(a)/b.tsx?rolldown-lazy=1"), b('/w/app/lib/c.ts?rolldown-lazy=1'); "/w/app/lib/d.ts"; "/w/apps/e.ts?rolldown-lazy=1"; '/l/f.js?rolldown-lazy=1' "/w/apps/e.ts?rolldown-lazy=1";"#;
        let out = page_lazy_ids(code, app, &external);
        assert_eq!(out.encode_utf16().count(), code.encode_utf16().count());
        // A path that is not ASCII: the padding counts UTF-16 units, as a source map counts columns.
        let wide = page_lazy_ids("x(\"/w/dé/a.ts?rolldown-lazy=1\")", Path::new("/w/dé"), &external);
        assert_eq!(wide, format!("x(\"a.ts?rolldown-lazy=1\"{})", " ".repeat("/w/dé/".encode_utf16().count())));
        let pad = |n: usize| " ".repeat(n);
        assert_eq!(
            out,
            format!(
                r#"a("x", "app/(a)/b.tsx?rolldown-lazy=1"{}), b('lib/c.ts?rolldown-lazy=1'{}); "/w/app/lib/d.ts"; "@ext/0"{}; '@ext/1'{} "@ext/0"{};"#,
                pad(7),
                pad(7),
                pad(22),
                pad(17),
                pad(22)
            )
        );
        assert_eq!(page_lazy_ids("no ids", app, &external), "no ids");
        assert_eq!(page_lazy_ids("\"/w/app/x", app, &external), "\"/w/app/x", "no end quote");
        assert_eq!(page_lazy_ids("x?rolldown-lazy=1\"", app, &external), "x?rolldown-lazy=1\"", "no open quote");
        assert_eq!(page_lazy_ids("\"y?rolldown-lazy=1\"", app, &external), "\"y?rolldown-lazy=1\"", "not absolute");
        assert_eq!(page_lazy_ids("\"/a\nb?rolldown-lazy=1\"", app, &external), "\"/a\nb?rolldown-lazy=1\"", "a line end");
    }

    /// The ruling after Task 22: a token maps back to the id that the table gave it, and only to that one; a clone of
    /// the table (another engine of the session) shares it.
    #[test]
    fn a_token_maps_back_to_its_id_only() {
        let external = ExternalIds::default();
        assert_eq!(external.token("/l/f.js?rolldown-lazy=1"), "@ext/0");
        assert_eq!(external.token("/l/g.js?rolldown-lazy=1"), "@ext/1");
        assert_eq!(external.clone().token("/l/f.js?rolldown-lazy=1"), "@ext/0");
        let app = Path::new("/w/app");
        assert_eq!(engine_lazy_id(app, &external, "@ext/1").as_deref(), Some("/l/g.js?rolldown-lazy=1"));
        for refused in ["@ext/2", "@ext/01", "@ext/+1", "@ext/", "@ext/1/x", "@ext/1?rolldown-lazy=1"] {
            assert_eq!(engine_lazy_id(app, &external, refused), None, "{refused}");
        }
    }

    /// D31: the text of a lazy proxy module (Rolldown's template, which never runs) names the target by its absolute
    /// path; a map gives no text for it. The text of each other source stays.
    #[test]
    fn a_map_gives_no_text_for_a_lazy_proxy() {
        let map = r#"{"version":3,"sources":["app/a.tsx","app/b.tsx?rolldown-lazy=1","../l/f.js?rolldown-lazy=1"],"sourcesContent":["a()","import(\"/w/app/app/b.tsx\");","import(\"/l/f.js\");"],"mappings":"AAAA"}"#;
        let out: serde_json::Value = serde_json::from_str(&page_map(map)).unwrap();
        assert_eq!(out["sourcesContent"], serde_json::json!(["a()", null, null]));
        assert_eq!(out["sources"], serde_json::json!(["app/a.tsx", "app/b.tsx?rolldown-lazy=1", "../l/f.js?rolldown-lazy=1"]));
        assert_eq!(out["mappings"], "AAAA");
        let plain = r#"{"version":3,"sources":["app/a.tsx"],"sourcesContent":["a()"],"mappings":"AAAA"}"#;
        assert_eq!(page_map(plain), plain, "a map with no lazy proxy stays as it is");
    }

    #[test]
    fn a_page_lazy_id_maps_back_inside_the_app_only() {
        let app = Path::new("/w/app");
        let external = ExternalIds::default();
        assert_eq!(
            engine_lazy_id(app, &external, "app/(a)/b.tsx?rolldown-lazy=1").as_deref(),
            Some("/w/app/app/(a)/b.tsx?rolldown-lazy=1")
        );
        for refused in [
            "/w/app/app/b.tsx?rolldown-lazy=1",
            "../b.tsx?rolldown-lazy=1",
            "app/../b.tsx?rolldown-lazy=1",
            "./b.tsx?rolldown-lazy=1",
            "app/b.tsx",
            "?rolldown-lazy=1",
        ] {
            assert_eq!(engine_lazy_id(app, &external, refused), None, "{refused}");
        }
    }

    /// Review of Task 21 (item 1): a lazy chunk loads from `/__ferrobase/dev/lazy?id=…`, so its comment names the map
    /// by its absolute payload URL; with no comment, the chunk gets none.
    #[test]
    fn the_comment_of_a_lazy_chunk_names_its_map_by_its_payload_url() {
        let statement = "__rolldown_runtime__.payloadDelivered(\"lazy_compile_0.js\");";
        let url = payload_url(4, "lazy_compile_0.js.map");
        assert_eq!(url, "/__ferrobase/dev/payload/4/lazy_compile_0.js.map");
        assert_eq!(
            with_delivery("a();\n//# sourceMappingURL=lazy_compile_0.js.map\n", "lazy_compile_0.js", Some(&url)),
            format!("a();\n{statement}\n//# sourceMappingURL={url}\n")
        );
        assert_eq!(with_delivery("a();", "lazy_compile_0.js", Some(&url)), format!("a();\n{statement}\n"));
    }

    #[test]
    fn the_page_change_is_the_strongest_update() {
        let patch = Patch { file: "p.js".into(), code: String::new(), map: None, map_file: None, seq: 1, changed_ids: Vec::new() };
        let noop = ClientUpdate::Noop { client: "a".into() };
        let code = ClientUpdate::Patch { client: "b".into(), patch };
        let reload = ClientUpdate::FullReload { client: "c".into(), reason: "tsconfig change".into() };
        assert_eq!(page_change([&noop].into_iter(), false), PageChange::None);
        assert_eq!(page_change([&noop, &code].into_iter(), false), PageChange::Code);
        assert_eq!(page_change([&code, &reload, &noop].into_iter(), true), PageChange::Reload("tsconfig change".into()));
        assert_eq!(page_change(std::iter::empty(), true), PageChange::Reload("full build".into()));
        assert_eq!(page_change(std::iter::empty(), false), PageChange::None);
    }
}
