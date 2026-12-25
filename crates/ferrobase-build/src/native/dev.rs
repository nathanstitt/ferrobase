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
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use rolldown::{BundlerConfig, plugin::__inner::Pluginable};
use rolldown_common::{ClientHmrUpdate, HmrUpdate, Output, WatcherChangeKind};
use rolldown_error::BuildDiagnostic;
use rolldown_utils::indexmap::FxIndexMap;

use super::{
    Bytecode, Findings, NativeInputs, NativeMode, NativeOptions, Platform,
    assets::{self, NativeAsset},
    bundler_options, dev_stubs,
    entry::NativeEntry,
    maps, native_app_name, notice, plugin, swc, worklets_version,
};
use crate::absorbed::{AbsorbedAliases, Side};
use crate::client_packages::{ClientOwners, check_client_packages};
use crate::dev::{
    ChangeKind, ClientUpdate, EngineCore, EngineGraph, FileChange, Kind, OBSERVER, PageChange, Patch, dedup, exports, fast_refresh_state,
    forget_deleted, forget_deleted_edges, joined, lock, page_change, sort_warning, with_delivery,
};
use crate::diagnostic::Diagnostic;
use crate::env::{BuildEnv, ClientTarget, EnvMode, PublicEnv, client_defines, js_string};
use crate::error::BuildError;
use crate::output::{Cancel, ReactCompiler};
use crate::react_compiler::{Build, CompileWatch, ReactCompilerReport, Setting, Step, cache::Cache, off_report, setting};
use crate::resolve::Tsconfig;
use crate::routes::{RouteScan, scan_routes_with};
use crate::uniwind::{NativeStyles, Uniwind};
use crate::web::{app_name, is_dependency_missing_export};

/// The reason of the reload of a JavaScript change when the engine has no Fast Refresh.
const NO_FAST_REFRESH: &str = "no Fast Refresh";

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
    /// The bytes of each asset file of the build, by its path below `/assets/` (the URL that React Native asks a dev
    /// server for: `<dir>/<name>@<scale>x.<type>`, as `NativeAsset::served_paths` gives it).
    pub assets: BTreeMap<String, Arc<[u8]>>,
}

/// The lowered text of one build, as a phone gets it after the head line.
#[derive(Debug)]
pub struct NativeDevBundle {
    /// The build number of the text: the count of good builds of the engine when the build ended. The head line names it.
    pub build: u64,
    /// The text for Hermes ([`lower`]): the notice line, the prelude, then the modules.
    pub build_text: Arc<str>,
    /// Its source map, when the engine makes maps (stage 3): the head line and the notice line are its first two lines.
    pub map: Option<Arc<str>>,
}

/// Why [`DevNative::bundle`] has no text.
#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    /// No build of this engine was good. The errors of the last task.
    #[error("the native build failed")]
    NoGoodBuild(Vec<Diagnostic>),
    /// The lowering step failed on the chunk of the last good build.
    #[error(transparent)]
    Lower(#[from] BuildError),
}

/// The changed ids of a native patch as the phone gets them. The style module (a CSS entry, which is a module of
/// uniwind's styles on native) has to run before the components that use it, and the runtime's walk takes the last
/// changed id first, so the style module goes last. Other ids keep their order.
#[must_use]
pub fn style_module_runs_first(ids: &[String]) -> Vec<String> {
    let mut sorted = ids.to_vec();
    sorted.sort_by_key(|id| id.ends_with(".css"));
    sorted
}

/// The first line of each bundle answer (spec 8): `var __FERROBASE_DEV__={…};` with the session, the build number of
/// `bundle`, the platform, the client id and the session secret. Each text value is written as a JSON string with the
/// line separators escaped, so the line is one line of JavaScript whatever the values hold.
#[must_use]
pub fn head_line(session: &str, bundle: &NativeDevBundle, platform: Platform, client: &str, secret: &str) -> String {
    let build = bundle.build;
    format!(
        "var __FERROBASE_DEV__={{\"session\":{},\"build\":{build},\"platform\":{},\"client\":{},\"secret\":{}}};\n",
        js_string(session),
        js_string(platform.as_str()),
        js_string(client),
        js_string(secret)
    )
}

/// The native build of an app in dev mode for one platform: one dev engine, the plugin's findings, and the React
/// Compiler step.
///
/// Each call that runs the engine runs in a task of its own that the caller only waits for, as in
/// [`crate::dev::DevWeb`]: a dropped call never stops a build half way.
///
/// A clone is a handle of the same engine (a bundle request lowers with a handle, outside the caller's lock).
#[derive(Clone)]
pub struct DevNative {
    core: Arc<Core>,
}

/// What the native build keeps besides the engine of [`EngineCore`] (`Deref`: `engine`, `pending`, `turn`, `clients`).
struct Core {
    base: EngineCore,
    app: PathBuf,
    platform: Platform,
    /// Whether the build has the refresh code (the preamble and the footers): the option of the start, when the app has
    /// the runtime. It decides the text of the entry, so it never changes.
    refresh_code: bool,
    /// Whether a JavaScript change is a hot update: `refresh_code`, and after the first build exactly one copy of the
    /// refresh runtime in the bundle (two copies turn it off, with a warning).
    fast_refresh: AtomicBool,
    /// The plain entry of `start_plain_for_tests`: its engine has no routes to read again.
    plain: bool,
    /// The source of the native entry and the places of its route files, shared with the plugin: `full_build` writes
    /// them again from the routes.
    entry: Arc<Mutex<NativeEntry>>,
    /// The watch of the start: each full build reads the client packages from it again.
    watch: CompileWatch,
    findings: Findings,
    /// uniwind's native style module of each CSS entry, shared with the plugin. The start of each task keeps only the
    /// modules that are still current, so that a task makes each other style module again from its inputs, once.
    styles: Arc<Mutex<BTreeMap<PathBuf, NativeStyles>>>,
    /// The React Compiler step, or the state of its report when the setting is off.
    step: Result<Arc<Step>, &'static str>,
    /// Whether the engine makes source maps (`NativeDevOptions::maps`).
    maps: bool,
    /// The importer search of the missing exports, and what it parsed (as in `crate::dev`).
    exports: Mutex<exports::Cache>,
    /// The asset files of each asset module that a task loaded, by module id: an incremental build loads only the
    /// changed modules, so the files of the others are kept here.
    assets: Mutex<AssetRecord>,
    /// The last good build and the errors of the last task.
    builds: Mutex<Builds>,
    /// The lowered text of a good build, by its number: one lowering for one build.
    lowered: tokio::sync::Mutex<Option<(u64, Arc<NativeDevBundle>)>>,
    /// The page names of the module ids outside the app, which the bundle and each patch use (final review of 4e, I3).
    page_names: crate::page_ids::PageNames,
    /// How many times the lowering step ran for a whole chunk.
    lowerings: AtomicUsize,
    /// The CSS entries whose style module the start of the task kept (Review 11, item 2).
    styles_kept: Mutex<BTreeSet<PathBuf>>,
    /// How many times a task made a style module (ran Tailwind and uniwind's build code).
    style_runs: AtomicUsize,
    /// The hold of the next bundle request ([`DevNative::hold_next_bundle`]).
    #[cfg(feature = "test-support")]
    hold: Mutex<Option<BundleHold>>,
}

