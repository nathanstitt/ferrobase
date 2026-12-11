//! Native dev mode: the native build of `crate::native` in its dev mode ([`NativeMode::Dev`]), run by one dev engine
//! of `rolldown_dev` for one platform, with its own watcher off and its output in memory (spec 8).
//!
//! The build is one chunk with each route (no lazy routes, no code splitting), with Rolldown's dev runtime and the
//! runtime part of the dev client (`crate::dev::DEV_RUNTIME`). The chunk is not lowered in the build: [`lower`] lowers
//! it when a phone asks for the bundle, and each patch when it is made, because Hermes gives a loop one binding for all
//! its turns.
//!
//! As [`crate::dev::DevWeb`]: the caller gives each batch of changed files to the engine ([`DevNative::change`]); one
//! task runs the HMR stage (one update for each registered client) and then an incremental build of the whole app
//! (`RebuildStrategy::Always`); the callbacks of the engine fill one `Pending`, and after the task the plugin's own
//! findings are read.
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

use super::{
    Bytecode, Findings, NativeInputs, NativeMode, NativeOptions, Platform, bundler_options, dev_stubs, entry::entry_module, maps,
    native_app_name, notice, plugin, swc, worklets_version,
};
use crate::dev::{ChangeKind, ClientUpdate, FileChange, PageChange, Patch, dedup, fast_refresh_state, joined, page_change, with_delivery};
use crate::diagnostic::Diagnostic;
use crate::env::{BuildEnv, ClientTarget, EnvMode, PublicEnv, client_defines};
use crate::error::BuildError;
use crate::output::{Cancel, ReactCompiler};
use crate::react_compiler::{Build, CompileWatch, ReactCompilerReport, Setting, Step, cache::Cache, off_report, setting};
use crate::resolve::Tsconfig;
use crate::routes::{RouteScan, scan_routes_for};
use crate::uniwind::Uniwind;
use crate::web::app_name;

/// The stand-in shell of part A (plan, Task 2), after the prelude of a dev bundle. It has each member of the shell
/// contract of 5d (`tools/dev-client/types.d.ts`), and its `load` fetches a payload and runs it. It reads the client id
/// and the origin from the head line `var __FERROBASE_DEV__={...};` before the bundle. The native shell (spec 9)
/// replaces it.
pub(crate) const STAND_IN_SHELL: &str = r"globalThis.__ferrobase_dev__ = {
    client: globalThis.__FERROBASE_DEV__.client,
    build: 1,
    send() {}, reload() {}, showError() {},
    load(url) {
        const full = (globalThis.__FERROBASE_DEV__.origin || '') + url
        return fetch(full)
            .then((answer) => { if (!answer.ok) throw new Error('load ' + answer.status + ' ' + full); return answer.text() })
            .then((text) => globalThis.globalEvalWithSourceUrl
                ? globalThis.globalEvalWithSourceUrl(text, full)
                : (0, eval)(text + '\n//# sourceURL=' + full))
    },
};
";

/// The options of the native dev build.
#[derive(Debug, Clone)]
pub struct NativeDevOptions {
    /// The platform of the engine.
    pub platform: Platform,
    /// The process environment, for the public env values.
    pub env: BuildEnv,
    /// Whether the build prepares React Fast Refresh.
    pub fast_refresh: bool,
    /// Whether the build runs React Compiler.
    pub react_compiler: ReactCompiler,
    /// The directory of the React Compiler cache, if any.
    pub cache: Option<PathBuf>,
    /// Whether the build makes source maps (stage 3).
    pub maps: bool,
    /// The React Compiler compiles that run now (as `DevOptions::watch` of 5d).
    pub watch: CompileWatch,
    /// The number of this engine in the dev session (as `DevOptions::engine` of 5d). It is in the URL of each payload
    /// of this engine (`payload_url(engine, file)`).
    pub engine: u64,
}

/// What one task of a native engine gave.
#[derive(Debug)]
pub struct NativeTask {
    /// The chunk of the whole app (not lowered), or the errors of the task.
    pub build: Result<NativeDevOutput, Vec<Diagnostic>>,
    /// One update for each registered client. The code of a patch is lowered.
    pub updates: Vec<ClientUpdate>,
    /// What a client of this engine gets (the rule of 5d spec 10 for the observer and each client).
    pub page_change: PageChange,
    /// The warnings of the task.
    pub warnings: Vec<Diagnostic>,
    /// The counts of the modules that this task compiled.
    pub react_compiler: ReactCompilerReport,
    /// The modules for which the plugin's `transform` hook ran, relative to the app, sorted.
    pub transformed: Vec<String>,
}

