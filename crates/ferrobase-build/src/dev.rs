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
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use rolldown::{BundlerConfig, plugin::__inner::Pluginable};
use rolldown_common::{ClientHmrUpdate, HmrUpdate, LAZY_PROXY_QUERY, Output, WatcherChangeKind};
use rolldown_dev::{BundleOutput, DevEngine, DevWatchOptions, RebuildStrategy};
use rolldown_error::{BatchedBuildDiagnostic, BuildDiagnostic, BuildResult};
use rolldown_utils::indexmap::FxIndexMap;

use crate::assets::AssetSink;
use crate::diagnostic::Diagnostic;
use crate::env::{BuildEnv, ClientTarget, PublicEnv, client_defines};
use crate::error::BuildError;
use crate::output::{ReactCompiler, SourceMaps};
use crate::react_compiler::{CompileWatch, ReactCompilerReport, Step, cache::Cache, off_report, setting};
use crate::resolve::Tsconfig;
use crate::routes::scan_routes;
use crate::uniwind::Uniwind;
use crate::web::{
    self, BuildInputs, Mode, PluginState, Resolutions, RouteState, app_name, is_dependency_missing_export, react_compiler_step,
};

mod exports;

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
}

/// What one task of the engine gave.
#[derive(Debug)]
pub struct Task {
    /// The output of the whole app, or the errors of the task.
    pub build: Result<DevOutput, Vec<Diagnostic>>,
    /// One update for each registered client, in the order of the client ids.
    pub updates: Vec<ClientUpdate>,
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
    /// The bytes of each file, by `assets/<name>`.
    pub files: BTreeMap<String, Vec<u8>>,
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
    /// The code: `registerGraph` and `registerFactory` calls.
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
    /// The code: `registerGraph` and `registerFactory` calls.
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

/// Why [`DevWeb::lazy`] gave no chunk.
#[derive(Debug)]
pub enum LazyError {
    /// No lazy route of the build has this id.
    Unknown,
    /// The compile, or the build that it changed, failed with these errors.
    Failed(Vec<Diagnostic>),
}

/// What the callbacks of the engine gave during one task.
#[derive(Default)]
struct Pending {
    output: Option<BuildResult<BundleOutput>>,
    updates: Vec<ClientHmrUpdate>,
    hmr_error: Option<BatchedBuildDiagnostic>,
    /// The assets of the HMR stage, and their warnings.
    assets: Vec<Output>,
    asset_warnings: Vec<BuildDiagnostic>,
}

/// The web build of an app in dev mode: one dev engine, the plugin's shared state, and the React Compiler step.
#[doc(hidden)]
pub struct DevWeb {
    engine: DevEngine,
    app: PathBuf,
    state: PluginState,
    /// The React Compiler step, or the state of its report when the setting is off.
    step: Result<Arc<Step>, &'static str>,
    pending: Arc<Mutex<Pending>>,
    /// The importer search of the missing exports, and what it parsed.
    exports: Mutex<exports::Cache>,
    /// Held by each call that runs a task and reads its results (`change`, `full_build`, `lazy`): the callbacks of
    /// the engine write into one `pending`, so one call must not take the results of the task of another.
    turn: tokio::sync::Mutex<()>,
    /// The event "a lazy compile ended" (for a test of a dropped call).
    compiled: tokio::sync::Notify,
    /// The count of the `lazy` calls that waited for the engine's rebuild (for a test of ruling (b) of Task 2).
    waits: std::sync::atomic::AtomicUsize,
    /// The count of the builds of the engine that ended: each call of its output callback (for the same test).
    builds: Arc<std::sync::atomic::AtomicUsize>,
    /// Raised by each `change` and `full_build`: the source can differ from that of an earlier visit.
    generation: std::sync::atomic::AtomicU64,
    /// For each route that a visit compiled and judged, by proxy id: what that visit gave.
    judged: Mutex<std::collections::HashMap<String, Judged>>,
}

/// What a `lazy` call that waited for the rebuild gave for its route.
struct Judged {
    /// The generation of the source then (see `DevWeb::generation`).
    generation: u64,
    output: DevOutput,
    warnings: Vec<Diagnostic>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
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
        let app = app.canonicalize().map_err(|source| BuildError::AppDir { path: app.to_path_buf(), source })?;
        let react_compiler = setting(&app, options.react_compiler)?;
        let cache = Cache::open(react_compiler, options.cache.as_deref(), &[], &app)?;
        let scan = scan_routes(&app)?;
        let tsconfig = Tsconfig::load(&app)?;
        let public = PublicEnv::load(&app, &options.env)?;
        let uniwind = Uniwind::detect(&app)?;
        // A name only: the engine writes nothing (`skip_write`).
        let out = app.join(".ferrobase-dev");
        let inputs = BuildInputs {
            app: &app,
            out: &out,
            minify: false,
            source_maps: &SourceMaps::Served,
            scan: &scan,
            tsconfig: tsconfig.as_ref(),
            public: &public,
            uniwind: uniwind.as_ref(),
            react_compiler,
            cache: cache.as_ref(),
            watch: &options.watch,
            mode: Mode::Dev { fast_refresh: options.fast_refresh },
        };
        let step = react_compiler_step(&inputs)?;
        let state = PluginState::new(AssetSink::memory(), RouteState::of(&app, &scan));
        let plugin = web::plugin(&inputs, &state, step.as_ref().ok().cloned())?;
        let defines = development_defines(client_defines(ClientTarget::Web, &app_name(&app), &public));
        let bundler_options = web::options(&inputs, true, Arc::default(), defines);
        let pending = Arc::new(Mutex::new(Pending::default()));
        let builds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let engine = DevEngine::new(
            BundlerConfig::new(bundler_options, vec![Arc::new(Pluginable::new(plugin))]),
            rolldown_dev::DevOptions {
                on_hmr_updates: Some(Arc::new({
                    let pending = pending.clone();
                    move |result| match result {
                        Ok((updates, _files)) => lock(&pending).updates.extend(updates),
                        Err(error) => lock(&pending).hmr_error = Some(error),
                    }
                })),
                on_output: Some(Arc::new({
                    let pending = pending.clone();
                    let builds = builds.clone();
                    move |result| {
                        builds.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let mut pending = lock(&pending);
                        // A task gives one output; an error is kept over a later output of the same task.
                        if !matches!(pending.output, Some(Err(_))) {
                            pending.output = Some(result);
                        }
                    }
                })),
                on_additional_assets: Some(Arc::new({
                    let pending = pending.clone();
                    move |output: BundleOutput| {
                        let mut pending = lock(&pending);
                        pending.assets.extend(output.assets);
                        pending.asset_warnings.extend(output.warnings);
                    }
                })),
                rebuild_strategy: Some(RebuildStrategy::Always),
                watch: Some(DevWatchOptions { enabled: Some(false), skip_write: true, ..Default::default() }),
                hot_update: None,
            },
        )
        .map_err(BuildError::Bundler)?;
        let dev = DevWeb {
            engine,
            app,
            state,
            step,
            pending,
            exports: Mutex::default(),
            turn: tokio::sync::Mutex::default(),
            compiled: tokio::sync::Notify::new(),
            waits: std::sync::atomic::AtomicUsize::new(0),
            builds,
            generation: std::sync::atomic::AtomicU64::new(0),
            judged: Mutex::default(),
        };
        dev.engine.run().await.map_err(BuildError::Bundler)?;
        dev.settle(None).await;
        let mut task = dev.take_task();
        task.warnings.splice(0..0, scan.warnings.iter().map(|w| Diagnostic::new("route_warning", w.clone())));
        Ok((dev, task))
    }