/// A held bundle request: it tells the build number that it took, then waits for the release.
#[cfg(feature = "test-support")]
type BundleHold = (tokio::sync::oneshot::Sender<u64>, tokio::sync::oneshot::Receiver<()>);

/// The files of one asset module: each path below `/assets/` with its bytes.
type AssetFiles = Vec<(String, Arc<[u8]>)>;

/// What `bundle` reads: the count of good builds, the output of the last one, and the errors of the last task.
#[derive(Default)]
struct Builds {
    good: u64,
    last: Option<NativeDevOutput>,
    errors: Vec<Diagnostic>,
}

impl std::ops::Deref for Core {
    type Target = EngineCore;

    fn deref(&self) -> &EngineCore {
        &self.base
    }
}

/// The lowering step for a whole chunk or a patch: the ESM text of the dev engine becomes the script that Hermes runs
/// (`swc::hermes_dev_text`: no `export`, no `import.meta`, the runtime's `import()` through the shell's loader, the
/// modules in a function scope after the prelude), async functions and generators become generators that helpers
/// wrap, because Hermes has no async generators, and block scoping becomes function scoping, so that a closure made in
/// a loop of Hermes reads the value of its own turn. The notice of the prelude stays the first line.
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
        joined(ferrobase_spawn::spawn(async move { core.change(&changes, None).await })).await
    }

    /// As [`DevNative::change`], after a check of the style modules (`scan`, from [`stale_style_entries`] of this
    /// engine's [`DevNative::style_inputs`]): the start of the task takes its result for each entry that it checked, and
    /// does not scan again (plan nb-g40, R6: one class scan for a batch).
    pub async fn change_checked(&self, changes: &[FileChange], scan: StyleScan) -> NativeTask {
        let core = self.core.clone();
        let changes = changes.to_vec();
        joined(ferrobase_spawn::spawn(async move { core.change(&changes, Some(&scan)).await })).await
    }

    /// Reads the routes again and builds everything in the same engine. Each registered client gets a reload.
    ///
    /// # Errors
    ///
    /// A route error of the route scan, and `BuildError::Bundler` when the engine is closed.
    pub async fn full_build(&self) -> Result<NativeTask, BuildError> {
        let core = self.core.clone();
        joined(ferrobase_spawn::spawn(async move { core.full_build().await })).await
    }

    /// The lowered text of the last good build. The lowering step runs one time for one build: a second call, also one
    /// that comes while the first runs, gets the same `Arc`. A call that comes while a task runs waits for its end.
    ///
    /// # Errors
    ///
    /// [`BundleError::NoGoodBuild`] with the errors of the last task when no build of this engine was good, and
    /// [`BundleError::Lower`] when the lowering step fails.
    pub async fn bundle(&self) -> Result<Arc<NativeDevBundle>, BundleError> {
        let core = self.core.clone();
        joined(ferrobase_spawn::spawn(async move { core.bundle(None).await })).await
    }

    /// As [`Self::bundle`], and registers the client `client` in the same step: no task runs between the two, so the
    /// engine's record of the client is the build of the text that it gets.
    ///
    /// # Errors
    ///
    /// As [`Self::bundle`]. With [`BundleError::NoGoodBuild`] the client is not registered.
    pub async fn bundle_for(&self, client: &str) -> Result<Arc<NativeDevBundle>, BundleError> {
        let core = self.core.clone();
        let client = client.to_string();
        joined(ferrobase_spawn::spawn(async move { core.bundle(Some(&client)).await })).await
    }

    /// Holds the next bundle request after it took its build: the first value gets the build number, and the request
    /// goes on when the test sends on the second (for a test of two requests at one time).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn hold_next_bundle(&self) -> (tokio::sync::oneshot::Receiver<u64>, tokio::sync::oneshot::Sender<()>) {
        let (reached, reached_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        *lock(&self.core.hold) = Some((reached, release_rx));
        (reached_rx, release)
    }

    /// The build number of the last good build: the count of the good builds that changed what a client runs
    /// ([`NativeDevBundle::build`] of the text that [`Self::bundle`] gives). 0 before the first good build.
    #[must_use]
    pub fn build(&self) -> u64 {
        lock(&self.core.builds).good
    }

    /// The platform of the engine.
    #[must_use]
    pub fn platform(&self) -> Platform {
        self.core.platform
    }

    /// Whether a JavaScript change is a hot update: the option of the start, the runtime in the app, and one copy of the
    /// refresh runtime in the bundle. With `false`, each JavaScript change is a reload.
    #[must_use]
    pub fn fast_refresh(&self) -> bool {
        self.core.fast_refresh.load(Ordering::SeqCst)
    }

    /// The file of each module that the engine's graph holds or held: each module id that is an absolute path, with no
    /// query. The session merges the changes of a batch with these (as `DevWeb::module_files`). It gives the engine a
    /// changed path only when the path is one of these, a file of [`DevNative::asset_files`], or in [`DevNative::missing`]
    /// (plan nb-g40, R1, R11, R12).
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

    /// What the failed imports of app code of the last tasks would read (plan nb-g40, R2, R3), as `DevWeb::missing`.
    #[must_use]
    pub fn missing(&self) -> crate::MissingSet {
        lock(&self.core.findings.missing).set()
    }

    /// Says that the session dropped a change that it did not give the engine, as `DevWeb::note_dropped`.
    pub fn note_dropped(&self) {
        self.core.note_dropped();
    }

    /// The assets that the entry reaches after the last task (plan nb-g40, R12): a change of one of their files (a
    /// scale file, which is no module) is work of the engine, which makes the asset module again.
    #[must_use]
    pub fn asset_files(&self) -> UsedAssets {
        let record = lock(&self.core.assets);
        UsedAssets { assets: record.used.values().cloned().collect(), platform: Some(self.core.platform) }
    }

    /// What [`stale_style_entries`] compares, for each CSS entry whose style module the engine keeps (plan nb-g40, R6):
    /// a copy, so the caller can drop its lock of the engine before the scan.
    #[must_use]
    pub fn style_inputs(&self) -> StyleInputs {
        let styles = lock(&self.core.styles);
        StyleInputs(styles.iter().map(|(entry, styles)| (entry.clone(), styles.inputs_of_current())).collect())
    }

    /// How many times the lowering step ran for a whole chunk (for a test).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn lowerings(&self) -> usize {
        self.core.lowerings.load(Ordering::SeqCst)
    }

    /// The style module that the last task used (for a test).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn style_module_for_tests(&self) -> Option<String> {
        self.style_module()
    }

    /// How many times a task made a style module: ran Tailwind and uniwind's build code (for a test).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn style_runs(&self) -> usize {
        self.core.style_runs.load(Ordering::SeqCst)
    }

    /// Registers the client `client`: the HMR stage of each later task gives it one update. [`OBSERVER`] is always
    /// registered; a call with it does nothing.
    pub async fn register_client(&self, client: &str) {
        self.core.base.register_client(client).await;
    }

    /// Removes the client `client` (a phone that went; a reload is a new client): it gets no more updates, and the
    /// engine drops its payloads that wait. [`OBSERVER`] is never removed; a call with it does nothing.
    pub async fn remove_client(&self, client: &str) {
        self.core.base.remove_client(client).await;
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

    /// The style module that the last task made (uniwind's native style module of the CSS entry), when it made one.
    pub(crate) fn style_module(&self) -> Option<String> {
        lock(&self.core.styles).values().next().map(|styles| styles.module.clone())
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
        let client = options.watch.client_packages();
        check_client_packages(&app, &client)?;
        let scan = if plain.is_some() { RouteScan::default() } else { scan_routes_with(&app, target, &client)? };
        let tsconfig = Tsconfig::load(&app)?;
        let public = PublicEnv::load(&app, &options.env, EnvMode::Development)?;
        let (native_name, name_warning) = if plain.is_some() { (app_name(&app), None) } else { native_app_name(&app)? };
        let defines = client_defines(target, &native_name, &public, EnvMode::Development);
        let worklets_version = worklets_version(&app)?;
        let absorbed = AbsorbedAliases::of_app(&app, Side::Native)?;
        let uniwind = Uniwind::detect(&app)?;
        let runtime = if options.fast_refresh { dev_stubs::native_refresh_runtime(&app)? } else { None };
        let (fast_refresh, unavailable) = fast_refresh_state(options.fast_refresh, runtime.as_deref());
        let entry = match plain {
            None => NativeEntry::of(
                &app,
                &scan,
                NativeMode::Dev { fast_refresh },
                &client,
                &options.watch.build_identity(),
                options.watch.package_imports(),
            )?,
            // A plain directory has no routes: the entry imports the plain entry by its path, after the preamble.
            Some(entry) => {
                let first = if fast_refresh { dev_stubs::preamble_import() } else { "" };
                let code = format!("{first}import {};\n", serde_json::Value::String(app.join(entry).to_string_lossy().into_owned()));
                // The packages of the watch still own their files: the guards name them as a build does.
                let owners = crate::client_packages::ClientOwners::new(&app, &client, options.watch.package_imports())?;
                NativeEntry { code, owners, ..NativeEntry::default() }
            }
        };
        let entry_code = Arc::new(Mutex::new(entry));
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
            known_bytecode: Vec::new(),
            schema_version: None,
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
            absorbed: &absorbed,
            css_entries: &css_entries,
            styles: &styles,
            resolutions: &resolutions,
            react_compiler,
            cache: cache.as_ref(),
            mode: NativeMode::Dev { fast_refresh },
            refresh_runtime: runtime.as_deref().filter(|_| fast_refresh),
            maps: options.maps,
            link_files: None,
        };
        let step = match react_compiler {
            Setting::On => Ok(Arc::new(Step::new(&app, options.maps, Build::NativeDev, cache.clone())?.watched(&options.watch))),
            Setting::Off(state) => Err(state),
        };
        let findings = Findings::default();
        let plugin = plugin(&inputs, step.as_ref().ok().cloned(), &findings, None)?;
        // The dev build always shims a missing export: a second bundle run, as the production build does, is not
        // possible inside one engine (as on the web, `crate::dev`).
        let bundler_options = bundler_options(&inputs, true);
        let base = EngineCore::new(BundlerConfig::new(bundler_options, vec![Arc::new(Pluginable::new(plugin))]))?;
        let core = Core {
            base,
            app,
            platform: options.platform,
            refresh_code: fast_refresh,
            fast_refresh: AtomicBool::new(fast_refresh),
            plain: plain.is_some(),
            entry: entry_code,
            watch: options.watch.clone(),
            findings,
            styles,
            step,
            maps: options.maps,
            exports: Mutex::default(),
            assets: Mutex::default(),
            builds: Mutex::default(),
            lowered: tokio::sync::Mutex::default(),
            page_names: crate::page_ids::PageNames::default(),
            lowerings: AtomicUsize::new(0),
            styles_kept: Mutex::default(),
            style_runs: AtomicUsize::new(0),
            #[cfg(feature = "test-support")]
            hold: Mutex::default(),
        };
        core.run().await?;
        core.settle().await;
        let mut task = core.take_task().await;
        // The first build: no client holds an earlier output.
        task.page_change = PageChange::None;
        let help_warnings = lock(&core.entry).help_warnings.clone();
        task.warnings.splice(0..0, scan.warnings.iter().map(|w| Diagnostic::new("route_warning", w.clone())).chain(help_warnings));
        task.warnings.extend(name_warning);
        task.warnings.extend(unavailable);
        task.warnings.extend(core.check_refresh_copies());
        Ok((core, task))
    }

    /// After the first build: a bundle with more than one copy of the refresh runtime cannot refresh (fact N4), so Fast
    /// Refresh goes off for this engine, and the warning says which files are the copies. Fewer than two copies (none: the
    /// first build failed and its graph is empty) change nothing.
    fn check_refresh_copies(&self) -> Option<Diagnostic> {
        if !self.refresh_code {
            return None;
        }
        let files: BTreeSet<PathBuf> = self.engine.get_module_ids().iter().map(|id| PathBuf::from(id.as_str())).collect();
        let copies = dev_stubs::refresh_copy_files(&files);
        if copies.len() < 2 {
            return None;
        }
        self.fast_refresh.store(false, Ordering::SeqCst);
        Some(Diagnostic::new("fast_refresh_two_copies", dev_stubs::two_copies_warning(&self.app, &copies)))
    }

    /// The body of [`DevNative::change`].
    async fn change(&self, changes: &[FileChange], scan: Option<&StyleScan>) -> NativeTask {
        let _turn = self.turn.lock().await;
        self.begin(scan).await;
        forget_deleted(&self.findings.missing, |path| lock(&self.entry).owners.canonical_forms(path), changes);
        // After `begin`: the record of used assets and the module infos are of the last task, which has ended.
        let changes = &self.with_asset_modules(changes);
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
        let deletes_a_module = changes
            .iter()
            .any(|change| change.kind == ChangeKind::Delete && self.engine.get_module_info(&change.path.to_string_lossy()).is_some())
            || self.deletes_a_watched_file(changes).await;
        // As `DevWeb::change`: the old imports of a deleted module leave the map of the import chain.
        forget_deleted_edges(&self.findings.resolved, changes);
        self.clear_resolver_cache_if_dropped().await;
        self.engine.ensure_task_with_changed_files(changed).await;
        self.settle().await;
        if !deletes_a_module {
            return self.finish_change().await;
        }
        // As `DevWeb::change` (5d): the build after the HMR stage scans each changed file again as an entry, and a deleted
        // file cannot be resolved, so its result says nothing about the files (an editor's rename, a `git checkout`). It
        // is dropped. When the HMR stage failed, its errors are the task's (an importer of the deleted module fails as in
        // production), and no full build runs. Else the updates are kept, and one full build reads the graph again from
        // the entry. A closed engine runs nothing; the task then has no output, which is its error.
        let hmr_failed = {
            let mut pending = lock(&self.pending);
            pending.output = None;
            pending.hmr_error.is_some()
        };
        if !hmr_failed && self.trigger_full_build().is_ok() {
            let _ = self.engine.wait_for_ongoing_bundle().await;
            self.settle().await;
        }
        self.finish_change().await
    }

    /// The task of a change. After a good task, the failed imports of each importer that left the graph leave the record
    /// (plan nb-g40, R3), as `DevWeb`'s: a module of the graph that the task built has no failed import. After a failed
    /// task the graph can be partial, so the record stays as it is.
    async fn finish_change(&self) -> NativeTask {
        let task = self.take_task().await;
        if task.build.is_ok() {
            // The engine is asked with no lock of the record held.
            let importers = lock(&self.findings.missing).importers();
            let gone: BTreeSet<String> = importers
                .into_iter()
                .filter(|importer| {
                    !self
                        .engine
                        .get_module_info(importer)
                        .is_some_and(|info| info.is_entry || !info.importers.is_empty() || !info.dynamic_importers.is_empty())
                })
                .collect();
            lock(&self.findings.missing).retain_importers(|importer, _| !gone.contains(importer));
        }
        task
    }

    /// `changes`, with an `Update` of the module of each used asset that a changed file belongs to (a scale file, which
    /// `asset_module` reads and Rolldown does not load), so that Rolldown loads the module again (plan nb-g40, R12). A
    /// changed file that is no module is not given to the engine: the build would scan it as an entry, and a deleted
    /// one could not be resolved. A changed module stays, also when it is a file of another asset (`x.ios.png`, which
    /// the asset of `x.png` takes on iOS).
    fn with_asset_modules(&self, changes: &[FileChange]) -> Vec<FileChange> {
        let record = lock(&self.assets);
        let mut out: Vec<FileChange> = Vec::new();
        for change in changes {
            let owners: Vec<PathBuf> = record
                .used
                .iter()
                .filter(|(_, asset)| assets::is_file_of(asset, &change.path, self.platform))
                .map(|(module, _)| PathBuf::from(module.split('?').next().unwrap_or(module)))
                .collect();
            if owners.is_empty() || self.engine.get_module_info(&change.path.to_string_lossy()).is_some() {
                out.push(change.clone());
            }
            for path in owners {
                let named = |c: &FileChange| c.path == path;
                if !changes.iter().any(named) && !out.iter().any(named) {
                    out.push(FileChange { path, kind: ChangeKind::Update });
                }
            }
        }
        out
    }

    /// Whether `changes` delete a file that a module of the last build watches (a file below a class-scan directory of
    /// the style module). The HMR stage makes the module again, but the build after it scans the deleted path as an
    /// entry, as it does a deleted module, so the same full build follows.
    async fn deletes_a_watched_file(&self, changes: &[FileChange]) -> bool {
        let deleted: Vec<&Path> =
            changes.iter().filter(|change| change.kind == ChangeKind::Delete).map(|change| change.path.as_path()).collect();
        if deleted.is_empty() {
            return false;
        }
        let bundler = self.engine.bundler();
        let bundler = bundler.lock().await;
        let Some(handle) = &bundler.last_bundle_handle else { return false };
        // The rule of Rolldown's HMR stage (`compute_hmr_update_for_file_changes`): a module watches a changed path when
        // one of its transform dependencies is the path or a directory above it. They are kept across incremental builds.
        handle
            .plugin_driver()
            .transform_dependencies
            .iter()
            .any(|entry| deleted.iter().any(|path| path.ancestors().any(|ancestor| entry.value().contains(ancestor))))
    }

    /// Starts a full build of the engine. Its scan resolves each import again, so the roots of the one-copy backstop
    /// start empty; a partial scan keeps them (`OneCopyRoots::clear_roots`).
    fn trigger_full_build(&self) -> rolldown_error::BuildResult<()> {
        self.findings.one_copy.clear_roots();
        self.engine.trigger_full_build()
    }

    /// The start of a turn: what a call whose future was dropped left behind (a running build, its results, the plugin's
    /// findings) belongs to no caller, and is dropped. Each call runs in a task of its own, so this is a guard.
    async fn begin(&self, scan: Option<&StyleScan>) {
        // A closed engine has nothing running; the call that follows gives the error.
        let _ = self.engine.wait_for_ongoing_bundle().await;
        let _ = self.collect();
        self.settle().await;
        // Review 11, item 2: a style module stays only while a module made now would be the same (its stylesheets have
        // the same bytes, and a class scan gives the same candidates); a load in this task makes each other one again.
        // The scan is cheap; Tailwind's build and uniwind's build code are not. An entry that the caller's `scan`
        // checked for this task is not scanned again (plan nb-g40, R6): a change after that check is a later batch.
        let mut styles = lock(&self.styles);
        styles.retain(|entry, styles| scan.and_then(|scan| scan.current(entry)).unwrap_or_else(|| styles.still_current()));
        *lock(&self.styles_kept) = styles.keys().cloned().collect();
    }

    /// The body of [`DevNative::full_build`].
    async fn full_build(&self) -> Result<NativeTask, BuildError> {
        let client = self.watch.client_packages();
        check_client_packages(&self.app, &client)?;
        let scan =
            if self.plain { RouteScan::default() } else { scan_routes_with(&self.app, ClientTarget::Native(self.platform), &client)? };
        let entry = if self.plain {
            None
        } else {
            Some(NativeEntry::of(
                &self.app,
                &scan,
                NativeMode::Dev { fast_refresh: self.refresh_code },
                &client,
                &self.watch.build_identity(),
                self.watch.package_imports(),
            )?)
        };
        let help_warnings = entry.as_ref().map_or_default(|entry| entry.help_warnings.clone());
        let _turn = self.turn.lock().await;
        self.begin(None).await;
        // The full build resolves each import again: a failed one records itself again.
        lock(&self.findings.missing).clear();
        if let Some(entry) = entry {
            *lock(&self.entry) = entry;
        }
        self.clear_resolver_cache_if_dropped().await;
        self.trigger_full_build().map_err(BuildError::Bundler)?;
        self.engine.wait_for_ongoing_bundle().await.map_err(BuildError::Bundler)?;
        self.settle().await;
        let mut task = self.take_task().await;
        task.warnings.splice(0..0, scan.warnings.iter().map(|w| Diagnostic::new("route_warning", w.clone())).chain(help_warnings));
        Ok(task)
    }

    /// The body of [`DevNative::bundle`]: the lowering runs on a blocking thread while `lowered` is held, so a second
    /// caller waits and then reads the kept text.
    ///
    /// With `client`, the client is registered while the turn is held, after the build was taken: no task runs between
    /// the two, so the engine's record of the client is the build of the text (Review 9).
    async fn bundle(&self, client: Option<&str>) -> Result<Arc<NativeDevBundle>, BundleError> {
        // A task that runs ends first: the bundle is of the last good build at its end (spec 7).
        let (number, output) = {
            let _turn = self.turn.lock().await;
            let taken = {
                let builds = lock(&self.builds);
                match &builds.last {
                    Some(output) => (builds.good, output.clone()),
                    None => return Err(BundleError::NoGoodBuild(builds.errors.clone())),
                }
            };
            if let Some(client) = client {
                self.base.register_client(client).await;
            }
            taken
        };
        #[cfg(feature = "test-support")]
        self.held(number).await;
        let mut kept = self.lowered.lock().await;
        if let Some((built, bundle)) = kept.as_ref()
            && *built == number
        {
            return Ok(bundle.clone());
        }
        let (text, map) = joined(ferrobase_spawn::spawn_blocking(move || lower_mapped(&output.chunk, output.map.as_deref()))).await?;
        self.lowerings.fetch_add(1, Ordering::SeqCst);
        let bundle = Arc::new(NativeDevBundle { build: number, build_text: Arc::from(text), map: map.map(Arc::from) });
        // A request that took an older build (it waited while a newer one was lowered) keeps the newer text.
        if kept.as_ref().is_none_or(|(built, _)| *built < number) {
            *kept = Some((number, bundle.clone()));
        }
        Ok(bundle)
    }

    /// The hold of [`DevNative::hold_next_bundle`], when one is set: tells `number` and waits for the release.
    #[cfg(feature = "test-support")]
    async fn held(&self, number: u64) {
        let hold = lock(&self.hold).take();
        if let Some((reached, release)) = hold {
            let _ = reached.send(number);
            let _ = release.await;
        }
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

    /// What the last task gave (`collect`), with the observer's update in place of an update in the task, and the
    /// record of the last good build for `bundle`. The observer's patch is reported as run, so that its record of the
    /// modules follows the output.
    ///
    /// A task that built with no update of the observer ran no HMR stage: it was a full build (`full_build`, the full
    /// build after a delete, or a change that the engine ran as a full build after a failed one). No client can know what
    /// changed then, so each registered client with no update gets a reload (as `DevWeb`, 5d review of Task 12).
    async fn take_task(&self) -> NativeTask {
        let (mut task, observer) = self.collect();
        {
            let mut kept = lock(&self.styles_kept);
            let styles = lock(&self.styles);
            let made = styles.keys().filter(|entry| !kept.contains(*entry)).count();
            self.style_runs.fetch_add(made, Ordering::SeqCst);
            *kept = styles.keys().cloned().collect();
        }
        // Review 9: a build is good only when the text for Hermes can be made from its chunk (no top-level `await`, no
        // other refusal of the step). The check runs here, with or without a client, and one time for the build; a
        // request never lowers a build that the step refuses, and the last good build stays.
        if let Ok(output) = &task.build {
            let chunk = output.chunk.clone();
            if let Err(error) = joined(ferrobase_spawn::spawn_blocking(move || swc::hermes_dev_check(&chunk, swc::HermesText::Chunk))).await
            {
                task.build = Err(error.diagnostics());
            }
        }
        // Review 11, item 1: a module with a top-level `await` that the graph reaches is the error of the production
        // build (`invalid_tla_format`). The chunk gives such a route an `async` initializer, which the text step accepts,
        // so the check reads Rolldown's own flag of each module (`NativePlugin::module_parsed`).
        // With a client, the patch of such a module has an `async` factory, which the text step refuses first: the
        // error of production takes the place of that one.
        let awaits = self.top_level_await_errors();
        if !awaits.is_empty() {
            let others = match std::mem::replace(&mut task.build, Err(Vec::new())) {
                Ok(_) => Vec::new(),
                Err(errors) => {
                    errors.into_iter().filter(|e| !(e.code == "native_transform" && e.message.contains("top-level await"))).collect()
                }
            };
            task.build = Err(awaits.into_iter().chain(others).collect());
        }
        let full_build = self.reload_after_full_build(task.build.is_ok(), &observer, &mut task.updates);
        task.page_change = page_change(observer.iter().chain(&task.updates), full_build);
        if task.page_change == PageChange::Code && !self.fast_refresh.load(Ordering::SeqCst) {
            task.page_change = PageChange::Reload(NO_FAST_REFRESH.to_string());
        }
        self.observer_ran(&observer).await;
        let mut builds = lock(&self.builds);
        match &task.build {
            // Ruling 2 of Task 16: a task that changes nothing that a client runs (no update, no full build) keeps the
            // build number and the text of the last good build, so a phone that connects again gets no needless reload.
            Ok(_) if task.page_change == PageChange::None && builds.last.is_some() => builds.errors.clear(),
            Ok(output) => {
                builds.good += 1;
                builds.last = Some(output.clone());
                builds.errors.clear();
            }
            Err(errors) => builds.errors.clone_from(errors),
        }
        drop(builds);
        task
    }

    /// What the last task gave: the callbacks' results, the plugin's findings and the React Compiler tally, each taken;
    /// and the observer's updates, apart (not lowered: no phone runs them). Its `page_change` is `None`; `take_task`
    /// sets it.
    fn collect(&self) -> (NativeTask, Vec<ClientUpdate>) {
        let pending = self.take_pending();
        let app = self.app.as_path();
        let (react_compiler, mut warnings) = match &self.step {
            Ok(step) => step.finish(),
            Err(state) => (off_report(state), Vec::new()),
        };
        let transformed = std::mem::take(&mut *lock(&self.findings.transformed)).into_iter().collect();
        let plugin_error = self.findings.take_error();
        let env_report = std::mem::take(&mut *lock(&self.findings.env_report));
        let fallback_warnings = self.findings.fallback_warnings();
        let mut errors: Vec<Diagnostic> = Vec::new();
        // The asset modules that the task loaded, with their files; kept from task to task.
        self.keep_assets(&mut errors);
        let (observer, clients): (Vec<ClientHmrUpdate>, Vec<ClientHmrUpdate>) =
            pending.updates.into_iter().partition(|update| update.client_id == OBSERVER);
        let observer = observer.into_iter().map(observer_update).collect();
        let updates: Vec<ClientUpdate> = clients
            .into_iter()
            .map(|update| {
                client_update(update, self.maps, &self.app, &self.page_names).unwrap_or_else(|(client, error)| {
                    errors.extend(error.diagnostics());
                    ClientUpdate::FullReload { client, reason: format!("the patch could not be lowered: {error}") }
                })
            })
            .collect();
        let build = match pending.output {
            Some(Ok(output)) => match plugin_error {
                Some(error) => Err(error.diagnostics()),
                None => {
                    if let Some(error) = pending.hmr_error {
                        errors.extend(error.into_vec().iter().map(|d| Diagnostic::from_rolldown(d, app)));
                    }
                    let mut rolldown_warnings = pending.asset_warnings;
                    rolldown_warnings.extend(output.warnings);
                    self.judge_warnings(rolldown_warnings, &mut errors, &mut warnings);
                    warnings.extend(env_report.warnings(ClientTarget::Native(self.platform)));
                    warnings.extend(fallback_warnings);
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
                            // Each module id outside the app gets its page name here, so each reader of the chunk
                            // (the bundle, a test) has the names that the patches use (final review of 4e, I3).
                            chunk: Arc::from(crate::page_ids::page_module_ids(&chunk.code, &self.app, &self.page_names)),
                            map: chunk.map.as_ref().map(|map| Arc::from(map.to_json_string())),
                            assets: self.live_assets(),
                        }),
                        other => Err(BuildError::NativeTransform {
                            step: "dev",
                            file: String::new(),
                            reason: format!("the native dev build gave {} chunks", other.len()),
                        }
                        .diagnostics()),
                    }
                }
            },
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
        // A patch that did not lower, or an asset that could not be read, is an error of the task too.
        let build = match build {
            Ok(_) if !errors.is_empty() => Err(dedup(errors)),
            build => build,
        };
        (NativeTask { build, updates, page_change: PageChange::None, warnings, react_compiler, transformed }, observer)
    }

    /// The warnings of Rolldown by the rules of `ferrobase build-native`, as `DevWeb` judges them (5d rule D35): the dev
    /// build shims each missing export, and the importer search (`crate::dev::exports`) finds the importers of each
    /// shim. A missing export that app code imports is an error, and then the other warnings of the run are not given;
    /// when only library code has them, they are warnings. A directive and a broken map are dropped; an unresolved
    /// import is an error.
    fn judge_warnings(&self, rolldown_warnings: Vec<BuildDiagnostic>, errors: &mut Vec<Diagnostic>, warnings: &mut Vec<Diagnostic>) {
        let app = self.app.as_path();
        let (shims, rolldown_warnings): (Vec<BuildDiagnostic>, Vec<BuildDiagnostic>) =
            rolldown_warnings.into_iter().partition(|w| w.kind().to_string() == "SHIMMED_EXPORT");
        let owners = lock(&self.entry).owners.clone();
        let explained = self.explain(&shims, &owners);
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
            return;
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
    }

    /// The importers of the missing exports that `shims` (Rolldown's `SHIMMED_EXPORT` warnings) name.
    fn explain(&self, shims: &[BuildDiagnostic], owners: &ClientOwners) -> exports::Explained {
        let shims: Vec<(String, String)> = shims.iter().filter_map(|shim| shim.exporter().zip(shim.binding())).collect();
        if shims.is_empty() {
            return exports::Explained::default();
        }
        let graph = EngineGraph { engine: &self.engine, resolved: &self.findings.resolved };
        exports::explain(&shims, &graph, &self.app, owners, owners.imports(), &mut lock(&self.exports))
    }

    /// Takes the asset modules that the plugin loaded in this task and keeps the bytes of each of their files
    /// ([`AssetRecord::take`]). A file that cannot be read is an error of the task.
    fn keep_assets(&self, errors: &mut Vec<Diagnostic>) {
        let loaded: Vec<(String, NativeAsset)> = std::mem::take(&mut *lock(&self.findings.assets));
        let reachable = self.reachable();
        let mut record = lock(&self.assets);
        // A module of the retry list that the entry no longer reaches is not read again.
        record.retry.retain(|(module, _)| reachable.contains(module));
        record.used.extend(loaded.iter().cloned());
        record.used.retain(|module, _| reachable.contains(module));
        record.take(loaded, errors);
    }

    /// The asset files of the modules that the entry still reaches in the graph (Review 9: an importer with no path from
    /// the entry stays in Rolldown's graph, and its asset is not in the bundle). The record drops the others: else it
    /// would keep the files of each asset that a task ever loaded (as the asset sink of `DevWeb`, 5d fact U8).
    fn live_assets(&self) -> BTreeMap<String, Arc<[u8]>> {
        let reachable = self.reachable();
        let mut record = lock(&self.assets);
        record.kept.retain(|module, _| reachable.contains(module));
        record.kept.values().flatten().cloned().collect()
    }

    /// The error of production for each module with a top-level `await` that an entry of the graph reaches, by its
    /// path relative to the app. A marked module that no entry reaches gives none. Its mark stays while Rolldown holds
    /// the module (Review 13, item 1): Rolldown does not parse it again when an import brings it back, so a mark that
    /// went with the import would never come back. A mark goes only with the module, or at a parse with no `await`.
    fn top_level_await_errors(&self) -> Vec<Diagnostic> {
        let marked = lock(&self.findings.top_level_await).clone();
        if marked.is_empty() {
            return Vec::new();
        }
        let held: BTreeSet<String> = self.engine.get_module_ids().iter().map(ToString::to_string).collect();
        lock(&self.findings.top_level_await).retain(|id, _| held.contains(id));
        let reachable = self.reachable();
        marked
            .iter()
            .filter(|(id, _)| reachable.contains(*id))
            .map(|(id, source)| {
                let path = id.split('?').next().unwrap_or(id);
                let file = crate::sources::display(&self.app, Path::new(path));
                let error = Diagnostic::new(
                    "invalid_tla_format",
                    format!(
                        "{file}: top-level await; the native bundle (also of `ferrobase build-native`) is a script and cannot wait at the top level of a module: move the await into an async function"
                    ),
                )
                .in_file(file);
                match first_top_level_await(path, source) {
                    Some((line, column)) => error.at(line, column),
                    None => error,
                }
            })
            .collect()
    }

    /// The id of each module that an entry of the graph reaches by its static and dynamic imports.
    fn reachable(&self) -> BTreeSet<String> {
        let mut todo: Vec<String> = self
            .engine
            .get_module_ids()
            .iter()
            .filter(|id| self.engine.get_module_info(id).is_some_and(|info| info.is_entry))
            .map(ToString::to_string)
            .collect();
        let mut seen = BTreeSet::new();
        while let Some(id) = todo.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Some(info) = self.engine.get_module_info(&id) {
                todo.extend(info.imported_ids.iter().chain(&info.dynamically_imported_ids).map(ToString::to_string));
            }
        }
        seen
    }
}