/// The one chunk of a build and the assets of the engine, by the path that `/assets` serves.
#[derive(Debug, Clone)]
pub struct NativeDevOutput {
    /// The code of the one chunk, not lowered.
    pub chunk: Arc<str>,
    /// The source map of the chunk (stage 3); none in part A.
    pub map: Option<Arc<str>>,
    /// The bytes of each asset, by the path that `/assets` serves. Part A serves no asset: the map is empty.
    pub assets: BTreeMap<String, Arc<[u8]>>,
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

/// The native build of an app in dev mode for one platform: one dev engine, the plugin's findings, and the React
/// Compiler step.
///
/// Each call that runs the engine runs in a task of its own that the caller only waits for, as in
/// [`crate::dev::DevWeb`]: a dropped call never stops a build half way.
pub struct DevNative {
    core: Arc<Core>,
}

struct Core {
    engine: DevEngine,
    app: PathBuf,
    platform: Platform,
    findings: Findings,
    /// The React Compiler step, or the state of its report when the setting is off.
    step: Result<Arc<Step>, &'static str>,
    pending: Arc<Mutex<Pending>>,
    /// Held by each call that runs a task and reads its results: the callbacks of the engine write into one `pending`.
    turn: tokio::sync::Mutex<()>,
    /// Whether the engine makes source maps (`NativeDevOptions::maps`).
    maps: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The lowering step for a whole chunk or a patch: the ESM text of the dev engine becomes the script that Hermes runs
/// (`swc::hermes_dev_text`: no `export`, no `import.meta`, the runtime's `import()` through the shell's loader, the
/// modules in a function scope after the prelude), and block scoping becomes function scoping, so that a closure made
/// in a loop of Hermes reads the value of its own turn. The notice of the prelude stays the first line.
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] with the step `hermes-dev` when `code` does not parse or imports a module.
pub fn lower(code: &str) -> Result<String, BuildError> {
    let text = swc::hermes_dev_text(code, swc::HermesText::Chunk)?;
    let notice = notice(NativeMode::Dev { fast_refresh: false });
    Ok(if code.starts_with(notice) { format!("{notice}\n{text}") } else { text })
}

/// The lowered text and its map (when `NativeDevOptions::maps`): [`lower`], and the map of the bundle that a phone gets,
/// which is the head line, then the lowered text (spec 8: the head line is line 1 and the notice line is line 2, and
/// neither has a mapping). With no `chunk_map`, no map.
///
/// # Errors
///
/// The errors of [`lower`], and a [`BuildError::NativeTransform`] with the step `source-map` when `chunk_map` is not a
/// source map.
pub fn lower_mapped(chunk: &str, chunk_map: Option<&str>) -> Result<(String, Option<String>), BuildError> {
    let Some(chunk_map) = chunk_map else { return lower(chunk).map(|text| (text, None)) };
    let stepped = swc::hermes_dev_text_mapped(chunk, swc::HermesText::Chunk)?;
    let notice = notice(NativeMode::Dev { fast_refresh: false });
    let (text, head_lines) = if chunk.starts_with(notice) { (format!("{notice}\n{}", stepped.code), 2) } else { (stepped.code, 1) };
    let map = stepped.map.as_ref().map(|lowering| maps::lowered_map(chunk_map, lowering, head_lines)).transpose()?;
    Ok((text, map))
}

/// The lowering step for a patch: as [`lower`], with no module scope function (a patch has no prelude). An `async`
/// factory (a module with top-level `await`) is an error.
///
/// # Errors
///
/// The errors of [`lower`].
pub fn lower_patch(code: &str) -> Result<String, BuildError> {
    swc::hermes_dev_text(code, swc::HermesText::Patch)
}

impl DevNative {
    /// Starts the engine for `app` and runs the first build. `Err` is a failure of the setup; a build error of the
    /// app is `Ok` with `NativeTask::build` an `Err`.
    ///
    /// # Errors
    ///
    /// `BuildError::AppDir` when `app` cannot be made canonical; the errors of the React Compiler setting and cache, of
    /// the route scan, of the tsconfig, of the env files, of the native app name and of the uniwind setup, as
    /// `build_native` gives them; and `BuildError::Bundler` when the engine cannot start.
    pub async fn start(app: &Path, options: NativeDevOptions) -> Result<(DevNative, NativeTask), BuildError> {
        let (core, task) = Core::start(app, None, options).await?;
        Ok((DevNative { core: Arc::new(core) }, task))
    }

