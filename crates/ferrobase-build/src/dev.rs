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
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use rolldown::{BundlerConfig, plugin::__inner::Pluginable};
use rolldown_common::{ClientHmrUpdate, HmrUpdate, Output, WatcherChangeKind};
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
        let defines = client_defines(ClientTarget::Web, &app_name(&app), &public);
        let bundler_options = web::options(&inputs, true, Arc::default(), defines);
        let pending = Arc::new(Mutex::new(Pending::default()));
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
                    move |result| {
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
        let dev = DevWeb { engine, app, state, step, pending, exports: Mutex::default() };
        dev.engine.run().await.map_err(BuildError::Bundler)?;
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
        self.engine.ensure_task_with_changed_files(changed).await;
        self.take_task()
    }

    /// Reads the routes again and builds everything in the same engine.
    ///
    /// # Errors
    ///
    /// A route error of `scan_routes`, and `BuildError::Bundler` when the engine is closed.
    pub async fn full_build(&self) -> Result<Task, BuildError> {
        let scan = scan_routes(&self.app)?;
        *lock(&self.state.routes) = RouteState::of(&self.app, &scan);
        self.engine.trigger_full_build().map_err(BuildError::Bundler)?;
        self.engine.wait_for_ongoing_bundle().await.map_err(BuildError::Bundler)?;
        let mut task = self.take_task();
        task.warnings.splice(0..0, scan.warnings.iter().map(|w| Diagnostic::new("route_warning", w.clone())));
        Ok(task)
    }

    /// Registers the client `client`: the HMR stage of each later task gives it one update.
    pub async fn register_client(&self, client: &str) {
        self.engine.register_client(client.to_string()).await;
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
                let mut explained = self.explain(&shims);
                for warning in explained.found.into_iter().chain(rolldown_warnings) {
                    match sort_warning(&warning, app) {
                        Kind::Dropped => {}
                        Kind::Error => errors.push(Diagnostic::from_rolldown(&warning, app)),
                        Kind::Warning => warnings.push(Diagnostic::from_rolldown(&warning, app)),
                    }
                }
                errors.append(&mut explained.unexplained);
                for (exporter, name) in &explained.shims {
                    let shim = shims.iter().find(|d| d.exporter().as_ref() == Some(exporter) && d.binding().as_ref() == Some(name));
                    if let Some(shim) = shim {
                        let mut found = Diagnostic::from_rolldown(shim, app);
                        found.code = "missing_export".into();
                        warnings.push(found);
                    }
                }
                warnings.extend(env_report.warnings(ClientTarget::Web));
                if let Some(error) = plugin_error {
                    return Task { build: Err(error.diagnostics()), updates, warnings, react_compiler, transformed };
                }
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