/// The assets that the entry of a native dev engine reaches ([`DevNative::asset_files`]).
#[derive(Debug, Clone, Default)]
pub struct UsedAssets {
    assets: Vec<NativeAsset>,
    platform: Option<Platform>,
}

impl UsedAssets {
    /// Whether a create, an edit or a delete of `path` can change the module of one of the assets: the rule of
    /// `with_asset_modules`, by names only (no file is read or checked).
    #[must_use]
    pub fn holds(&self, path: &Path) -> bool {
        self.platform.is_some_and(|platform| self.assets.iter().any(|asset| assets::is_file_of(asset, path, platform)))
    }
}

/// A copy of what decides whether each kept native style module is still current ([`DevNative::style_inputs`]).
#[derive(Debug, Clone, Default)]
pub struct StyleInputs(Vec<(PathBuf, crate::uniwind::StyleCheck)>);

impl StyleInputs {
    /// Whether a change of `path` can change a kept style module (plan nb-g40, R6): `path` is a stylesheet that Tailwind
    /// read for it, or a file below a base of its class scan. The session's own classes of a path know only the web
    /// stylesheet, which a session with no web page has not made. Names only: no file is read.
    #[must_use]
    pub fn covers(&self, path: &Path) -> bool {
        self.0.iter().any(|(_, check)| check.covers(path))
    }
}