    /// One task for `changes`. Waits until the task ended.
    pub async fn change(&self, changes: &[FileChange]) -> Task {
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
        self.generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.engine.ensure_task_with_changed_files(changed).await;
        self.settle(None).await;
        self.take_task()
    }

    /// The start of a turn: what an earlier call left behind is dropped. A call whose future was dropped (a page that
    /// went away) can leave a running build, its results in `pending` and the plugin's findings; they belong to no
    /// caller.
    async fn begin(&self) {
        // A closed engine has nothing running; the call that follows gives the error.
        let _ = self.engine.wait_for_ongoing_bundle().await;
        let _ = self.take_task();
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

    /// Reads the routes again and builds everything in the same engine.
    ///
    /// # Errors
    ///
    /// A route error of `scan_routes`, and `BuildError::Bundler` when the engine is closed.
    pub async fn full_build(&self) -> Result<Task, BuildError> {
        let scan = scan_routes(&self.app)?;
        let _turn = self.turn.lock().await;
        self.begin().await;
        self.generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        *lock(&self.state.routes) = RouteState::of(&self.app, &scan);
        self.engine.trigger_full_build().map_err(BuildError::Bundler)?;
        self.engine.wait_for_ongoing_bundle().await.map_err(BuildError::Bundler)?;
        self.settle(None).await;
        let mut task = self.take_task();
        task.warnings.splice(0..0, scan.warnings.iter().map(|w| Diagnostic::new("route_warning", w.clone())));
        Ok(task)
    }

    /// The lazy chunk of the proxy module `id` for the client `client`. Reads no file for an id that is no lazy route
    /// of the build.
    ///
    /// The compile adds the route to the engine's graph and links nothing; the engine then rebuilds the app with the
    /// route in it. This call waits for that build and judges it as a task: a missing export of the route is found
    /// there (rule D35), and an error of that build is an error of the compile. A route that an earlier call judged,
    /// with no `change` or `full_build` since, gives the output and the warnings of that call and does not wait (ruling
    /// (b) of Task 2); the engine's rebuild still runs.
    ///
    /// # Errors
    ///
    /// `LazyError::Unknown` for an id that `lazy_ids` does not hold; `LazyError::Failed` with the errors of the
    /// compile (the plugin's first, as in a task) or of the build that follows it.
    pub async fn lazy(&self, id: &str, client: &str) -> Result<LazyChunk, LazyError> {
        if !self.lazy_ids().iter().any(|known| known == id) {
            return Err(LazyError::Unknown);
        }
        let _turn = self.turn.lock().await;
        self.begin().await;
        let compiled = match self.engine.compile_lazy_entry(id.to_string(), client.to_string()).await {
            Ok(compiled) => compiled,
            Err(error) => {
                let errors = match self.state.take_error() {
                    Some(error) => error.diagnostics(),
                    None => dedup(error.into_vec().iter().map(|d| Diagnostic::from_rolldown(d, &self.app)).collect()),
                };
                self.settle(Some(id)).await;
                // The compile ran no task: what the plugin found while it ran belongs to no later task.
                let _ = self.take_task();
                return Err(LazyError::Failed(errors));
            }
        };
        self.compiled.notify_one();
        let generation = self.generation.load(std::sync::atomic::Ordering::SeqCst);
        // Ruling (b) of Task 2: a route that a visit judged, with no change since, has the same diagnostics. The call
        // does not wait for the rebuild that the engine queued after the compile; the rebuild still runs, and the next
        // call waits for it and drops its results (`begin`).
        let known = lock(&self.judged)
            .get(id)
            .filter(|judged| judged.generation == generation)
            .map(|judged| (judged.output.clone(), judged.warnings.clone()));
        if let Some((output, warnings)) = known {
            return Ok(LazyChunk {
                file: compiled.filename,
                code: compiled.code,
                map: compiled.sourcemap,
                map_file: compiled.sourcemap_filename,
                output,
                warnings,
            });
        }
        self.waits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Err(error) = self.engine.ensure_latest_bundle_output().await {
            self.settle(None).await;
            return Err(LazyError::Failed(error.into_vec().iter().map(|d| Diagnostic::from_rolldown(d, &self.app)).collect()));
        }
        self.settle(None).await;
        let task = self.take_task();
        match task.build {
            Ok(output) => {
                lock(&self.judged).insert(id.to_string(), Judged { generation, output: output.clone(), warnings: task.warnings.clone() });
                Ok(LazyChunk {
                    file: compiled.filename,
                    code: compiled.code,
                    map: compiled.sourcemap,
                    map_file: compiled.sourcemap_filename,
                    output,
                    warnings: task.warnings,
                })
            }
            Err(errors) => Err(LazyError::Failed(errors)),
        }
    }

    /// The proxy ids that `lazy` accepts: one for each route file, sorted.
    #[must_use]
    pub fn lazy_ids(&self) -> Vec<String> {
        lock(&self.state.routes).files.iter().map(|file| format!("{}{LAZY_PROXY_QUERY}", self.app.join(file).display())).collect()
    }

    /// Tells the engine that a page ran the patch or the lazy chunk `file`: its modules are then the page's, and a
    /// later patch for the page carries them when they change.
    pub async fn delivered(&self, file: &str) {
        self.engine.notify_payload_delivered(file).await;
    }

    /// Registers the client `client`: the HMR stage of each later task gives it one update.
    pub async fn register_client(&self, client: &str) {
        self.engine.register_client(client.to_string()).await;
    }

    /// The count of the `lazy` calls that waited for the rebuild after their compile (for a test).
    #[doc(hidden)]
    #[must_use]
    pub fn lazy_waits(&self) -> usize {
        self.waits.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The count of the builds of the engine that ended (for a test).
    #[doc(hidden)]
    #[must_use]
    pub fn builds_ended(&self) -> usize {
        self.builds.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Waits until a lazy compile ended, also of a call whose future is dropped later (for a test). A compile that
    /// ended before the wait began counts.
    #[doc(hidden)]
    pub async fn lazy_compile_ended(&self) {
        self.compiled.notified().await;
    }

    /// The count of the parses of the importer search since the start (for the measurement test).
    #[doc(hidden)]
    #[must_use]
    pub fn importer_parses(&self) -> usize {
        lock(&self.exports).parses
    }

    /// The count of the importers of the module `file` in the engine's graph (for the measurement test).
    #[doc(hidden)]
    #[must_use]
    pub fn importers_of(&self, file: &Path) -> usize {
        self.engine.get_module_info(&file.to_string_lossy()).map_or(0, |info| info.importers.len())
    }

    /// Closes the engine.
    ///
    /// # Errors
    ///
    /// `BuildError::Bundler` when the plugins' `closeBundle` hook fails.
    pub async fn close(self) -> Result<(), BuildError> {
        self.engine.close().await.map_err(BuildError::Bundler)
    }

    /// What the last task gave: the callbacks' results, the plugin's findings and the React Compiler tally, each taken.
    fn take_task(&self) -> Task {
        let pending = std::mem::take(&mut *lock(&self.pending));
        let app = self.app.as_path();
        let (react_compiler, mut warnings) = match &self.step {
            Ok(step) => step.finish(),
            Err(state) => (off_report(state), Vec::new()),
        };
        let transformed = std::mem::take(&mut *lock(&self.state.transformed)).into_iter().collect();
        let plugin_error = self.state.take_error();
        let env_report = std::mem::take(&mut *lock(&self.state.env_report));
        let updates = pending.updates.into_iter().map(client_update).collect();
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
                let explained = self.explain(&shims);
                if let Some(error) = plugin_error {
                    return Task { build: Err(error.diagnostics()), updates, warnings, react_compiler, transformed };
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
                let app_fails = !explained.unexplained.is_empty() || missing.iter().any(|d| !is_dependency_missing_export(d, app));
                if app_fails {
                    errors.extend(missing.iter().map(|d| Diagnostic::from_rolldown(d, app)));
                    errors.extend(explained.unexplained);
                    errors.extend(library_shims);
                    return Task { build: Err(dedup(errors)), updates, warnings, react_compiler, transformed };
                }
                let first_run_failed = !missing.is_empty() || !library_shims.is_empty();
                warnings.extend(missing.iter().map(|d| Diagnostic::from_rolldown(d, app)));
                warnings.extend(library_shims);
                let undefined = if first_run_failed { Vec::new() } else { undefined };
                for warning in undefined.into_iter().chain(rolldown_warnings) {
                    match sort_warning(&warning, app) {
                        Kind::Dropped => {}
                        Kind::Error => errors.push(Diagnostic::from_rolldown(&warning, app)),
                        Kind::Warning => warnings.push(Diagnostic::from_rolldown(&warning, app)),
                    }
                }
                warnings.extend(env_report.warnings(ClientTarget::Web));
                if !errors.is_empty() {
                    return Task { build: Err(dedup(errors)), updates, warnings, react_compiler, transformed };
                }
                let output = self.output(&assets);
                Task { build: Ok(output), updates, warnings, react_compiler, transformed }
            }
            Some(Err(error)) => {
                let build = match plugin_error {
                    Some(error) => error.diagnostics(),
                    None => dedup(error.into_vec().iter().map(|d| Diagnostic::from_rolldown(d, app)).collect()),
                };
                Task { build: Err(build), updates, warnings, react_compiler, transformed }
            }
            None => {
                let error = pending.hmr_error.map_or_else(
                    || vec![Diagnostic::new("dev_engine", "the dev engine ended the task with no output")],
                    |error| dedup(error.into_vec().iter().map(|d| Diagnostic::from_rolldown(d, app)).collect()),
                );
                Task { build: Err(error), updates, warnings, react_compiler, transformed }
            }
        }
    }

    /// The importers of the missing exports that `shims` (Rolldown's `SHIMMED_EXPORT` warnings) name: see `exports`.
    fn explain(&self, shims: &[BuildDiagnostic]) -> exports::Explained {
        let shims: Vec<(String, String)> = shims.iter().filter_map(|shim| shim.exporter().zip(shim.binding())).collect();
        if shims.is_empty() {
            return exports::Explained::default();
        }
        let graph = EngineGraph { engine: &self.engine, resolved: &self.state.resolved };
        exports::explain(&shims, &graph, &self.app, &mut lock(&self.exports))
    }

    /// The files of `assets` and of the asset sink, by `assets/<name>`.
    fn output(&self, assets: &[Output]) -> DevOutput {
        let mut files = self.state.assets.files();
        for output in assets {
            match output {
                Output::Chunk(chunk) => {
                    files.insert(format!("assets/{}", chunk.filename), chunk.code.clone().into_bytes());
                    if let Some(map) = &chunk.map {
                        files.entry(format!("assets/{}.map", chunk.filename)).or_insert_with(|| map.to_json_string().into_bytes());
                    }
                }
                Output::Asset(asset) => {
                    files.insert(format!("assets/{}", asset.filename), asset.source.as_bytes().to_vec());
                }
            }
        }
        let css_files = lock(&self.state.css_order).iter().map(|file| canonical(file)).collect();
        DevOutput { files, entry: "assets/entry.js".to_string(), css_files }
    }
}

/// The defines of the web build in development: React's development builds (Fast Refresh needs them) and One's.
/// Task 11 moves this into `env.rs`, with the env files of development.
fn development_defines(defines: Vec<(String, String)>) -> Vec<(String, String)> {
    defines
        .into_iter()
        .map(|(key, value)| {
            let value = match key.as_str() {
                "__DEV__" | "import.meta.env.DEV" => "true".to_string(),
                "import.meta.env.PROD" => "false".to_string(),
                "import.meta.env.MODE" | "import.meta.env.NODE_ENV" => "\"development\"".to_string(),
                name if name.ends_with("process.env.NODE_ENV") => "\"development\"".to_string(),
                _ => value,
            };
            (key, value)
        })
        .collect()
}

/// What the dev build does with a warning of Rolldown.
enum Kind {
    Dropped,
    Error,
    Warning,
}

/// The rules of the production build (`build_web_in_span`): a directive and a broken map are dropped; an unresolved
/// import is an error; a missing export (found by `exports`) is a warning when its importer is library code and an
/// error when it is app code.
fn sort_warning(warning: &BuildDiagnostic, app: &Path) -> Kind {
    match warning.kind().to_string().as_str() {
        "MODULE_LEVEL_DIRECTIVE" | "SOURCEMAP_BROKEN" => Kind::Dropped,
        "UNRESOLVED_IMPORT" => Kind::Error,
        "MISSING_EXPORT" if is_dependency_missing_export(warning, app) => Kind::Warning,
        "MISSING_EXPORT" => Kind::Error,
        _ => Kind::Warning,
    }
}

/// The engine's graph and the plugin's record of the resolutions, for `exports`.
struct EngineGraph<'a> {
    engine: &'a DevEngine,
    resolved: &'a Mutex<Resolutions>,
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

fn dedup(mut found: Vec<Diagnostic>) -> Vec<Diagnostic> {
    let mut seen = BTreeSet::new();
    found.retain(|d| seen.insert((d.code.clone(), d.file.clone(), d.line, d.column, d.message.clone())));
    found
}

fn client_update(update: ClientHmrUpdate) -> ClientUpdate {
    let client = update.client_id;
    match update.update {
        HmrUpdate::Patch(patch) => ClientUpdate::Patch {
            client,
            patch: Patch {
                file: patch.filename,
                code: patch.code,
                map: patch.sourcemap,
                map_file: patch.sourcemap_filename,
                seq: patch.seq,
                changed_ids: patch.changed_ids,
            },
        },
        HmrUpdate::FullReload { reason } => ClientUpdate::FullReload { client, reason },
        HmrUpdate::Noop => ClientUpdate::Noop { client },
    }
}

/// The canonical form of a path, or the path as it is when it cannot be made canonical.
fn canonical(path: &str) -> PathBuf {
    Path::new(path).canonicalize().unwrap_or_else(|_| PathBuf::from(path))
}