    /// As `start`, for a directory of plain modules with the entry `entry` (no React Native): the facts tests.
    ///
    /// # Errors
    ///
    /// The errors of `start`.
    #[doc(hidden)]
    pub async fn start_plain_for_tests(dir: &Path, entry: &str, options: NativeDevOptions) -> Result<(DevNative, NativeTask), BuildError> {
        let (core, task) = Core::start(dir, Some(entry), options).await?;
        Ok((DevNative { core: Arc::new(core) }, task))
    }

    /// One task for `changes`. Waits until the task ended.
    pub async fn change(&self, changes: &[FileChange]) -> NativeTask {
        let core = self.core.clone();
        let changes = changes.to_vec();
        joined(tokio::spawn(async move { core.change(&changes).await })).await
    }

    /// Registers the client `client`: the HMR stage of each later task gives it one update.
    pub async fn register_client(&self, client: &str) {
        self.core.engine.register_client(client.to_string()).await;
    }

    /// The client reports that the patch `file` ran: its modules are then the client's, and a later patch for the
    /// client carries them when they change. A name that the engine did not make does nothing.
    pub async fn delivered(&self, file: &str) {
        self.core.engine.notify_payload_delivered(file).await;
    }

    /// The number of copies of React's refresh runtime in the engine's graph (`dev_stubs::refresh_copies`): fact N4.
    #[doc(hidden)]
    #[must_use]
    pub fn refresh_copies_for_tests(&self) -> usize {
        let files: BTreeSet<PathBuf> = self.core.engine.get_module_ids().iter().map(|id| PathBuf::from(id.as_str())).collect();
        dev_stubs::refresh_copies(&files)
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
    /// The body of [`DevNative::start`]; with `plain`, of [`DevNative::start_plain_for_tests`].
    async fn start(app: &Path, plain: Option<&str>, options: NativeDevOptions) -> Result<(Core, NativeTask), BuildError> {
        let app = app.canonicalize().map_err(|source| BuildError::AppDir { path: app.to_path_buf(), source })?;
        let target = ClientTarget::Native(options.platform);
        let react_compiler = setting(&app, options.react_compiler)?;
        let cache = Cache::open(react_compiler, options.cache.as_deref(), &[], &app)?;
        let scan = if plain.is_some() { RouteScan::default() } else { scan_routes_for(&app, target)? };
        let tsconfig = Tsconfig::load(&app)?;
        let public = PublicEnv::load(&app, &options.env, EnvMode::Development)?;
        let (native_name, name_warning) = if plain.is_some() { (app_name(&app), None) } else { native_app_name(&app)? };
        let defines = client_defines(target, &native_name, &public, EnvMode::Development);
        let worklets_version = worklets_version(&app)?;
        let uniwind = Uniwind::detect(&app)?;
        let runtime = if options.fast_refresh { dev_stubs::native_refresh_runtime(&app)? } else { None };
        let (fast_refresh, unavailable) = fast_refresh_state(options.fast_refresh, runtime.as_deref());
        let entry_code = match plain {
            None => entry_module(&scan.routes, fast_refresh),
            // A plain directory has no routes: the entry imports the plain entry by its path, after the preamble.
            Some(entry) => {
                let first = if fast_refresh { dev_stubs::preamble_import() } else { "" };
                format!("{first}import {};\n", serde_json::Value::String(app.join(entry).to_string_lossy().into_owned()))
            }
        };
        let native_options = NativeOptions {
            platform: options.platform,
            minify: false,
            bytecode: Bytecode::PlainJs,
            fingerprint: None,
            env: options.env.clone(),
            cancel: Cancel::new(),
            react_compiler: options.react_compiler,
            cache: options.cache.clone(),
            watch: options.watch.clone(),
        };
        let (css_entries, styles, resolutions) = (Arc::default(), Arc::default(), Arc::default());
        let inputs = NativeInputs {
            app: &app,
            options: &native_options,
            entry_code: &entry_code,
            tsconfig: tsconfig.as_ref(),
            defines: &defines,
            worklets_version: worklets_version.as_deref(),
            uniwind: uniwind.as_ref(),
            css_entries: &css_entries,
            styles: &styles,
            resolutions: &resolutions,
            react_compiler,
            cache: cache.as_ref(),
            mode: NativeMode::Dev { fast_refresh },
            refresh_runtime: runtime.as_deref().filter(|_| fast_refresh),
            maps: options.maps,
        };
        let step = match react_compiler {
            Setting::On => Ok(Arc::new(Step::new(&app, options.maps, Build::NativeDev, cache.clone())?.watched(&options.watch))),
            Setting::Off(state) => Err(state),
        };
        let findings = Findings::default();
        let plugin = plugin(&inputs, step.as_ref().ok().cloned(), &findings)?;
        // The dev build always shims a missing export: a second bundle run, as the production build does, is not
        // possible inside one engine (as on the web, `crate::dev`).
        let bundler_options = bundler_options(&inputs, true);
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
        let core = Core {
            engine,
            app,
            platform: options.platform,
            findings,
            step,
            pending,
            turn: tokio::sync::Mutex::default(),
            maps: options.maps,
        };
        core.engine.run().await.map_err(BuildError::Bundler)?;
        core.settle().await;
        let mut task = core.take_task();
        // The first build: no client holds an earlier output.
        task.page_change = PageChange::None;
        task.warnings.splice(0..0, scan.warnings.iter().map(|w| Diagnostic::new("route_warning", w.clone())));
        task.warnings.extend(name_warning);
        task.warnings.extend(unavailable);
        Ok((core, task))
    }

    /// The body of [`DevNative::change`].
    async fn change(&self, changes: &[FileChange]) -> NativeTask {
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
        // What a call whose future was dropped left behind belongs to no caller.
        let _ = self.engine.wait_for_ongoing_bundle().await;
        self.settle().await;
        let _ = self.take_task();
        self.engine.ensure_task_with_changed_files(changed).await;
        self.settle().await;
        self.take_task()
    }

    /// The end of each run of the engine: the load mark of each module that the run can have loaded is cleared, when
    /// no build runs (the reason is in `crate::dev`, `Core::settle`: Rolldown checks with a `debug_assert!` that a
    /// module is marked one time, and keeps the mark of a module whose load failed).
    async fn settle(&self) {
        // A closed engine runs nothing.
        let _ = self.engine.wait_for_ongoing_bundle().await;
        let mut ids: BTreeSet<String> = std::mem::take(&mut *lock(&self.findings.loaded));
        ids.extend(self.engine.get_module_ids().iter().map(ToString::to_string));
        let bundler = self.engine.bundler();
        let bundler = bundler.lock().await;
        if let Some(handle) = &bundler.last_bundle_handle {
            let driver = handle.plugin_driver();
            for id in ids {
                driver.invalidate_context_load_module(&id.as_str().into());
            }
        }
    }

    /// What the last task gave: the callbacks' results, the plugin's findings and the React Compiler tally, each taken.
    fn take_task(&self) -> NativeTask {
        let pending = std::mem::take(&mut *lock(&self.pending));
        let app = self.app.as_path();
        let (react_compiler, mut warnings) = match &self.step {
            Ok(step) => step.finish(),
            Err(state) => (off_report(state), Vec::new()),
        };
        let transformed = std::mem::take(&mut *lock(&self.findings.transformed)).into_iter().collect();
        let plugin_error = self.findings.take_error();
        let env_report = std::mem::take(&mut *lock(&self.findings.env_report));
        // The assets are not served in part A; the list of this task is dropped.
        let _ = self.findings.take_assets();
        let mut errors: Vec<Diagnostic> = Vec::new();
        let updates: Vec<ClientUpdate> = pending
            .updates
            .into_iter()
            .map(|update| {
                client_update(update, self.maps).unwrap_or_else(|(client, error)| {
                    errors.extend(error.diagnostics());
                    ClientUpdate::FullReload { client, reason: format!("the patch could not be lowered: {error}") }
                })
            })
            .collect();
        let page_change = page_change(updates.iter(), false);
        let build = match pending.output {
            Some(Ok(output)) => {
                if let Some(error) = plugin_error {
                    Err(error.diagnostics())
                } else {
                    if let Some(error) = pending.hmr_error {
                        errors.extend(error.into_vec().iter().map(|d| Diagnostic::from_rolldown(d, app)));
                    }
                    for warning in output.warnings.iter().chain(&pending.asset_warnings) {
                        match warning.kind().to_string().as_str() {
                            // A directive has no effect in one chunk.
                            "MODULE_LEVEL_DIRECTIVE" | "SOURCEMAP_BROKEN" => {}
                            "UNRESOLVED_IMPORT" => errors.push(Diagnostic::from_rolldown(warning, app)),
                            _ => warnings.push(Diagnostic::from_rolldown(warning, app)),
                        }
                    }
                    warnings.extend(env_report.warnings(ClientTarget::Native(self.platform)));
                    let chunks: Vec<_> = output
                        .assets
                        .iter()
                        .chain(&pending.assets)
                        .filter_map(|o| match o {
                            Output::Chunk(chunk) => Some(chunk),
                            Output::Asset(_) => None,
                        })
                        .collect();
                    match chunks.as_slice() {
                        _ if !errors.is_empty() => Err(dedup(std::mem::take(&mut errors))),
                        [chunk] => Ok(NativeDevOutput {
                            chunk: Arc::from(chunk.code.as_str()),
                            map: chunk.map.as_ref().map(|map| Arc::from(map.to_json_string())),
                            assets: BTreeMap::new(),
                        }),
                        other => Err(BuildError::NativeTransform {
                            step: "dev",
                            file: String::new(),
                            reason: format!("the native dev build gave {} chunks", other.len()),
                        }
                        .diagnostics()),
                    }
                }
            }
            Some(Err(error)) => Err(match plugin_error {
                Some(error) => error.diagnostics(),
                None => dedup(error.into_vec().iter().map(|d| Diagnostic::from_rolldown(d, app)).collect()),
            }),
            None => Err(match (plugin_error, pending.hmr_error) {
                (Some(error), _) => error.diagnostics(),
                (None, Some(error)) => dedup(error.into_vec().iter().map(|d| Diagnostic::from_rolldown(d, app)).collect()),
                (None, None) => vec![Diagnostic::new("dev_engine", "the dev engine ended the task with no output")],
            }),
        };
        // A patch that did not lower is an error of the task too.
        let build = match build {
            Ok(_) if !errors.is_empty() => Err(dedup(errors)),
            build => build,
        };
        NativeTask { build, updates, page_change, warnings, react_compiler, transformed }
    }
}

/// The update of one client, with the code of a patch lowered (and the statement that reports it as run). `Err`: the
/// client and the error of the lowering step.
fn client_update(update: ClientHmrUpdate, maps: bool) -> Result<ClientUpdate, (String, BuildError)> {
    let client = update.client_id;
    match update.update {
        HmrUpdate::Patch(patch) => {
            // With maps (stage 3), the map of the lowered patch: the lowering step's map joined with the engine's.
            let lowered = match (maps, patch.sourcemap.as_deref()) {
                (true, Some(engine_map)) => swc::hermes_dev_text_mapped(&patch.code, swc::HermesText::Patch).and_then(|stepped| {
                    let map = stepped.map.as_ref().map(|lowering| maps::lowered_map(engine_map, lowering, 0)).transpose()?;
                    Ok((stepped.code, map))
                }),
                _ => lower_patch(&patch.code).map(|code| (code, None)),
            };
            match lowered {
                Ok((code, map)) => Ok(ClientUpdate::Patch {
                    patch: Patch {
                        // The lowering step prints no comment, so the patch has no map comment; the delivery statement
                        // is a line after the last mapped line, so the map still holds.
                        code: with_delivery(&code, &patch.filename, None),
                        map_file: map.as_ref().map(|_| format!("{}.map", patch.filename)),
                        file: patch.filename,
                        map,
                        seq: patch.seq,
                        changed_ids: patch.changed_ids,
                    },
                    client,
                }),
                Err(error) => Err((client, error)),
            }
        }
        HmrUpdate::FullReload { reason } => Ok(ClientUpdate::FullReload { client, reason }),
        HmrUpdate::Noop => Ok(ClientUpdate::Noop { client }),
    }
}