/// What [`stale_style_entries`] found: for each CSS entry that it checked, whether its style module is still current.
/// [`DevNative::change_checked`] gives it to the task, so that the start of the task does not scan again.
#[derive(Debug, Clone, Default)]
pub struct StyleScan(Vec<(PathBuf, bool)>);

impl StyleScan {
    /// The CSS entries whose style module a build made now would not be the same.
    #[must_use]
    pub fn stale(&self) -> Vec<PathBuf> {
        self.0.iter().filter(|(_, current)| !current).map(|(entry, _)| entry.clone()).collect()
    }

    /// Whether the style module of `entry` was still current, when the scan checked it.
    fn current(&self, entry: &Path) -> Option<bool> {
        self.0.iter().find(|(checked, _)| checked == entry).map(|(_, current)| *current)
    }
}

/// For each CSS entry of `inputs`, whether a build made now would give the same style module (plan nb-g40, R6): each
/// stylesheet that it read has the same bytes, and a class scan of its sources gives the same candidates. It reads files
/// and scans the sources: call it off the async worker threads (`spawn_blocking`).
#[must_use]
pub fn stale_style_entries(inputs: &StyleInputs) -> StyleScan {
    StyleScan(inputs.0.iter().map(|(entry, check)| (entry.clone(), check.is_current())).collect())
}

/// The asset files of the engine, by asset module.
#[derive(Default)]
struct AssetRecord {
    /// The files of each asset module, by the path below `/assets/`.
    kept: BTreeMap<String, AssetFiles>,
    /// The asset modules with a file that could not be read: not in `kept`, and read again at the next build (an
    /// incremental build does not load a module that did not change).
    retry: Vec<(String, NativeAsset)>,
    /// The asset of each asset module that the entry reaches, by module id: a change of one of its files that is no
    /// module (a scale file) is an `Update` of its module (plan nb-g40, R12).
    used: BTreeMap<String, NativeAsset>,
}

impl AssetRecord {
    /// Reads the files of each asset module of `loaded` and of the retry list, and keeps them. A module with a file
    /// that cannot be read gives an error for each such file, is not kept, and goes to the retry list.
    fn take(&mut self, loaded: Vec<(String, NativeAsset)>, errors: &mut Vec<Diagnostic>) {
        let mut modules = std::mem::take(&mut self.retry);
        modules.retain(|(module, _)| !loaded.iter().any(|(again, _)| again == module));
        modules.extend(loaded);
        for (module, asset) in modules {
            let mut files = Vec::new();
            let mut failed = false;
            for (path, index) in asset.served_paths() {
                let Some(file) = asset.files.get(index) else { continue };
                match std::fs::read(file) {
                    Ok(bytes) => files.push((path, Arc::from(bytes))),
                    Err(source) => {
                        failed = true;
                        errors.extend(BuildError::Io { action: "read", path: file.clone(), source }.diagnostics());
                    }
                }
            }
            if failed {
                self.kept.remove(&module);
                self.retry.push((module, asset));
            } else {
                self.kept.insert(module, files);
            }
        }
    }
}

/// The update of the observer client: what a client would get. Its patch is not lowered, because no phone runs it.
fn observer_update(update: ClientHmrUpdate) -> ClientUpdate {
    let client = update.client_id;
    match update.update {
        HmrUpdate::Patch(patch) => ClientUpdate::Patch {
            client,
            patch: Patch {
                file: patch.filename,
                code: patch.code,
                map: None,
                map_file: None,
                seq: patch.seq,
                changed_ids: patch.changed_ids,
            },
        },
        HmrUpdate::FullReload { reason } => ClientUpdate::FullReload { client, reason },
        HmrUpdate::Noop => ClientUpdate::Noop { client },
    }
}

/// The update of one client, with the code of a patch lowered (and the statement that reports it as run). `Err`: the
/// client and the error of the lowering step. Each module id outside `app` gets its page name first (`crate::page_ids`).
fn client_update(
    update: ClientHmrUpdate,
    maps: bool,
    app: &Path,
    names: &crate::page_ids::PageNames,
) -> Result<ClientUpdate, (String, BuildError)> {
    let client = update.client_id;
    match update.update {
        HmrUpdate::Patch(mut patch) => {
            patch.code = crate::page_ids::page_module_ids(&patch.code, app, names);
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
                        changed_ids: patch.changed_ids.iter().map(|id| crate::page_ids::page_module_id(id, app, names)).collect(),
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

/// The place of the first top-level `await` of `source` (the text that Rolldown parsed for the file `path`), as
/// production's `invalid_tla_format` names it: the line from 1, and the column from 1 in UTF-16 units (Rolldown's
/// `get_primary_location`). The rules of Rolldown's scanner: an `await` expression, a `for await` and an `await using`
/// that no function and no class static block holds. `None` when the text does not parse or has no such `await`.
fn first_top_level_await(path: &str, source: &str) -> Option<(usize, usize)> {
    let source_type = crate::syntax::source_type(path)?.with_module(true);
    let allocator = oxc::allocator::Allocator::default();
    let parsed = oxc::parser::Parser::new(&allocator, source, source_type).parse();
    if !parsed.diagnostics.is_empty() {
        return None;
    }
    let mut first = FirstTopLevelAwait(None);
    oxc::ast_visit::Visit::visit_program(&mut first, &parsed.program);
    let prefix = source.get(..usize::try_from(first.0?).ok()?)?;
    let line_start = prefix.rfind('\n').map_or(0, |at| at + 1);
    let line = 1 + prefix[..line_start].matches('\n').count();
    Some((line, prefix[line_start..].encode_utf16().count() + 1))
}

/// The start of the first top-level `await` in the order of Rolldown's scanner (a walk of the tree).
struct FirstTopLevelAwait(Option<u32>);

impl FirstTopLevelAwait {
    fn found(&mut self, span: oxc::span::Span) {
        self.0.get_or_insert(span.start);
    }
}

impl<'a> oxc::ast_visit::Visit<'a> for FirstTopLevelAwait {
    // A function, an arrow function and a class static block have their own scope: an `await` in one is not at the
    // top level.
    fn visit_function(&mut self, _: &oxc::ast::ast::Function<'a>, _: oxc::semantic::ScopeFlags) {}

    fn visit_arrow_function_expression(&mut self, _: &oxc::ast::ast::ArrowFunctionExpression<'a>) {}

    fn visit_static_block(&mut self, _: &oxc::ast::ast::StaticBlock<'a>) {}

    fn visit_await_expression(&mut self, it: &oxc::ast::ast::AwaitExpression<'a>) {
        self.found(it.span);
        oxc::ast_visit::walk::walk_await_expression(self, it);
    }

    fn visit_for_of_statement(&mut self, it: &oxc::ast::ast::ForOfStatement<'a>) {
        if it.r#await {
            self.found(it.span);
        }
        oxc::ast_visit::walk::walk_for_of_statement(self, it);
    }

    fn visit_variable_declaration(&mut self, it: &oxc::ast::ast::VariableDeclaration<'a>) {
        if it.kind == oxc::ast::ast::VariableDeclarationKind::AwaitUsing {
            self.found(it.span);
        }
        oxc::ast_visit::walk::walk_variable_declaration(self, it);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The note after Task 12: the place of the first top-level `await`, by the rules of Rolldown's scanner.
    #[test]
    fn the_first_top_level_await_has_its_line_and_its_utf16_column() {
        let cases: &[(&str, Option<(usize, usize)>)] = &[
            ("const a = 1;\nexport const b = await a;\n", Some((2, 18))),
            ("async function f() { await 0 }\nconst g = async () => await 1;\nclass C { static { } }\nawait 2;\n", Some((4, 1))),
            ("const s = '\u{1F600}'; await 1;\n", Some((1, 17))),
            ("if (x) {\n  for await (const y of z) {}\n}\n", Some((2, 3))),
            ("{ await using r = s; }\n", Some((1, 3))),
            ("async function f() { await 0 }\n", None),
            ("const = ;", None),
        ];
        for (source, place) in cases {
            assert_eq!(first_top_level_await("/app/a.js", source), *place, "{source:?}");
        }
        // A TypeScript file is read as one.
        assert_eq!(first_top_level_await("/app/a.tsx", "const n: number = await f();\n"), Some((1, 19)));
    }

    fn asset(files: Vec<PathBuf>) -> NativeAsset {
        NativeAsset {
            dir: String::new(),
            name: "a".into(),
            kind: "png".into(),
            scales: vec![1.0, 2.0],
            shown: files.iter().map(|f| f.display().to_string()).collect(),
            source_dir: PathBuf::new(),
            files,
        }
    }

    /// Review 9, item 4: a module with a file that cannot be read is not recorded (no part of its files is served), and
    /// the next build reads it again, also when no task loads the module again.
    #[test]
    fn an_asset_module_with_a_file_that_cannot_be_read_is_read_again_at_the_next_build() {
        let dir = ferrobase_testlog::private_tempdir();
        let (one, two) = (dir.path().join("a.png"), dir.path().join("a@2x.png"));
        std::fs::write(&one, b"one").unwrap();
        let mut record = AssetRecord::default();
        let mut errors = Vec::new();
        record.take(vec![("m".into(), asset(vec![one.clone(), two.clone()]))], &mut errors);
        assert_eq!(errors.len(), 1, "{errors:#?}");
        assert!(!record.kept.contains_key("m"), "a module with a file that was not read is recorded");
        std::fs::write(&two, b"two").unwrap();
        let mut errors = Vec::new();
        record.take(Vec::new(), &mut errors);
        assert!(errors.is_empty(), "{errors:#?}");
        let files: Vec<&str> = record.kept.get("m").map_or_default(|files| files.iter().map(|(path, _)| path.as_str()).collect());
        assert_eq!(files, ["a.png", "a@2x.png"]);
    }
}
