//! The React Native bundle of a One app for iOS or Android: a second Rolldown build, with Metro's
//! resolve rules, One's native entry and prelude, one IIFE chunk and no code splitting.
//!
//! React Compiler runs first in the `transform` hook, on app and package source as the app wrote it
//! (`crate::react_compiler`; not on a module that the build reads as Flow), as in the web build. Then
//! SWC does what Rolldown does not: in the `transform` hook it replaces the `codegenNativeComponent`
//! call of a component spec with its static view config (always: React Native 0.88 on iOS has no
//! run-time path for most core components), then strips Flow types (from React Native's source, a
//! file with a `@flow` comment, and a script of `node_modules` whose Flow parse finds Flow types; a
//! plain script of `node_modules` instead loses its class fields with no value, as under Metro's Babel), then
//! runs the Reanimated worklets transform (only when the app has `react-native-worklets`; on app code and
//! on each package that ships worklets, not on React, React Native or a Flow spec), and in the final
//! chunk (`render_chunk`) it lowers async functions and generators, because Hermes has no async
//! generators, and block scoping, because Hermes gives a loop one binding for all its turns. The guards
//! of the web build stay: the read rule (`crate::sources`), and the refusal of server code
//! (`ferrobase:server`, a file under `packages/<p>/server/`, and a package's `server.*` until the old
//! hook path goes).
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use rolldown::{
    Bundler, BundlerOptions, BundlerTransformOptions, DevModeOptions, Either, ExperimentalOptions, InputItem, JsxOptions, ModuleType,
    OutputFormat, RawMinifyOptions, SourceMapType,
    plugin::{
        __inner::Pluginable, HookGenerateBundleArgs, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookNoopReturn, HookRenderChunkArgs,
        HookRenderChunkOutput, HookRenderChunkReturn, HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn, HookTransformArgs,
        HookTransformAstArgs, HookTransformAstReturn, HookTransformOutput, HookTransformOutputMap, HookTransformReturn, HookUsage, Plugin,
        PluginContext, PluginContextResolveOptions, SharedLoadPluginContext, SharedTransformPluginContext,
    },
};
use rolldown_common::{EcmaModuleAstUsage, ModuleInfo, NormalModule, Output, ResolvedId, TsConfig};
use rolldown_error::BuildDiagnostic;

use crate::absorbed::{AbsorbedAliases, Side};
use crate::assets::extension;
use crate::client_packages::{ByName, ClientOwners, ClientRefusal, check_client_packages};
use crate::depfix;
use crate::diagnostic::{Diagnostic, locate_specifier};
use crate::duplicates;
use crate::env::{BuildEnv, ClientTarget, DefinedNames, EnvMode, EnvReport, PublicEnv, client_defines, scan_env_uses};
use crate::error::{BuildError, Collected};
use crate::output::{Cancel, ReactCompiler};
use crate::package_imports::Judged;
use crate::packages_module::{FileRefusal, Step as PackagesStep};
use crate::react_compiler::{
    Build, CompileWatch, ReactCompilerReport, Setting, Step, VersionError, cache::Cache, off_report, package_version,
};
use crate::resolve::{MissingImports, Tsconfig, explain_unresolved, failed_import_reads, specifier_base};
use crate::routes::{EntryRefusal, scan_routes_with};
use crate::sources::{Refusal, check_read, check_script, display, is_hidden_without_extension, path_from};
use crate::uniwind::native_resolve::{NativeRule, ResolutionLog, UniwindResolutions, is_uniwind_request};
use crate::uniwind::{NativeStyles, StyleMode, Uniwind};
use crate::web::{
    NO_IMPORTER, SERVER_MODULE, app_name, imports_uniwind, is_dependency_missing_export, is_script, split_query, uniwind_entry,
};

pub(crate) mod assets;
pub mod dev;
pub(crate) mod dev_stubs;
pub(crate) mod entry;
pub(crate) mod exports_fallback;
pub(crate) mod hermes;
pub(crate) mod link_set;
pub(crate) mod maps;
pub(crate) mod one_members;
pub(crate) mod output;
pub(crate) mod precheck;
pub(crate) mod resolve;
pub(crate) mod swc;
pub(crate) mod update;
mod worklet_sites;

use crate::dev::preamble::FOOTER;
use crate::web::{Refused, Resolutions, import_chain};
use assets::{NativeAsset, is_native_asset_extension};
use dev_stubs::{HMR_CLIENT_STUB, NATIVE_PREAMBLE, NATIVE_PREAMBLE_RESOLVED, hmr_client_stub, is_hmr_client, native_preamble_module};
use entry::{ENTRY, ENTRY_RESOLVED, NativeEntry};
pub use hermes::{BYTECODE_VERSION, HERMES_COMMIT, HERMES_TAG, HermesCompiler, bytecode_version};
pub use link_set::{
    IosLinkSet, LinkCatalog, LinkUsage, LinkedSet, SdkManifest, app_ios_link_set, app_link_catalog, check_linked, compiled_link_set,
    is_dom_component,
};
use maps::Stepped;
pub use output::{
    Bytecode, KnownBytecode, NATIVE_FORMAT_VERSION, NativeManifest, NativeOutput, build_native, build_native_with_report,
    read_native_manifest, read_native_manifest_allowing,
};
use precheck::ScriptText;
pub use update::{
    UPDATE_CREATED_AT, UPDATE_FORMAT, UPDATE_LAUNCH_PATH, UpdateAsset, UpdateError, UpdateManifest, UpdateMetadata, asset_hash,
    check_update_fields, update_id, update_id_of, update_manifest, update_manifest_json,
};

/// One's native prelude (vxrn's `native-prelude.ts`, MIT), with `__PLATFORM__` in place of the platform, and
/// `__DEV_VALUE__` and `__NODE_ENV_VALUE__` in place of the values of `__DEV__` and `process.env.NODE_ENV`.
const PRELUDE: &str = include_str!("prelude.js");

/// The mode of a native build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeMode {
    /// `ferrobase build-native`: production values, block scoping lowered in `render_chunk`.
    Production,
    /// `ferrobase dev --native`: development values, the dev runtime of Rolldown, and no lowering in `render_chunk`
    /// (the dev engine lowers the chunk and each patch, `dev::lower`).
    Dev {
        /// Whether the build prepares React Fast Refresh.
        fast_refresh: bool,
    },
}

/// The prelude of a bundle for `platform` in `mode`. A production bundle has the values of vxrn's prelude
/// (`__DEV__` false, `NODE_ENV` `production`); a dev bundle has `true` and `development`, and after the prelude phase 1
/// of the native shell (`dev_stubs::SHELL_HEAD`, spec 9), then the marker of the module scope
/// (`swc::MODULE_SCOPE_MARKER`): the text for Hermes runs each statement after it in a function.
fn prelude(platform: Platform, mode: NativeMode) -> String {
    let (dev, node_env) = match mode {
        NativeMode::Production => ("false", "production"),
        NativeMode::Dev { .. } => ("true", "development"),
    };
    let prelude = PRELUDE.replace("__PLATFORM__", platform.as_str()).replace("__DEV_VALUE__", dev).replace("__NODE_ENV_VALUE__", node_env);
    match mode {
        NativeMode::Production => prelude,
        NativeMode::Dev { .. } => {
            // The first line is the notice; a dev bundle's notice names development values.
            let rest = prelude.strip_prefix(notice(NativeMode::Production)).unwrap_or(&prelude);
            format!("{}{rest}\n{}\n{}\n", notice(mode), dev_stubs::SHELL_HEAD, swc::MODULE_SCOPE_MARKER)
        }
    }
}

/// The first line of the prelude: vxrn's notice. The file's line says production values; a dev bundle's line says
/// development values (the ruling of 2026-12-11), and the production line stays as it is.
fn notice(mode: NativeMode) -> &'static str {
    match mode {
        NativeMode::Production => PRELUDE.lines().next().unwrap_or_default(),
        NativeMode::Dev { .. } => DEV_NOTICE,
    }
}

/// The notice line of a dev bundle.
const DEV_NOTICE: &str = "// Copied from vxrn 2.24.0 src/runtime/native-prelude.ts (MIT), development values.";

/// The platform of a native bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Platform {
    /// iOS.
    Ios,
    /// Android.
    Android,
}

impl Platform {
    /// The platform's name, as One and React Native write it: `ios` or `android`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Platform::Ios => "ios",
            Platform::Android => "android",
        }
    }
}

impl std::fmt::Display for Platform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for Platform {
    type Err = String;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        match name {
            "ios" => Ok(Platform::Ios),
            "android" => Ok(Platform::Android),
            other => Err(format!("unknown platform {other:?}; the platforms are ios and android")),
        }
    }
}

/// The fingerprint of a native build: the value of the binaries that the bundle is an update of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeFingerprint {
    /// This value (`build-native --fingerprint`). An iOS build refuses a value that is not the fingerprint of the app
    /// with the bundle's link set (`fingerprint_mismatch`).
    Given(String),
    /// The build computes the value after the bundle (`serve --native`): for iOS
    /// [`crate::update_fingerprint`] with the bundle's link set, so no `ios/one-link-set.json` is read; for Android
    /// [`crate::fingerprint`](fn@crate::fingerprint). Both with [`BYTECODE_VERSION`].
    OfApp,
}

/// What a native build gets.
#[derive(Debug, Clone)]
pub struct NativeOptions {
    /// The platform of the bundle.
    pub platform: Platform,
    /// Minify the bundle.
    pub minify: bool,
    /// The launch file: plain JavaScript (`bundle.js`) or Hermes bytecode (`bundle.hbc`).
    pub bytecode: Bytecode,
    /// A fingerprint of the app's native code, written to the manifest and part of the bundle id; none for a bundle
    /// that is no update.
    pub fingerprint: Option<NativeFingerprint>,
    /// The environment of the build (see [`crate::BuildOptions::env`]): only the names that start with
    /// `FERROBASE_PUBLIC_` reach the bundle.
    pub env: BuildEnv,
    /// Stops the build (see [`Cancel`]).
    pub cancel: Cancel,
    /// Whether the build runs React Compiler (see [`crate::BuildOptions::react_compiler`]).
    pub react_compiler: ReactCompiler,
    /// The directory of the React Compiler cache, or none (see [`crate::BuildOptions::cache`]). A native build does
    /// not read the entries of a web build; iOS and Android share them.
    pub cache: Option<PathBuf>,
    /// The React Compiler compiles that run now (see [`crate::BuildOptions::watch`]).
    pub watch: CompileWatch,
    /// Bytecode files of earlier builds. When the bundle id of this build is one of them, the build copies that file
    /// and runs no compiler. Empty: the build compiles.
    pub known_bytecode: Vec<KnownBytecode>,
    /// The schema version of the server that the bundle is made for (see [`crate::BuildOptions::schema_version`]): the
    /// global `__FERROBASE_SCHEMA_VERSION__` of the bundle, and a part of its bundle id. `None`: no define.
    pub schema_version: Option<String>,
}

/// The result of a native bundle.
#[derive(Debug)]
pub(crate) struct NativeBundle {
    /// The code of the one chunk: the prelude, then the modules, with block scoping lowered. (The warnings are in
    /// the `Collected` of the call.)
    pub code: String,
    /// The assets that code imports, sorted, each once.
    pub assets: Vec<NativeAsset>,
    /// uniwind's native style module of the app's CSS entry, when the app lists uniwind.
    pub styles: Option<String>,
    /// The requests that uniwind's resolver rules changed and kept (empty when the app does not list uniwind).
    pub uniwind_resolutions: UniwindResolutions,
    /// What React Compiler did in the bundle run whose output the build keeps.
    pub react_compiler: ReactCompilerReport,
    /// The iOS link set of the bundle ([`link_set`]): none for Android; empty when the app's One has no catalog.
    pub ios_link_set: Option<link_set::IosLinkSet>,
    /// The native modules of the packages of the set, sorted (ruling 14): the list of `native.json`.
    pub native_modules: Vec<String>,
}

/// Takes the value of a lock, also after a panic in another thread.
fn take<T: Default>(lock: &Mutex<T>) -> T {
    std::mem::take(&mut *lock.lock().unwrap_or_else(PoisonError::into_inner))
}

/// What the plugin of one bundle run (or of one dev engine) finds; the plugin and its caller share it.
#[derive(Debug, Default, Clone)]
struct Findings {
    /// The first error of a hook, by a key to sort them: refusals, unsupported imports, SWC errors.
    errors: Arc<Mutex<Vec<(String, BuildError)>>>,
    /// The imports of server code that were refused: `(importer as the app shows it, import as written, import chain)`.
    refused: Arc<Mutex<Vec<Refused>>>,
    /// One line for each import of app code that did not resolve.
    unresolved: Arc<Mutex<Vec<Diagnostic>>>,
    /// What app code uses of `process.env` and `import.meta.env`.
    env_report: Arc<Mutex<EnvReport>>,
    /// The assets that the build loaded (`assets::asset_module`), each with the id of its module.
    assets: Arc<Mutex<Vec<(String, NativeAsset)>>>,
    /// The modules for which the `transform` hook ran, relative to the app.
    transformed: Arc<Mutex<BTreeSet<String>>>,
    /// The id of each module that the `load` hook saw. The dev engine clears the load mark of each after a run
    /// (`dev::Core::settle`).
    loaded: Arc<Mutex<BTreeSet<String>>>,
    /// What each import resolved to: the import chain of a refused import of server code reads it, and in dev mode the
    /// importer search of a missing export (`dev::exports`).
    resolved: Arc<Mutex<Resolutions>>,
    /// In dev mode, the record of the failed imports of app code (plan nb-g40, R3), as the web build's
    /// (`web::PluginState::missing`).
    missing: Arc<Mutex<MissingImports>>,
    /// In dev mode, the id of each module whose last parse had a top-level `await` (Rolldown's flag of the module). The
    /// production IIFE refuses such a module, so the dev engine refuses a build whose graph reaches one (Review 11). The
    /// value is the text that Rolldown parsed, where the error finds the place of the first `await` as production does.
    top_level_await: Arc<Mutex<BTreeMap<String, String>>>,
    /// The one-copy backstop of the plugin (a clone shares its maps): `take_error` judges its files.
    one_copy: crate::sources::OneCopyRoots,
    /// The bare imports that resolved by Metro's fallback with no `exports` and that Metro warns for
    /// (`exports_fallback`): `(importer as the app shows it, import as written)`.
    fallbacks: Arc<Mutex<BTreeSet<(String, String)>>>,
}

impl Findings {
    /// One `exports_fallback` warning for each import of [`Findings::fallbacks`], sorted; the set is taken. The text
    /// has no path of the machine (oxc's error text has absolute paths, so it is not used).
    fn fallback_warnings(&self) -> Vec<Diagnostic> {
        take(&self.fallbacks)
            .into_iter()
            .map(|(importer, specifier)| {
                let package = crate::sources::package_name(&specifier).unwrap_or(&specifier);
                let message = format!(
                    "the `exports` of `{package}` give no file for `{specifier}`; the build resolved it without `exports` (the main fields), as Metro does"
                );
                Diagnostic::new("exports_fallback", message).in_file(importer)
            })
            .collect()
    }

    /// The first error that the plugin found, each list taken, in the order of a bundle run: a refused import of server
    /// code, then the first error of a hook, then the env rule, then the imports of app code that did not resolve.
    fn take_error(&self) -> Option<BuildError> {
        let mut refused = take(&self.refused);
        refused.sort();
        if let Some((importer, import, chain, hint)) = refused.into_iter().next() {
            return Some(BuildError::ServerCodeImported { importer, import, chain, hint });
        }
        let mut errors = take(&self.errors);
        errors.sort_by(|a, b| a.0.cmp(&b.0));
        if let Some((_, error)) = errors.into_iter().next() {
            return Some(error);
        }
        // The files of one-copy packages, judged when the build or the dev task has ended (an HMR stage runs no
        // `build_end`).
        if let Err(error) = self.one_copy.report() {
            return Some(error);
        }
        if let Some(error) = self.env_report.lock().unwrap_or_else(PoisonError::into_inner).error() {
            return Some(error);
        }
        let mut unresolved = take(&self.unresolved);
        if !unresolved.is_empty() {
            unresolved.sort_by(|a, b| (&a.file, a.line, a.column, &a.message).cmp(&(&b.file, b.line, b.column, &b.message)));
            unresolved.dedup();
            return Some(BuildError::Native(unresolved));
        }
        None
    }

    /// The assets that the run loaded, sorted, each once; the list is taken.
    fn take_assets(&self) -> Vec<NativeAsset> {
        let mut assets: Vec<NativeAsset> = take(&self.assets).into_iter().map(|(_, asset)| asset).collect();
        assets.sort_by(|a, b| (&a.dir, &a.name, &a.kind, &a.files).cmp(&(&b.dir, &b.name, &b.kind, &b.files)));
        assets.dedup();
        assets
    }
}

#[derive(Debug)]
struct NativePlugin {
    app: PathBuf,
    platform: Platform,
    minify: bool,
    mode: NativeMode,
    /// The modules for which the `transform` hook ran ([`Findings::transformed`]).
    transformed: Arc<Mutex<BTreeSet<String>>>,
    /// The modules that the `load` hook saw ([`Findings::loaded`]).
    loaded: Arc<Mutex<BTreeSet<String>>>,
    /// The assets that the build loaded (`assets::asset_module`), each with the id of its module.
    assets: Arc<Mutex<Vec<(String, NativeAsset)>>>,
    /// What each import resolved to ([`Findings::resolved`]).
    resolved: Arc<Mutex<Resolutions>>,
    /// In dev mode, what each failed import of app code would read ([`Findings::missing`]).
    missing: Arc<Mutex<MissingImports>>,
    /// In dev mode, the modules with a top-level `await` and their parsed text ([`Findings::top_level_await`]).
    top_level_await: Arc<Mutex<BTreeMap<String, String>>>,
    /// The app's server code by canonical path (`crate::server_module::ServerCode`).
    server_code: crate::server_module::ServerCode,
    /// The source of `virtual:one-entry-native` and the places of its route files. A full build of dev mode replaces it
    /// (`dev::DevNative::full_build`).
    entry_code: Arc<Mutex<NativeEntry>>,
    /// The app's tsconfig, for the read rule of an alias and the message of an import that does not resolve.
    tsconfig: Option<Tsconfig>,
    /// The modules that `transform` judged for a duplicate declaration on their loaded text (NB-2, R1).
    judged: Arc<duplicates::Judged>,
    /// The package entry of a tsconfig alias to a package directory (G47), when the app has a tsconfig.
    alias_entries: Option<crate::resolve::AliasEntries>,
    /// Metro's fallback of a bare import whose package's `exports` give no file (plan nb-nb5).
    exports_fallback: exports_fallback::ExportsFallback,
    /// The imports that took the fallback with a warning of Metro's ([`Findings::fallbacks`]).
    fallbacks: Arc<Mutex<BTreeSet<(String, String)>>>,
    /// The first error of a hook, by a key to sort them: refusals, unsupported imports, SWC errors.
    errors: Arc<Mutex<Vec<(String, BuildError)>>>,
    /// The imports of server code that were refused ([`Findings::refused`]).
    refused: Arc<Mutex<Vec<Refused>>>,
    /// One line for each import of app code that did not resolve.
    unresolved: Arc<Mutex<Vec<Diagnostic>>>,
    /// The names that the define list gives a value.
    defined: DefinedNames,
    /// What app code uses of `process.env` and `import.meta.env`.
    env_report: Arc<Mutex<EnvReport>>,
    /// The version of the app's `react-native-worklets`; with none, no module gets the worklets transform.
    worklets_version: Option<String>,
    /// The app's uniwind setup, when it lists uniwind.
    uniwind: Option<Uniwind>,
    /// The CSS files with `@import "uniwind"` that the build loaded (canonical).
    css_entries: Arc<Mutex<BTreeSet<PathBuf>>>,
    /// uniwind's native style module of each CSS entry, made once for the build.
    styles: Arc<Mutex<BTreeMap<PathBuf, NativeStyles>>>,
    /// The requests that uniwind's resolver rules changed and kept.
    resolutions: Arc<Mutex<ResolutionLog>>,
    /// The React Compiler step, when the setting is on.
    react_compiler: Option<Arc<Step>>,
    /// The package roots of the app, for the source test (`react_compiler::is_source`) that picks the modules that get
    /// the dev footer and the modules that keep their class fields (`untyped_fields`).
    sources: BTreeMap<PathBuf, String>,
    /// In dev mode with Fast Refresh: the `runtime.js` that the native preamble imports. `None`: no preamble, no footer.
    refresh_runtime: Option<PathBuf>,
    /// Whether the `transform` hook gives the map of its steps (dev mode with maps, stage 3).
    maps: bool,
    /// The analysis of One's iOS link set (`link_set`): iOS only, when the app's One has a catalog.
    link_scan: Option<Arc<link_set::LinkScan>>,
    /// The roots of the packages of which the build has one copy (the backstop of the one-copy rule).
    one_copy: crate::sources::OneCopyRoots,
    /// The npm packages that One absorbs and the app does not list, each with the entry file of One's copy.
    absorbed: AbsorbedAliases,
    /// The member check of the imports by npm name (spec 14.4.4): this build's own, as Rolldown gives only a warning.
    members: crate::package_imports::MemberCheck,
}

impl NativePlugin {
    /// Records that `specifier` of `importer` resolved to the module `id` (as the web plugin does), and in dev mode
    /// removes the record of its failure.
    fn record(&self, importer: &str, specifier: &str, id: &str) {
        self.resolved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(importer.to_string())
            .or_default()
            .insert(specifier.to_string(), id.to_string());
        self.forget_failure(importer, specifier);
    }

    /// In dev mode, records what the failed import `specifier` of `importer` (app code) would read (plan nb-g40, R2), as
    /// the web plugin does, and for an asset also each scale name that Metro's `resolveAsset` tries beside it.
    fn record_failure(&self, ctx: &PluginContext, importer: &str, specifier: &str) {
        if !matches!(self.mode, NativeMode::Dev { .. }) {
            return;
        }
        let resolver = ctx.resolver().clone_default_resolver();
        // The paths and the bounds in one form, the canonical one, as the web plugin does (R5).
        let file = crate::resolve::canonical_importer(importer);
        let owner = self.entry_code.lock().unwrap_or_else(PoisonError::into_inner).owners.dir_of(&file);
        let (mut paths, roots) =
            failed_import_reads(&self.app, self.tsconfig.as_ref(), &file, specifier, resolver.options(), owner.as_deref());
        // Only a base that the project-root check of `failed_import_reads` kept (it is the first of its paths).
        if asset_file_name(specifier).is_some()
            && let Some(base) = specifier_base(&file, specifier)
            && paths.contains(&base)
        {
            paths.extend(assets::scale_candidates(&base));
        }
        self.missing.lock().unwrap_or_else(PoisonError::into_inner).insert(importer, specifier, paths, roots);
    }

    /// The importer as the app shows it in a diagnostic, never absolute: `packages/<name>/…` for a file of a package
    /// outside the app, else as `sources::display` names a path (a library outside the app, as in a workspace whose
    /// `node_modules` is above the app, gets `node_modules/…` or a path from the app).
    fn shown_importer(&self, importer: &str) -> String {
        let named = self.entry_code.lock().unwrap_or_else(PoisonError::into_inner).owners.name_outside_app(Path::new(importer));
        named.unwrap_or_else(|| display(&self.app, Path::new(importer)))
    }

    /// Metro's fallback (plan nb-nb5, R2-R5): the file of the bare import `specifier` of `importer`, resolved from
    /// `origin` with no `exports` (or, for a missing subpath file, from a farther copy of the package), when the
    /// resolution from `origin` failed with `error`, an `exports` error of the package
    /// (`exports_fallback::ExportsFallback::resolve`). A specifier that a tsconfig alias matches keeps the
    /// alias's own rule (G47). The import gets an `exports_fallback` warning where Metro gives one. The caller judges the
    /// file as any result.
    fn exports_fallback_of(
        &self,
        importer: &str,
        origin: &str,
        specifier: &str,
        kind: rolldown_common::ImportKind,
        error: &rolldown_resolver::ResolveError,
    ) -> Option<ResolvedId> {
        if self.tsconfig.as_ref().is_some_and(|tsconfig| tsconfig.has_alias(specifier)) {
            return None;
        }
        let exports_fallback::Fallback { found, warns } = self.exports_fallback.resolve(Path::new(origin), specifier, kind, error)?;
        if warns {
            let shown = self.shown_importer(importer);
            self.fallbacks.lock().unwrap_or_else(PoisonError::into_inner).insert((shown, specifier.to_string()));
        }
        Some(ResolvedId::from(found))
    }

    /// In dev mode, records what the `ferrobase:packages/file/…` id `specifier` of `importer` would read in the package
    /// directory `dir` (canonical) when it did not resolve, as the web plugin does.
    fn record_file_failure(&self, ctx: &PluginContext, importer: &str, specifier: &str, dir: &Path, path: &str) {
        if matches!(self.mode, NativeMode::Dev { .. }) {
            let resolver = ctx.resolver().clone_default_resolver();
            let paths = crate::resolve::package_file_reads(dir, path, resolver.options());
            self.missing.lock().unwrap_or_else(PoisonError::into_inner).insert(importer, specifier, paths, []);
        }
    }

    /// In dev mode, the import `specifier` of `importer` resolved: a record of its failure goes.
    fn forget_failure(&self, importer: &str, specifier: &str) {
        if matches!(self.mode, NativeMode::Dev { .. }) {
            self.missing.lock().unwrap_or_else(PoisonError::into_inner).resolved(importer, specifier);
        }
    }

    /// Records `error` under `key` and gives the error for the hook to return.
    fn fail(&self, key: String, error: BuildError) -> anyhow::Error {
        let message = error.to_string();
        self.errors.lock().unwrap_or_else(PoisonError::into_inner).push((key, error));
        anyhow::anyhow!(message)
    }

    /// Refuses the import `specifier` of the module `importer`, which resolved to the server file `target` (`None`: the
    /// import names `ferrobase:server`).
    fn refuse(&self, importer: &str, specifier: &str, target: Option<&str>) -> anyhow::Error {
        self.refuse_as(display(&self.app, Path::new(importer)), Some(importer), specifier, target)
    }

    /// As `refuse`, for an importer that has a name already: the entry and the `load` hook (no module of the graph,
    /// `importer_id` `None`, no chain), a virtual module, or a file whose name the map gives.
    fn refuse_as(&self, importer: String, importer_id: Option<&str>, specifier: &str, target: Option<&str>) -> anyhow::Error {
        let chain = importer_id.map_or_else(Vec::new, |id| self.chain_to(id, specifier, target));
        let hint = crate::web::refused_hint(&self.server_code, target);
        let error = BuildError::ServerCodeImported {
            importer: importer.clone(),
            import: specifier.to_string(),
            chain: chain.clone(),
            hint: hint.clone(),
        };
        self.refused.lock().unwrap_or_else(PoisonError::into_inner).push((importer, specifier.to_string(), chain, hint));
        anyhow::anyhow!(error)
    }

    /// The import chain of a refused import of `importer`, as on the web (`OneEntryPlugin::chain_to`).
    fn chain_to(&self, importer: &str, specifier: &str, target: Option<&str>) -> Vec<String> {
        let ids = import_chain(&self.resolved.lock().unwrap_or_else(PoisonError::into_inner), ENTRY_RESOLVED, importer);
        let mut chain: Vec<String> = ids.iter().filter(|id| !id.starts_with('\0')).map(|id| self.module_name(id)).collect();
        chain.push(target.map_or_else(|| specifier.to_string(), |file| self.module_name(file)));
        chain
    }

    /// The name of the module `id` in an error: relative to the app, or `packages/<name>/<path>` for a file of a package
    /// that the app links from outside it.
    fn module_name(&self, id: &str) -> String {
        let file = Path::new(split_query(id).0);
        let named = self.entry_code.lock().unwrap_or_else(PoisonError::into_inner).owners.name_outside_app(file);
        named.unwrap_or_else(|| display(&self.app, file))
    }

    fn refused_file(&self, importer: &str, specifier: &str, refusal: Refusal) -> anyhow::Error {
        let import = if Path::new(specifier).is_absolute() { path_from(&self.app, Path::new(specifier)) } else { specifier.to_string() };
        let importer = display(&self.app, Path::new(importer));
        self.refused_file_as(importer, import, specifier, refusal)
    }

    /// As `refused_file`, for an importer that has a name already.
    fn refused_file_as(&self, importer: String, import: String, specifier: &str, refusal: Refusal) -> anyhow::Error {
        let key = format!("{importer}\0{specifier}");
        self.fail(key, BuildError::FileRefused { importer, import, path: refusal.path, reason: refusal.reason })
    }

    /// Spec 14.4.3, as on the web (`OneEntryPlugin::entry_step`): an import by the npm name of a package of the map, to
    /// the canonical entry file with the platform files of this platform. `None`: the map does not judge the import.
    async fn entry_step(&self, ctx: &PluginContext, importer: &str, specifier: &str) -> Option<HookResolveIdReturn> {
        let by_name = self.entry_code.lock().unwrap_or_else(PoisonError::into_inner).owners.by_name(importer, specifier)?;
        let ByName { label, query, judged, own } = by_name;
        let key = format!("{label}\0{specifier}");
        let (package, dir, targets) = match judged {
            Err(error) => return Some(Err(self.fail(key, error))),
            Ok(Judged::Absent) => {
                let error = BuildError::UnsupportedImport {
                    importer: label,
                    import: specifier.to_string(),
                    reason: crate::package_imports::ABSENT_OPTIONAL.to_string(),
                };
                return Some(Err(self.fail(key, error)));
            }
            Ok(Judged::Entry { package, dir, targets, .. }) => (package, dir, targets),
        };
        let platform_files = crate::package_imports::platform_files(&resolve::extensions(self.platform));
        let found = match crate::package_imports::resolve_entry(ctx, &dir, &targets, &platform_files).await {
            Ok(found) => found,
            Err(error) => return Some(Err(error)),
        };
        let Some((resolved, canonical)) = found else {
            return Some(Err(self.fail(key, crate::package_imports::entry_missing(&label, specifier, &package))));
        };
        let file = canonical.to_string_lossy().into_owned();
        if self.is_server_file(&file) {
            return Some(Err(self.refuse_as(label, Some(importer), specifier, Some(&file))));
        }
        if let Err(refusal) = crate::sources::check_package_file(&self.app, &dir, &canonical) {
            return Some(Err(self.refused_file_as(label, specifier.to_string(), specifier, refusal)));
        }
        if !own && let Err(error) = self.members.check(importer, specifier, &label, &package, &canonical, &dir) {
            return Some(Err(self.fail(key, error)));
        }
        let ext = crate::assets::extension(&file);
        let url = query == "url" && (ext == "css" || crate::assets::is_asset_extension(&ext));
        if !query.is_empty() && !url {
            let reason =
                format!("the ?{query} form is not supported on the entry of a package; ?url gives the URL of a CSS file or an asset");
            let error = BuildError::UnsupportedImport { importer: label, import: specifier.to_string(), reason };
            return Some(Err(self.fail(key, error)));
        }
        let id = if url { format!("{file}?url") } else { file };
        self.record(importer, specifier, &id);
        Some(Ok(Some(crate::web::with_facts(&resolved, id))))
    }

    fn is_server_file(&self, id: &str) -> bool {
        let (file, _) = split_query(id);
        let canonical = Path::new(file).canonicalize().unwrap_or_else(|_| PathBuf::from(file));
        self.server_code.contains(&canonical)
    }

    /// The module id of the route file `file` that the entry imports: the server-code guard first, then the rule of
    /// place of the file's kind (`RouteMounts::check`).
    fn entry_target(&self, file: &str) -> Result<String, anyhow::Error> {
        let checked =
            self.entry_code.lock().unwrap_or_else(PoisonError::into_inner).mounts.check(&self.app, file, |id| self.is_server_file(id));
        checked.map_err(|refusal| match refusal {
            EntryRefusal::Server => self.refuse_as(ENTRY.to_string(), None, file, None),
            EntryRefusal::Outside(reason) => {
                let import = file.to_string();
                let error = BuildError::FileRefused { importer: ENTRY.to_string(), import: import.clone(), path: import, reason };
                self.fail(format!("{ENTRY}\0{file}"), error)
            }
        })
    }

    /// The module of the CSS file `file`: uniwind's native style module when the file has `@import "uniwind"` and the
    /// app lists uniwind, else empty. Each file with the import is recorded: the CSS entry rule of the web build
    /// (`web::uniwind_entry`) is checked after the bundle. One build makes the style module once, also when the bundle
    /// runs a second time with shimmed exports.
    ///
    /// In dev mode, the module is uniwind's module of Metro's dev mode, and each input of the module (the CSS entry,
    /// each file that Tailwind read, each directory of the class scan) is a watch path of the module: a batch that
    /// names one of them, or a file below one of them, makes the module again in the same task (5d fact R12). One task
    /// makes the module once: the engine empties `styles` at the start of each task (`dev::Core::begin`).
    async fn css_module(&self, ctx: &SharedLoadPluginContext, file: &Path) -> Result<String, anyhow::Error> {
        let file = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());
        if !imports_uniwind(&file) {
            return Ok(String::new());
        }
        self.css_entries.lock().unwrap_or_else(PoisonError::into_inner).insert(file.clone());
        let Some(uniwind) = &self.uniwind else { return Ok(String::new()) };
        let dev = matches!(self.mode, NativeMode::Dev { .. });
        let style_mode = match self.mode {
            NativeMode::Production => StyleMode::Production,
            NativeMode::Dev { fast_refresh } => StyleMode::Dev { hot: fast_refresh },
        };
        let watch = |styles: &NativeStyles| {
            if dev {
                for input in &styles.inputs {
                    ctx.add_watch_file(&input.to_string_lossy());
                }
            }
        };
        if let Some(styles) = self.styles.lock().unwrap_or_else(PoisonError::into_inner).get(&file) {
            watch(styles);
            return Ok(styles.module.clone());
        }
        let styles = uniwind
            .native_module(&self.app, &file, self.platform, style_mode)
            .await
            .map_err(|error| self.fail(display(&self.app, &file), error))?;
        watch(&styles);
        let module = styles.module.clone();
        self.styles.lock().unwrap_or_else(PoisonError::into_inner).insert(file, styles);
        Ok(module)
    }

    /// The ids of `ferrobase:packages` (`crate::packages_module`), as on the web: `None` when the import is no concern of
    /// that module family.
    async fn packages_step(&self, ctx: &PluginContext, importer: &str, args: &HookResolveIdArgs<'_>) -> Option<HookResolveIdReturn> {
        let step = self.entry_code.lock().unwrap_or_else(PoisonError::into_inner).package_ids.step(importer, args.specifier)?;
        let name = crate::packages_module::importer_name(importer);
        Some(match step {
            PackagesStep::Id(id) => {
                // As on the web: the edge keeps the import chain of a package file that the module family loads.
                self.record(importer, args.specifier, &id);
                Ok(Some(HookResolveIdOutput::from_id(id)))
            }
            // No plugin resolves it, so Rolldown reports an unresolved import.
            PackagesStep::Unknown => Ok(None),
            PackagesStep::Refused(reason) => {
                let error = BuildError::UnsupportedImport { importer: name.clone(), import: args.specifier.to_string(), reason };
                Err(self.fail(format!("{name}\0{}", args.specifier), error))
            }
            PackagesStep::File(request) => self.package_file(ctx, importer, args.specifier, &request).await,
        })
    }

    /// Ruling 10, as on the web: the file of a `ferrobase:packages/file/…` id, resolved from the canonical package
    /// directory with the platform files of the build, then the server-code guard, then `PackageIds::check`.
    async fn package_file(
        &self,
        ctx: &PluginContext,
        importer: &str,
        specifier: &str,
        request: &crate::packages_module::FileRequest,
    ) -> HookResolveIdReturn {
        let name = crate::packages_module::importer_name(importer);
        let key = format!("{name}\0{specifier}");
        let Ok(dir) = request.dir.canonicalize() else {
            return Err(self.fail(key, crate::packages_module::missing(&self.app, request)));
        };
        let origin = dir.join("package.json").display().to_string();
        let options =
            PluginContextResolveOptions { import_kind: rolldown_common::ImportKind::Import, skip_self: true, ..Default::default() };
        let Ok(resolved) = ctx.resolve(&format!("./{}", request.path), Some(&origin), Some(options)).await? else {
            self.record_file_failure(ctx, importer, specifier, &dir, &request.path);
            return Err(self.fail(key, crate::packages_module::missing(&self.app, request)));
        };
        self.forget_failure(importer, specifier);
        if self.is_server_file(resolved.id.as_str()) {
            return Err(self.refuse_as(name, Some(importer), specifier, Some(resolved.id.as_str())));
        }
        let checked = {
            let entry = self.entry_code.lock().unwrap_or_else(PoisonError::into_inner);
            entry.package_ids.check(&self.app, &entry.owners, request, resolved.id.as_str())
        };
        match checked {
            Ok(canonical) => {
                let id = canonical.to_string_lossy().into_owned();
                self.record(importer, specifier, &id);
                Ok(Some(HookResolveIdOutput::from_id(id)))
            }
            Err(FileRefusal::Cross(error)) => Err(self.fail(key, error)),
            Err(FileRefusal::File(refusal)) => Err(self.refused_file_as(name, specifier.to_string(), specifier, refusal)),
        }
    }

    /// Whether `id` is app code: a file of the app, or a file of a package (also a link to a place outside the app, or
    /// the companion of a Rust package).
    fn is_client_code(&self, id: &str) -> bool {
        self.entry_code.lock().unwrap_or_else(PoisonError::into_inner).owners.is_client_code(id)
    }

    /// The read rule for a resolved import: ruling 7 for an importer that is a file of a package (the read rule of its
    /// own files, and `ClientOwners::may_read`), else a script by `check_script`, any other file by `check_read`.
    fn check_target(&self, importer: &str, specifier: &str, id: &str) -> Result<(), anyhow::Error> {
        let judged = self.entry_code.lock().unwrap_or_else(PoisonError::into_inner).owners.judge(importer, specifier, id);
        match judged {
            Ok(Some(_)) => return Ok(()),
            Ok(None) => {}
            Err(ClientRefusal::File(refusal)) => {
                let named = self.entry_code.lock().unwrap_or_else(PoisonError::into_inner).owners.name_outside_app(Path::new(importer));
                let name = named.unwrap_or_else(|| display(&self.app, Path::new(importer)));
                let import =
                    if Path::new(specifier).is_absolute() { path_from(&self.app, Path::new(specifier)) } else { specifier.to_string() };
                return Err(self.refused_file_as(name, import, specifier, refusal));
            }
            Err(ClientRefusal::Cross { key, error }) => return Err(self.fail(key, error)),
        }
        let (importer_file, _) = split_query(importer);
        let (file, _) = split_query(id);
        let specifier_path = split_query(specifier).0;
        let checked = if is_script(id) {
            let by_alias = self.tsconfig.as_ref().is_some_and(|t| t.has_alias(specifier));
            check_script(&self.app, Path::new(importer_file), specifier_path, by_alias, Path::new(file))
        } else {
            check_read(&self.app, Path::new(importer_file), specifier_path, Path::new(file))
        };
        checked.map(|_| ()).map_err(|refusal| self.refused_file(importer, specifier, refusal))
    }

    /// G47: the bare specifier and the resolution (from `origin`) of the `exports` file of a tsconfig alias to a package
    /// directory (`resolve::AliasEntries`), when it is not the file `resolved` that the alias gave. `None` keeps
    /// `resolved`.
    async fn alias_entry(
        &self,
        ctx: &PluginContext,
        importer: &str,
        origin: &str,
        args: &HookResolveIdArgs<'_>,
        resolved: &ResolvedId,
    ) -> Result<Option<(String, ResolvedId)>, anyhow::Error> {
        let (Some(entries), Some(tsconfig)) = (&self.alias_entries, &self.tsconfig) else { return Ok(None) };
        if importer.starts_with('\0') || resolved.id.starts_with('\0') {
            return Ok(None);
        }
        let key = || format!("{}\0{}", display(&self.app, Path::new(importer)), args.specifier);
        let (bare, file) = match entries.package_entry(tsconfig, Path::new(origin), importer, args.specifier, args.kind) {
            Ok(Some(found)) => found,
            Ok(None) => return Ok(None),
            Err(error) => return Err(self.fail(key(), error)),
        };
        if Path::new(resolved.id.as_str()).canonicalize().is_ok_and(|current| current == file) {
            return Ok(None);
        }
        let options = PluginContextResolveOptions { import_kind: args.kind, skip_self: true, ..Default::default() };
        let Ok(entry) = ctx.resolve(&file.to_string_lossy(), Some(origin), Some(options)).await? else {
            let reason = format!("the package entry {bare} of the tsconfig alias does not resolve");
            let error = BuildError::UnsupportedImport {
                importer: display(&self.app, Path::new(importer)),
                import: args.specifier.to_string(),
                reason,
            };
            return Err(self.fail(key(), error));
        };
        Ok(Some((bare, entry)))
    }

    /// uniwind's resolver rules (`uniwind::native_resolve`) for the request of `args`, which resolved to `resolved`:
    /// the resolution of uniwind's component module when the rules redirect the request, else `None`. With no uniwind,
    /// nothing changes. Each redirected and each kept request is recorded.
    async fn uniwind_rule(
        &self,
        ctx: &PluginContext,
        importer: &str,
        args: &HookResolveIdArgs<'_>,
        resolved: &ResolvedId,
    ) -> Result<Option<HookResolveIdOutput>, anyhow::Error> {
        let Some(uniwind) = &self.uniwind else { return Ok(None) };
        let id = resolved.id.as_str();
        // Only a source file (resolvers.ts 86): not an asset, an empty module, an external or a virtual module.
        let source_file = !resolved.external.is_external() && !id.starts_with('\0') && !is_native_asset_extension(&extension(id));
        if importer.starts_with('\0') || !source_file {
            return Ok(None);
        }
        let line = |file: &str| {
            format!("{} {} -> {}", display(&self.app, Path::new(importer)), args.specifier, display(&self.app, Path::new(file)))
        };
        let target = match uniwind.native_rule(importer, args.specifier, id) {
            NativeRule::Pass => return Ok(None),
            NativeRule::Keep => {
                self.resolutions.lock().unwrap_or_else(PoisonError::into_inner).kept.insert(line(id));
                return Ok(None);
            }
            NativeRule::Redirect(target) => target,
        };
        // The target is a `uniwind` request: it resolves from the app (metro.ts 57-62).
        let origin = Uniwind::request_origin(&self.app).display().to_string();
        let options = PluginContextResolveOptions { import_kind: args.kind, skip_self: true, ..Default::default() };
        // Metro's uniwind wrapper calls Metro's resolver, which falls back on an `exports` miss (R5c of plan nb-nb5).
        let redirected = match ctx.resolve(&target, Some(&origin), Some(options)).await? {
            Err(error) => self.exports_fallback_of(importer, &origin, &target, args.kind, &error).ok_or(error),
            resolved => resolved,
        };
        match redirected {
            Ok(redirected) => {
                self.check_target(&origin, &target, redirected.id.as_str())?;
                self.resolutions.lock().unwrap_or_else(PoisonError::into_inner).redirected.insert(line(redirected.id.as_str()));
                Ok(Some(HookResolveIdOutput::from_resolved_id(redirected)))
            }
            Err(error) => {
                let importer = display(&self.app, Path::new(importer));
                let reason = format!(
                    "{importer} imports {}, which uniwind's resolver replaces with {target}, and {target} does not resolve ({error}); reinstall uniwind",
                    args.specifier
                );
                Err(self.fail(format!("{importer}\0{}", args.specifier), BuildError::Uniwind { reason }))
            }
        }
    }

    /// The resolution of the import of `args`, a package that One absorbs, to `target`, the entry file of One's copy.
    /// The build chose the file, so the request resolves from the app's `package.json` and every rule judges the import
    /// as written from there (R6). A target that does not resolve fails the build: no fall back to the npm copy.
    async fn absorbed_target(
        &self,
        ctx: &PluginContext,
        importer: &str,
        args: &HookResolveIdArgs<'_>,
        target: &Path,
    ) -> HookResolveIdReturn {
        let origin = self.app.join("package.json").display().to_string();
        let options = PluginContextResolveOptions { import_kind: args.kind, skip_self: true, ..Default::default() };
        match ctx.resolve(&target.display().to_string(), Some(&origin), Some(options)).await? {
            Ok(resolved) => {
                // As the web hook: the dev graph gets the edge before the checks. An edge to a refused target only
                // causes a rebuild when that file changes.
                self.record(importer, args.specifier, resolved.id.as_str());
                if self.is_server_file(resolved.id.as_str()) {
                    return Err(self.refuse(importer, args.specifier, Some(resolved.id.as_str())));
                }
                self.check_target(&origin, args.specifier, resolved.id.as_str())?;
                if let Err(error) = self.one_copy.check(&self.app, importer, &origin, args.specifier, resolved.id.as_str()) {
                    return Err(self.fail(format!("{}\0{}", display(&self.app, Path::new(importer)), args.specifier), error));
                }
                Ok(Some(HookResolveIdOutput::from_resolved_id(resolved)))
            }
            Err(error) => {
                let shown = display(&self.app, Path::new(importer));
                let reason = format!("One absorbs this package and its copy {} does not resolve ({error})", path_from(&self.app, target));
                let key = format!("{shown}\0{}", args.specifier);
                Err(self.fail(key, BuildError::UnsupportedImport { importer: shown, import: args.specifier.to_string(), reason }))
            }
        }
    }
}

impl Plugin for NativePlugin {
    fn name(&self) -> Cow<'static, str> {
        "ferrobase:one-entry-native".into()
    }

    /// A dev session's build sees each package as it is now (`resolve::AliasEntries::clear_cache`): a full build. The
    /// files of the one-copy backstop start empty at each scan (Rolldown runs `build_start` for a partial scan too), so
    /// that it holds no file of a package as it was before a change. Its roots live on (`OneCopyRoots::clear_roots`).
    async fn build_start(&self, _ctx: &PluginContext, _args: &rolldown::plugin::HookBuildStartArgs<'_>) -> HookNoopReturn {
        if let Some(entries) = &self.alias_entries {
            entries.clear_cache();
        }
        self.exports_fallback.clear_cache();
        self.one_copy.clear_files();
        Ok(())
    }

    /// As `build_start`, for each task of a dev session after a change (an HMR task runs no `build_start`).
    async fn watch_change(&self, _ctx: &PluginContext, _path: &str, _event: rolldown_common::WatcherChangeKind) -> HookNoopReturn {
        if let Some(entries) = &self.alias_entries {
            entries.clear_cache();
        }
        self.exports_fallback.clear_cache();
        Ok(())
    }

    /// The entry; the route files that it imports, by their path relative to the app; the refusal of
    /// server code; and the read rule for every real file.
    async fn resolve_id(&self, ctx: &PluginContext, args: &HookResolveIdArgs<'_>) -> HookResolveIdReturn {
        if args.specifier == ENTRY {
            return Ok(Some(HookResolveIdOutput::from_id(ENTRY_RESOLVED)));
        }
        if args.specifier == NATIVE_PREAMBLE && self.refresh_runtime.is_some() {
            return Ok(Some(HookResolveIdOutput::from_id(NATIVE_PREAMBLE_RESOLVED)));
        }
        if args.specifier == dev_stubs::SHELL_ID && matches!(self.mode, NativeMode::Dev { .. }) {
            return Ok(Some(HookResolveIdOutput::from_id(dev_stubs::SHELL_RESOLVED)));
        }
        let Some(importer) = args.importer else { return Ok(None) };
        if importer == ENTRY_RESOLVED {
            if let Some(file) = crate::routes::entry_route_file(args.specifier) {
                // As on the web: the guard of server code, then the rule of place of the file; the edge makes the entry
                // the first root of an import chain.
                let id = self.entry_target(file)?;
                self.record(importer, args.specifier, &id);
                return Ok(Some(HookResolveIdOutput::from_id(id)));
            }
            return Ok(None);
        }
        // `ferrobase:packages`, its help modules and the files that they import; also each import of those two virtual
        // modules, which the module family judges before the rule of a virtual importer below.
        if let Some(answer) = self.packages_step(ctx, importer, args).await {
            return answer;
        }
        if args.specifier == SERVER_MODULE {
            return Err(self.refuse(importer, args.specifier, None));
        }
        // No import skips the read rule because its importer is virtual (see `crate::sources::virtual_importer`). The
        // dev shell and the native preamble are not app text: the build writes them and fixes their imports.
        let own_dev_module = importer == dev_stubs::SHELL_RESOLVED || importer == NATIVE_PREAMBLE_RESOLVED;
        if let Some(label) = crate::sources::virtual_importer(importer).filter(|_| !own_dev_module) {
            let error = BuildError::UnsupportedImport {
                importer: label.to_string(),
                import: args.specifier.to_string(),
                reason: crate::sources::VIRTUAL_IMPORTER_REASON.to_string(),
            };
            return Err(self.fail(format!("{label}\0{}", args.specifier), error));
        }
        // Spec 14.4: an import by the npm name of a package of the map, before `node_modules` (ruling 6).
        if let Some(answer) = self.entry_step(ctx, importer, args.specifier).await {
            return answer;
        }
        if is_one_scale_import(args.specifier) {
            let file = display(&self.app, Path::new(split_query(importer).0));
            let reason = format!(
                "imports {}, one scale of an asset; import the name without @<scale>x, and React Native picks the scale (Metro does not resolve this import either)",
                args.specifier
            );
            return Err(self.fail(format!("{file}\0{}", args.specifier), BuildError::NativeAsset { file, reason }));
        }
        // One's Metro resolver sends an absorbed name that the app does not list to One's own copy, for every importer
        // (`buildOneMetroResolverOverrides.ts:72-75`); One's autolinking leaves the npm package's native code out.
        if let Some(target) = self.absorbed.target(args.specifier) {
            return self.absorbed_target(ctx, importer, args, target).await;
        }
        // uniwind's Metro wrapper resolves each `uniwind` request from the app (`uniwind::native_resolve`).
        let uniwind_pinned = self.uniwind.is_some() && is_uniwind_request(args.specifier);
        // One copy of React, the client and TanStack DB: a file outside the app or of a client package gets the app's
        // (`sources::one_copy_origin`).
        let pinned_origin = if uniwind_pinned {
            Some(Uniwind::request_origin(&self.app).display().to_string())
        } else {
            let package_file = self.entry_code.lock().unwrap_or_else(PoisonError::into_inner).owners.owns(importer);
            crate::sources::one_copy_origin(&self.app, importer, args.specifier, package_file)
        };
        let pinned = pinned_origin.is_some();
        let origin = pinned_origin.as_deref().unwrap_or(importer);
        let options = PluginContextResolveOptions { import_kind: args.kind, skip_self: true, ..Default::default() };
        let resolution = match ctx.resolve(args.specifier, Some(origin), Some(options)).await? {
            // As Metro: an asset with no plain file resolves to its first scaled file.
            Err(error) => match scaled_asset(origin, args.specifier) {
                Some(found) => {
                    self.check_target(origin, args.specifier, &found)?;
                    self.record(importer, args.specifier, &found);
                    return Ok(Some(HookResolveIdOutput::from_id(found)));
                }
                None => Err(error),
            },
            resolved => resolved,
        };
        // Ruling 8: a file of a package that is a link to a place outside the app has no `node_modules` above it, so its
        // bare imports resolve from the app, as they do for a file of the app. The plugin then gives the result itself,
        // because Rolldown would resolve the import from the importer again and fail.
        let mut from_app = false;
        let app_origin = self.app.join("package.json").display().to_string();
        // The first attempt's error, when the retry from the app failed too: the fallback below judges both.
        let mut first_error = None;
        let resolution = match resolution {
            Err(error)
                if self.is_client_code(importer)
                    && !Path::new(importer).starts_with(&self.app)
                    && crate::sources::package_name(args.specifier).is_some() =>
            {
                let options = PluginContextResolveOptions { import_kind: args.kind, skip_self: true, ..Default::default() };
                let retried = ctx.resolve(args.specifier, Some(&app_origin), Some(options)).await?;
                from_app = retried.is_ok();
                if retried.is_err() {
                    first_error = Some(error);
                }
                retried
            }
            resolution => resolution,
        };
        // Metro's fallback (plan nb-nb5, R2): only on the final error, so that each import that resolves today keeps its
        // file. The first attempt's origin and error first, then the retry's. The plugin gives the result itself, because
        // Rolldown would resolve the request again with `exports` and fail.
        let mut fell_back = false;
        let resolution = match resolution {
            Err(error) => {
                let attempts = match &first_error {
                    Some(first) => vec![(origin, first, false), (app_origin.as_str(), &error, true)],
                    None => vec![(origin, &error, false)],
                };
                let found = attempts.into_iter().find_map(|(from, error, by_app)| {
                    self.exports_fallback_of(importer, from, args.specifier, args.kind, error).map(|found| (found, by_app))
                });
                match found {
                    Some((found, by_app)) => {
                        fell_back = true;
                        from_app = by_app;
                        Ok(found)
                    }
                    None => Err(error),
                }
            }
            resolution => resolution,
        };
        match resolution {
            Ok(resolved) if self.is_server_file(resolved.id.as_str()) => {
                Err(self.refuse(importer, args.specifier, Some(resolved.id.as_str())))
            }
            // Spec 8: in dev mode no client speaks Metro's protocol, so React Native's HMR client is a stub.
            Ok(resolved) if matches!(self.mode, NativeMode::Dev { .. }) && is_hmr_client(Path::new(resolved.id.as_str())) => {
                self.record(importer, args.specifier, HMR_CLIENT_STUB);
                Ok(Some(HookResolveIdOutput::from_id(HMR_CLIENT_STUB)))
            }
            Ok(resolved) => {
                // An import that One's member rewrite wrote is the build's, not the app's.
                let rewrite = self.link_scan.as_ref().is_some_and(|scan| scan.is_rewrite_import(args.specifier));
                let copy_origin = if from_app { app_origin.as_str() } else { origin };
                // G47: an alias to a package directory takes the package's `exports` file, which the steps below judge as
                // the alias's result (the read rule with the alias as written, the backstop by the bare specifier).
                let entry = if rewrite { None } else { self.alias_entry(ctx, importer, copy_origin, args, &resolved).await? };
                let (resolved, copy_specifier, own_entry) = match entry {
                    Some((bare, entry)) => {
                        if self.is_server_file(entry.id.as_str()) {
                            return Err(self.refuse(importer, args.specifier, Some(entry.id.as_str())));
                        }
                        (entry, bare, true)
                    }
                    None => (resolved, args.specifier.to_string(), false),
                };
                if !importer.starts_with('\0') && !resolved.id.starts_with('\0') && !rewrite {
                    self.check_target(origin, args.specifier, resolved.id.as_str())?;
                }
                if let Err(error) = self.one_copy.check(&self.app, importer, copy_origin, &copy_specifier, resolved.id.as_str()) {
                    return Err(self.fail(format!("{}\0{}", display(&self.app, Path::new(importer)), args.specifier), error));
                }
                if let Some(redirected) = self.uniwind_rule(ctx, importer, args, &resolved).await? {
                    self.record(importer, args.specifier, &redirected.id);
                    return Ok(Some(redirected));
                }
                self.record(importer, args.specifier, resolved.id.as_str());
                // Rolldown would resolve the request again from the importer, not from the app (nor the alias's entry, nor
                // with no `exports`).
                Ok((pinned || from_app || own_entry || fell_back).then(|| HookResolveIdOutput::from_resolved_id(resolved)))
            }
            Err(error) if uniwind_pinned && !self.is_client_code(importer) => Err(self.fail(
                format!("{}\0{}", display(&self.app, Path::new(importer)), args.specifier),
                BuildError::Uniwind {
                    reason: format!(
                        "{} imports {}, which does not resolve from the app's uniwind package ({error})",
                        display(&self.app, Path::new(importer)),
                        args.specifier
                    ),
                },
            )),
            // A library's own unresolved import stays Rolldown's to report.
            Err(_) if !self.is_client_code(importer) => Ok(None),
            Err(_) => {
                // When the `exports` fallback failed too, this records only the reads of the resolver with `exports`
                // (R5d of plan nb-nb5): oxc gives no list of the fallback's reads, so a main file of the package that
                // appears later starts no rebuild. A restart of the dev session takes it.
                self.record_failure(ctx, importer, args.specifier);
                let message = explain_unresolved(&self.app, self.tsconfig.as_ref(), Path::new(importer), args.specifier);
                let file = self.shown_importer(importer);
                let mut found = Diagnostic::new("unresolved_import", message.clone()).in_file(file.clone());
                if let Some((line, column)) =
                    std::fs::read_to_string(importer).ok().and_then(|source| locate_specifier(&source, args.specifier))
                {
                    found = found.at(line, column);
                }
                self.unresolved.lock().unwrap_or_else(PoisonError::into_inner).push(found);
                Err(anyhow::anyhow!("{file}: {message}"))
            }
        }
    }

    async fn load(&self, ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
        self.loaded.lock().unwrap_or_else(PoisonError::into_inner).insert(args.id.to_string());
        if args.id == ENTRY_RESOLVED {
            let code = self.entry_code.lock().unwrap_or_else(PoisonError::into_inner).code.clone();
            return Ok(Some(HookLoadOutput { code: code.into(), ..Default::default() }));
        }
        if args.id == HMR_CLIENT_STUB {
            return Ok(Some(HookLoadOutput { code: hmr_client_stub().into(), ..Default::default() }));
        }
        if args.id == dev_stubs::SHELL_RESOLVED && matches!(self.mode, NativeMode::Dev { .. }) {
            return Ok(Some(HookLoadOutput { code: dev_stubs::SHELL.into(), ..Default::default() }));
        }
        if args.id == NATIVE_PREAMBLE_RESOLVED
            && let Some(runtime) = &self.refresh_runtime
        {
            return Ok(Some(HookLoadOutput { code: native_preamble_module(runtime).into(), ..Default::default() }));
        }
        let found = {
            let entry = self.entry_code.lock().unwrap_or_else(PoisonError::into_inner);
            crate::packages_module::load_module(args.id, &entry.packages_code, &entry.schemas_code, &entry.help_modules)
        };
        if let Some(code) = found {
            return Ok(Some(HookLoadOutput { code: code.into(), module_type: Some(ModuleType::Js), ..Default::default() }));
        }
        if args.id.starts_with('\0') {
            return Ok(None);
        }
        // The second line of the guards: a server file and a hidden file with no extension are never loaded.
        let (file, _) = split_query(args.id);
        // The file as the error names it: relative to the app, or `packages/<name>/<path>` for a linked package.
        let shown = || {
            let named = self.entry_code.lock().unwrap_or_else(PoisonError::into_inner).owners.name_outside_app(Path::new(file));
            named.unwrap_or_else(|| display(&self.app, Path::new(file)))
        };
        if self.is_server_file(args.id) {
            return Err(self.refuse_as(NO_IMPORTER.to_string(), None, &shown(), None));
        }
        if is_hidden_without_extension(Path::new(file)) {
            let shown = shown();
            let refusal = Refusal {
                path: shown.clone(),
                reason: "is a hidden file with no extension; it is no script and no import may load it".into(),
            };
            return Err(self.refused_file_as(NO_IMPORTER.to_string(), shown.clone(), &shown, refusal));
        }
        let ext = extension(file);
        // Native has no stylesheet: uniwind's CSS entry is its native style module, and any other CSS file is an empty
        // module (uniwind's Metro transformer, `transformer.ts` 58-76).
        if ext == "css" {
            let code = self.css_module(&ctx, Path::new(file)).await?;
            return Ok(Some(HookLoadOutput { code: code.into(), module_type: Some(ModuleType::Js), ..Default::default() }));
        }
        // An asset registers itself with React Native's asset registry, as Metro's asset module does.
        if is_native_asset_extension(&ext) {
            return match assets::asset_module(&self.app, Path::new(file), self.platform) {
                Ok((code, asset)) => {
                    self.assets.lock().unwrap_or_else(PoisonError::into_inner).push((args.id.to_string(), asset));
                    Ok(Some(HookLoadOutput { code: code.into(), module_type: Some(ModuleType::Js), ..Default::default() }))
                }
                Err(error) => Err(self.fail(display(&self.app, Path::new(file)), error)),
            };
        }
        Ok(None)
    }

    /// The steps of [`NativePlugin::transform_steps`], then the duplicate check of NB-2 on the module as loaded
    /// (`crate::duplicates`, R1): the steps change the text that Metro never sees (React Compiler, the worklets strip,
    /// One's member rewrite, the dev footer), so a module that a step changed is judged on its loaded text here, and any
    /// other module on Rolldown's AST in `transform_ast`.
    async fn transform(&self, _ctx: SharedTransformPluginContext, args: &HookTransformArgs<'_>) -> HookTransformReturn {
        let output = self.transform_steps(args)?;
        let found = duplicates::judge_transformed(&self.judged, &self.app, args.id, args.module_type, args.code, output.is_some());
        match found {
            Some(error) => Err(self.fail(display(&self.app, Path::new(args.id)), error)),
            None => Ok(output),
        }
    }

    /// The duplicate check of NB-2 on Rolldown's AST of a TypeScript module that `transform` left as loaded.
    async fn transform_ast(&self, _ctx: &PluginContext, args: HookTransformAstArgs<'_>) -> HookTransformAstReturn {
        match duplicates::judge_ast(&self.judged, &self.app, &args) {
            Some(error) => Err(self.fail(display(&self.app, Path::new(args.id)), error)),
            None => Ok(args.ast),
        }
    }

    /// iOS: One's rule for the SDK frameworks of the link set, on the output chunk and the module graph.
    async fn generate_bundle(&self, ctx: &PluginContext, args: &mut HookGenerateBundleArgs<'_>) -> HookNoopReturn {
        if let Some(scan) = &self.link_scan {
            let code: String = args
                .bundle
                .iter()
                .filter_map(|output| match output {
                    Output::Chunk(chunk) => Some(chunk.code.as_str()),
                    Output::Asset(_) => None,
                })
                .collect();
            scan.bundle(ctx, &code);
        }
        Ok(())
    }

    /// Lowers async functions and generators (Hermes has no async generators) and block scoping (Hermes gives a loop
    /// one binding for all its turns) in the one chunk of a production build (`swc::lower_block_scoping`).
    /// A dev build does not lower here: the dev engine lowers the chunk at a bundle request and each patch when it is
    /// made (`dev::lower`).
    async fn render_chunk(&self, _ctx: &PluginContext, args: &HookRenderChunkArgs<'_>) -> HookRenderChunkReturn {
        if matches!(self.mode, NativeMode::Dev { .. }) {
            return Ok(None);
        }
        match swc::lower_block_scoping(&args.code, self.minify) {
            Ok(code) => Ok(Some(HookRenderChunkOutput { code, map: Default::default() })),
            Err(error) => Err(self.fail(String::new(), error)),
        }
    }

    /// In dev mode: the module's top-level `await`, by Rolldown's own flag of the parse (not by the shape of the dev
    /// text, which gives such a module an `async` initializer). Each parse sets or clears the mark of its module.
    async fn module_parsed(&self, _ctx: &PluginContext, info: Arc<ModuleInfo>, module: &NormalModule) -> HookNoopReturn {
        if matches!(self.mode, NativeMode::Dev { .. }) {
            let mut marked = self.top_level_await.lock().unwrap_or_else(PoisonError::into_inner);
            if module.ecma_view.ast_usage.contains(EcmaModuleAstUsage::TopLevelAwait) {
                marked.insert(info.id.to_string(), module.ecma_view.source.to_string());
            } else {
                marked.remove(info.id.as_str());
            }
        }
        Ok(())
    }

    /// A scan that ended with no error has two files of one entry of a one-copy package: the build stops before its
    /// output. `Findings::take_error` gives the error (it judges the same files).
    async fn build_end(&self, _ctx: &PluginContext, args: Option<&rolldown::plugin::HookBuildEndArgs<'_>>) -> HookNoopReturn {
        if args.is_none() {
            self.one_copy.report().map_err(|error| anyhow::anyhow!(error.to_string()))?;
        }
        Ok(())
    }

    fn register_hook_usage(&self) -> HookUsage {
        HookUsage::BuildStart
            | HookUsage::WatchChange
            | HookUsage::ResolveId
            | HookUsage::Load
            | HookUsage::Transform
            | HookUsage::TransformAst
            | HookUsage::RenderChunk
            | HookUsage::ModuleParsed
            | HookUsage::GenerateBundle
            | HookUsage::BuildEnd
    }
}

impl NativePlugin {
    /// The analysis of One's iOS link set on the source as it is (`link_set`), then One's dependency patches
    /// (`crate::depfix`), then the env checks of app code (as on the web), then
    /// [`source_transforms`]: React Compiler on app and package source, the view-config codegen of a spec, then
    /// the Flow strip, then the worklets transform.
    fn transform_steps(&self, args: &HookTransformArgs<'_>) -> HookTransformReturn {
        self.transformed.lock().unwrap_or_else(PoisonError::into_inner).insert(crate::resolve::relative(&self.app, Path::new(args.id)));
        // The module is read again, so its imports are resolved again after this hook, and the old ones may be gone. A dev
        // session keeps its maps for all its tasks: a failed import that is gone leaves the record (plan nb-g40, R3), and the
        // import chain must not name a removed import (as on the web).
        if matches!(self.mode, NativeMode::Dev { .. }) {
            self.resolved.lock().unwrap_or_else(PoisonError::into_inner).remove(args.id);
            self.missing.lock().unwrap_or_else(PoisonError::into_inner).forget(args.id);
        }
        // iOS: One's analysis reads the source, and One's member rewrite gives the module that the next steps read.
        let rewritten = self.link_scan.as_ref().and_then(|scan| scan.module(args.id, args.code));
        let source = rewritten.as_deref().unwrap_or(args.code);
        let patched = match depfix::apply(depfix::Target::Native, args.id, source) {
            Ok(patched) => patched,
            Err(error) => return Err(self.fail(display(&self.app, Path::new(args.id)), error)),
        };
        // The `?optional` step of app code (ruling 10). One's rewrite and patches are for files of `node_modules` only, so
        // at most one of them changes a module.
        let with = |answer: &mut dyn FnMut(&ClientOwners)| answer(&self.entry_code.lock().unwrap_or_else(PoisonError::into_inner).owners);
        let patched = match crate::client_packages::optional_step(&with, args.id, patched.as_deref().unwrap_or(source)) {
            Ok((optional, members)) => {
                self.members.transformed(args.id, members);
                optional.or(patched)
            }
            Err((key, error)) => return Err(self.fail(key, error)),
        };
        let code = patched.as_deref().unwrap_or(source);
        if code.contains("env") && self.is_client_code(args.id) {
            let uses = scan_env_uses(args.id, code);
            if !uses.is_empty() {
                let file = crate::resolve::relative(&self.app, Path::new(args.id));
                self.env_report.lock().unwrap_or_else(PoisonError::into_inner).add(&file, &uses, &self.defined);
            }
        }
        let file = || display(&self.app, Path::new(args.id));
        if self.worklets_version.is_none() && is_worklets_package_code(args.id) {
            return Err(self.fail(file(), worklets_missing(&self.app, file())));
        }
        let is_source = crate::react_compiler::is_source(&self.app, &self.sources, args.id);
        // With maps (dev mode, stage 3) the steps also give the joined map of React Compiler and the SWC steps; the
        // text is the same. One's dependency patches give no map: they change files of `node_modules` only.
        let (step, worklets) = (self.react_compiler.as_deref(), self.worklets_version.as_deref());
        let transformed = if self.maps {
            match source_transforms_mapped(step, args.id, code, worklets, is_source, file) {
                Ok(Some(stepped)) => Some(stepped),
                Ok(None) => patched.or_else(|| rewritten.clone()).map(|code| Stepped { code, map: None }),
                Err(error) => return Err(self.fail(file(), error)),
            }
        } else {
            match source_transforms(step, args.id, code, worklets, is_source, file) {
                Ok(Some(code)) => Some(Stepped { code, map: None }),
                Ok(None) => patched.or_else(|| rewritten.clone()).map(|code| Stepped { code, map: None }),
                Err(error) => return Err(self.fail(file(), error)),
            }
        };
        // The dev footer goes last, after the compiler step and the SWC steps, so that it is the last statement before
        // the registrations of the refresh transform (5d fact F3). It follows the last line, so no position moves.
        let footer = self.refresh_runtime.is_some() && is_source;
        let map = |map: Option<maps::Map>| map.map_or(HookTransformOutputMap::Omitted, Into::into);
        Ok(match (transformed, footer) {
            (Some(stepped), false) => Some(HookTransformOutput { code: Some(stepped.code), map: map(stepped.map), ..Default::default() }),
            (None, false) => None,
            (Some(stepped), true) => {
                Some(HookTransformOutput { code: Some(format!("{}{FOOTER}", stepped.code)), map: map(stepped.map), ..Default::default() })
            }
            // `map: null` (not an omitted map): the module keeps its mappings (5d fact U9).
            (None, true) => Some(HookTransformOutput {
                code: Some(format!("{}{FOOTER}", source)),
                map: HookTransformOutputMap::Null,
                ..Default::default()
            }),
        })
    }
}

/// The file name of an import by path, when it names an asset type: the last part of `specifier` with
/// no query.
fn asset_file_name(specifier: &str) -> Option<&str> {
    let name = Path::new(split_query(specifier).0).file_name()?.to_str()?;
    is_native_asset_extension(&extension(name)).then_some(name)
}

/// Whether `specifier` imports one scale of an asset (`./logo@2x.png`), which Metro does not resolve.
fn is_one_scale_import(specifier: &str) -> bool {
    asset_file_name(specifier).is_some_and(assets::is_one_scale)
}

/// For an import of an asset that does not exist, by a relative or absolute path or by a package
/// specifier (`pkg/img/x.png`): the first scaled file beside it, as Metro's `resolveAsset` finds it.
fn scaled_asset(importer: &str, specifier: &str) -> Option<String> {
    asset_file_name(specifier)?;
    let path = split_query(specifier).0;
    let from = Path::new(split_query(importer).0).parent()?;
    let target = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else if path.starts_with("./") || path.starts_with("../") {
        from.join(path)
    } else {
        // The path in the package that Node finds from the importer.
        let name = crate::sources::package_name(path)?;
        let rest = path[name.len()..].strip_prefix('/')?;
        crate::sources::named_package_root(from, name)?.join(rest)
    };
    assets::scaled_file(&crate::sources::normalize(&target)).map(|found| found.display().to_string())
}

/// What one native build reads, the same for both bundle runs (with and without shimmed exports).
struct NativeInputs<'a> {
    app: &'a Path,
    options: &'a NativeOptions,
    /// The source of the entry and the places of its route files, shared with the plugin: a full build of dev mode
    /// replaces it.
    entry_code: &'a Arc<Mutex<NativeEntry>>,
    tsconfig: Option<&'a Tsconfig>,
    defines: &'a [(String, String)],
    worklets_version: Option<&'a str>,
    uniwind: Option<&'a Uniwind>,
    /// The npm packages that One absorbs and the app does not list (`AbsorbedAliases::of_app`).
    absorbed: &'a AbsorbedAliases,
    css_entries: &'a Arc<Mutex<BTreeSet<PathBuf>>>,
    styles: &'a Arc<Mutex<BTreeMap<PathBuf, NativeStyles>>>,
    resolutions: &'a Arc<Mutex<ResolutionLog>>,
    react_compiler: Setting,
    /// The React Compiler cache of the build, for both bundle runs.
    cache: Option<&'a Arc<Cache>>,
    mode: NativeMode,
    /// In dev mode with Fast Refresh: the `runtime.js` of `react-refresh` that the native preamble imports
    /// (`dev_stubs::native_refresh_runtime`). `None`: no preamble and no dev footer.
    refresh_runtime: Option<&'a Path>,
    /// Whether the build makes source maps (dev mode, `NativeDevOptions::maps`; stage 3). Production makes none.
    maps: bool,
    /// One's catalog of iOS feature groups, its SDK manifest and the directories of One's package, for an iOS build
    /// whose One has a catalog: each bundle run reads its modules. A dev build has none.
    link_files: Option<&'a link_set::OneLinkFiles>,
}

/// The plugin of one bundle run, or of one dev engine, with `findings` as its shared state and `step` as its React
/// Compiler step.
///
/// # Errors
///
/// The error of `react_compiler::source_packages`.
fn plugin(
    inputs: &NativeInputs<'_>,
    step: Option<Arc<Step>>,
    findings: &Findings,
    link_scan: Option<Arc<link_set::LinkScan>>,
) -> Result<NativePlugin, BuildError> {
    let app = inputs.app;
    // The dev footer and the class-field rule (package source keeps its fields) read the package roots of the app.
    let sources = crate::react_compiler::source_packages(app, &inputs.options.watch.client_packages())?;
    Ok(NativePlugin {
        sources,
        refresh_runtime: inputs.refresh_runtime.map(Path::to_path_buf),
        maps: inputs.maps,
        app: app.to_path_buf(),
        platform: inputs.options.platform,
        minify: inputs.options.minify,
        mode: inputs.mode,
        transformed: findings.transformed.clone(),
        loaded: findings.loaded.clone(),
        assets: findings.assets.clone(),
        resolved: findings.resolved.clone(),
        missing: findings.missing.clone(),
        top_level_await: findings.top_level_await.clone(),
        server_code: crate::server_module::ServerCode::load(
            app,
            &inputs.options.watch.server_entries(),
            &inputs.options.watch.package_imports(),
            &inputs.options.watch.client_packages(),
        )?,
        entry_code: inputs.entry_code.clone(),
        tsconfig: inputs.tsconfig.cloned(),
        judged: Arc::default(),
        alias_entries: inputs.tsconfig.map(|_| {
            crate::resolve::AliasEntries::new(
                app,
                rolldown_common::Platform::Neutral,
                resolve::native_resolve_options(inputs.options.platform, app),
            )
        }),
        exports_fallback: exports_fallback::ExportsFallback::new(app, inputs.options.platform),
        fallbacks: findings.fallbacks.clone(),
        errors: findings.errors.clone(),
        refused: findings.refused.clone(),
        unresolved: findings.unresolved.clone(),
        defined: DefinedNames::of(inputs.defines),
        env_report: findings.env_report.clone(),
        worklets_version: inputs.worklets_version.map(String::from),
        uniwind: inputs.uniwind.cloned(),
        css_entries: inputs.css_entries.clone(),
        styles: inputs.styles.clone(),
        resolutions: inputs.resolutions.clone(),
        react_compiler: step,
        link_scan,
        one_copy: findings.one_copy.clone(),
        absorbed: inputs.absorbed.clone(),
        members: crate::package_imports::MemberCheck::new(&resolve::extensions(inputs.options.platform)),
    })
}

/// The transforms of the native build on the source of the module `id` (after One's patches and the env scan),
/// or `None` when none changed it: React Compiler (`step`, when the setting is on; see [`compile`] for the
/// `'worklet'` directives that it reads), then [`module_transforms`] on the compiler's output. `is_source`: the module
/// is app or package source (`react_compiler::is_source`), which keeps its class fields ([`untyped_fields`]).
///
/// The compiler runs first, on the module as the app wrote it: it finds a component by its JSX and hooks, and
/// it must read a worklet before the worklets transform makes it a factory. It does not read a module that the
/// build reads as Flow ([`reads_as_flow`]: the Flow strip's test, `@flow` anywhere in a `.js` file, a spec that is
/// not TypeScript, or a client package's companion under `node_modules` whose Flow parse finds Flow), because the
/// compiler's parser refuses Flow; the report counts such a module of app or package source as a Flow file. A spec
/// in TypeScript is read; the compiler keeps the props interface and the `codegenNativeComponent` call, which are
/// outside each function, so the codegen reads them after it. One's patches and uniwind's edits are for files of
/// `node_modules`, which the compiler never reads.
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] of the SWC step that failed, or the error of [`Step::run`].
pub(crate) fn source_transforms(
    step: Option<&Step>,
    id: &str,
    code: &str,
    worklets_version: Option<&str>,
    is_source: bool,
    file: impl FnOnce() -> String,
) -> Result<Option<String>, BuildError> {
    let file = std::cell::LazyCell::new(file);
    let compiled = compile(step, id, code, worklets_version, || file.clone())?;
    let code = compiled.as_ref().map_or(code, |module| module.code.as_str());
    match module_transforms(id, code, worklets_version, is_source, || file.clone())? {
        Some(code) => Ok(Some(code)),
        None => Ok(compiled.map(|module| module.code)),
    }
}

/// The compiler stage of [`source_transforms`]: the compiler's output of the module `id`, or `None` when the step is
/// off, does not read the module, or changed nothing.
///
/// When the worklets transform runs on the module after the compiler, the compiler reads the module with a
/// `'worklet'` directive in each function of an auto-worklet position (`swc::worklet_directives`). The compiler
/// can move such a function (into a memo temporary, or out of the component), and the transform does not follow
/// the move in every position (not in a layout animation's `withCallback`); with the directive, the function is a
/// worklet wherever it goes. The directive changes nothing else: when the compiler changes nothing, the module
/// goes on as the app wrote it, and the worklets transform adds the same directives itself.
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] of the directive step, or the error of [`Step::run`].
pub(crate) fn compile(
    step: Option<&Step>,
    id: &str,
    code: &str,
    worklets_version: Option<&str>,
    file: impl Fn() -> String,
) -> Result<Option<crate::react_compiler::Module>, BuildError> {
    let Some(step) = step else { return Ok(None) };
    // Only source that the compiler reads gets the parse here (a client package's companion under `node_modules`):
    // the other files of `node_modules` get their decision once, in `module_transforms`.
    if is_flow_module(id, code) || (step.wants(id, code) && swc::needs_flow_strip_by_parse(id, &ScriptText::new(code), &file)?) {
        step.flow(id);
        return Ok(None);
    }
    compile_marked(step, id, code, worklets_version, file)
}

/// React Compiler on the module `id`, with a `'worklet'` directive in each function of an auto-worklet position
/// first when the build writes them ([`Build::worklet_directives`](crate::react_compiler::Build::worklet_directives))
/// and the worklets transform reads the module after the compiler (see [`compile`]). The native build and the web
/// build share it; each skips a Flow module before it ([`compile`], [`web_transforms`]).
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] of the directive step, or the error of [`Step::run`].
pub(crate) fn compile_marked(
    step: &Step,
    id: &str,
    code: &str,
    worklets_version: Option<&str>,
    file: impl FnOnce() -> String,
) -> Result<Option<crate::react_compiler::Module>, BuildError> {
    let marks = step.build().worklet_directives() && worklets_version.is_some() && swc::needs_worklets(id, code) && step.wants(id, code);
    let marked = if marks { swc::worklet_directives(&file(), id, code)? } else { None };
    match marked {
        Some((marked, insertions)) => step.run_marked(id, &marked, &insertions),
        None => step.run(id, code),
    }
}

/// The transforms of the web build on the source of the module `id` (after One's patches and the env scan), or
/// `None` when none changed it: the Flow strip for a module with a `@flow` comment or a script of `node_modules` whose
/// Flow parse finds Flow (`swc::needs_flow_strip_on_web`), which React Compiler then skips (`Step::flow`), or else
/// React Compiler (`step`, when the setting is on) with the `'worklet'` directives ([`compile_marked`]) and the
/// class-field rule of Metro's Babel on a script of `node_modules` that is not app or package source (`is_source`;
/// `swc::strip_untyped_fields`); then the worklets
/// transform for the web (`swc::web_worklets`) when `worklets_version` is given and the gate takes the module
/// (`swc::needs_worklets`, as in the native build). With `maps`, the join of the maps of the steps. The web build has
/// no codegen; a module of app source with types and no `@flow` comment that the gate takes fails, as SWC cannot read
/// it. Each error of an SWC step is a [`BuildError::WebTransform`].
///
/// # Errors
///
/// A [`BuildError::WebTransform`] of the Flow strip (also type arguments in a Flow file with no `@flow` comment), of
/// the directive step or of the worklets transform, a module of Reanimated or worklets in an app with no
/// `react-native-worklets` ([`worklets_missing`]), or the error of [`Step::run`].
pub(crate) fn web_transforms(
    app: &Path,
    step: Option<&Step>,
    id: &str,
    code: &str,
    worklets_version: Option<&str>,
    is_source: bool,
    maps: bool,
) -> Result<Option<Stepped>, BuildError> {
    let file = || display(app, Path::new(id));
    if worklets_version.is_none() && is_worklets_package_code(id) {
        return Err(on_web(worklets_missing(app, file())));
    }
    let script = ScriptText::new(code);
    let flow = swc::needs_flow_strip_on_web(id, &script, file).map_err(on_web)?;
    let first = if flow {
        if let Some(step) = step {
            step.flow(id);
        }
        Some(strip_flow_for_web(&file(), code, maps).map_err(on_web)?)
    } else {
        // React Compiler, then the field rule on its text, in the order of the native build.
        let compiled = match step {
            Some(step) => compile_marked(step, id, code, worklets_version, file)
                .map_err(on_web)?
                .map(|module| Stepped { code: module.code, map: module.map }),
            None => None,
        };
        // The pre-check of the Flow decision serves the field rule too, unless React Compiler changed the text.
        let fields = match &compiled {
            _ if is_source => Ok(None),
            Some(compiled) => swc::strip_untyped_fields(id, &file(), &ScriptText::new(&compiled.code), maps),
            None => swc::strip_untyped_fields(id, &file(), &script, maps),
        }
        .map_err(on_web)?;
        then(compiled, fields)
    };
    let code = first.as_ref().map_or(code, |stepped| stepped.code.as_str());
    let Some(version) = worklets_version.filter(|_| swc::needs_worklets(id, code)) else {
        return Ok(first);
    };
    let stepped = swc::web_worklets(&file(), code, version, maps).map_err(on_web)?;
    let first_map = first.and_then(|first| first.map);
    Ok(Some(Stepped { map: maps::join(first_map.as_ref(), stepped.map.as_ref()), code: stepped.code }))
}

/// The Flow strip of the web build, with its map when `maps` is on.
fn strip_flow_for_web(file: &str, code: &str, maps: bool) -> Result<Stepped, BuildError> {
    if maps { swc::strip_flow_mapped(file, code) } else { swc::strip_flow(file, code).map(|code| Stepped { code, map: None }) }
}

/// The `version` of the app's `react-native-worklets` for the web build: as [`worklets_version`], with the web
/// build's error.
///
/// # Errors
///
/// A [`BuildError::WebTransform`] (step `worklets`) when the package file is not JSON or has no `version` text, and
/// a [`BuildError::Io`] when it cannot be read.
pub(crate) fn web_worklets_version(app: &Path) -> Result<Option<String>, BuildError> {
    worklets_version(app).map_err(on_web)
}

/// The error of a step that the web build shares with the native build, as the web build reports it.
fn on_web(error: BuildError) -> BuildError {
    match error {
        BuildError::NativeTransform { step, file, reason } => BuildError::WebTransform { step, file, reason },
        other => other,
    }
}

/// Whether the native build reads the module `id` as Flow by its name or a comment: the Flow strip's test, or a spec
/// that is not TypeScript (the codegen parses it as Flow, also with no `@flow` comment). [`reads_as_flow`] adds the
/// Flow parse of a script of `node_modules`.
fn is_flow_module(id: &str, code: &str) -> bool {
    swc::needs_flow_strip(id, code) || (swc::is_codegen_spec(id, code) && swc::is_flow_spec(id))
}

/// Whether the module `id` (`file` as the app shows it) is in the scope of the Oxc pre-check: a plain script of
/// `node_modules` that [`is_flow_module`] does not take. For the corpus test.
pub(crate) fn is_precheck_scope(id: &str, code: &str, file: &str) -> bool {
    swc::is_node_modules_script(file) && !is_flow_module(id, code)
}

/// Whether the native build reads the module `id` as Flow: [`is_flow_module`], or a script of `node_modules` whose Flow
/// parse finds Flow (`swc::needs_flow_strip_by_parse`). `file` names the module in an error.
///
/// # Errors
///
/// The error of `swc::needs_flow_strip_by_parse`.
fn reads_as_flow(id: &str, script: &ScriptText<'_>, file: impl FnOnce() -> String) -> Result<bool, BuildError> {
    Ok(is_flow_module(id, script.code()) || swc::needs_flow_strip_by_parse(id, script, file)?)
}

/// The SWC transforms that the native build runs on the module `id` (after One's patches and React
/// Compiler), or `None` when none applies: the class-field rule of Metro's Babel on a script of `node_modules` that
/// is not Flow ([`untyped_fields`]), the view-config codegen of a spec, the Flow strip, the worklets transform when
/// `worklets_version` is given. `file` gives the module's name as the app shows it, for errors.
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] of the step that failed.
pub(crate) fn module_transforms(
    id: &str,
    code: &str,
    worklets_version: Option<&str>,
    is_source: bool,
    file: impl FnOnce() -> String,
) -> Result<Option<String>, BuildError> {
    module_transforms_of(id, &ScriptText::new(code), worklets_version, is_source, file)
}

/// [`module_transforms`] on `script`, whose Oxc pre-check serves both the Flow decision and the class-field rule
/// (`ScriptText::without_precheck` gives the SWC path alone, for the tests).
///
/// # Errors
///
/// As [`module_transforms`].
pub(crate) fn module_transforms_of(
    id: &str,
    script: &ScriptText<'_>,
    worklets_version: Option<&str>,
    is_source: bool,
    file: impl FnOnce() -> String,
) -> Result<Option<String>, BuildError> {
    let code = script.code();
    let file = std::cell::LazyCell::new(file);
    let is_spec = swc::is_codegen_spec(id, code);
    // The tests read the source: the codegen's output has no comments, so no `@flow`. A Flow spec has
    // the strip even with no `@flow` comment: the codegen parses it as Flow, and its types would stay.
    let flow = reads_as_flow(id, script, || file.clone())?;
    let fields = untyped_fields(id, &file, script, flow || is_source, false)?;
    let code = fields.as_ref().map_or(code, |fields| fields.code.as_str());
    let worklets = worklets_version.filter(|_| needs_worklets(id, code, is_spec, flow));
    if !is_spec && !flow && worklets.is_none() {
        return Ok(fields.map(|fields| fields.code));
    }
    native_transforms(&file, code, is_spec, flow, worklets).map(Some)
}

/// The class-field rule of Metro's Babel on a script of `node_modules` that the Flow strip does not take and that is
/// not app or package source (`swc::strip_untyped_fields`; a Flow file gets the rule in the strip, and package source
/// installed in `node_modules`, a client package's companion, keeps its standard fields). The native build runs it
/// after React Compiler and before its SWC steps; the web build also runs it after React Compiler. `None`: no field to
/// remove, or `skip` (the module is Flow or source).
///
/// # Errors
///
/// The error of `swc::strip_untyped_fields`.
fn untyped_fields(id: &str, file: &str, script: &ScriptText<'_>, skip: bool, maps: bool) -> Result<Option<Stepped>, BuildError> {
    if skip { Ok(None) } else { swc::strip_untyped_fields(id, file, script, maps) }
}

/// `first`, then `second` on its text: the text of the last step that ran, with the join of the maps.
fn then(first: Option<Stepped>, second: Option<Stepped>) -> Option<Stepped> {
    match (first, second) {
        (Some(first), Some(second)) => Some(Stepped { map: maps::join(first.map.as_ref(), second.map.as_ref()), code: second.code }),
        (first, None) => first,
        (None, second) => second,
    }
}

/// Whether the module `id` gets the worklets pass (when the app has `react-native-worklets`): the gate
/// (`swc::needs_worklets`), but never for a Flow spec, which One returns unchanged. A Flow file that is not a
/// spec gets the pass after the strip, as in One.
fn needs_worklets(id: &str, code: &str, is_spec: bool, flow: bool) -> bool {
    swc::needs_worklets(id, code) && !(is_spec && flow)
}

/// The SWC transforms of one module, in order: the codegen of a spec, then the Flow strip, then the
/// worklets transform (with the plugin version). A Flow spec gets the codegen and the strip in one
/// pass (`swc::codegen_and_strip_flow`) and no worklets transform. After the strip, the worklets step reads
/// a `.js` Flow file as ES and JSX: no types are left. `flow` is the decision of [`reads_as_flow`], which also takes a
/// script of `node_modules` with no `@flow` comment whose Flow parse finds Flow. `file` is the module as the app shows it.
pub(crate) fn native_transforms(file: &str, code: &str, is_spec: bool, flow: bool, worklets: Option<&str>) -> Result<String, BuildError> {
    match (is_spec, flow, worklets) {
        (true, true, _) => swc::codegen_and_strip_flow(file, code),
        (true, false, None) => swc::codegen(file, code),
        (true, false, Some(version)) => swc::worklets(file, &swc::codegen(file, code)?, version),
        (false, true, Some(version)) => swc::worklets(file, &swc::strip_flow(file, code)?, version),
        (false, true, None) => swc::strip_flow(file, code),
        (false, false, Some(version)) => swc::worklets(file, code, version),
        (false, false, None) => Ok(code.to_string()),
    }
}

/// [`native_transforms`] with the map of the steps (dev mode with maps, stage 3). The text is the same.
pub(crate) fn native_transforms_mapped(
    file: &str,
    code: &str,
    is_spec: bool,
    flow: bool,
    worklets: Option<&str>,
) -> Result<Stepped, BuildError> {
    match (is_spec, flow, worklets) {
        (true, true, _) => swc::codegen_and_strip_flow_mapped(file, code),
        (true, false, None) => swc::codegen_mapped(file, code),
        (true, false, Some(version)) => {
            let spec = swc::codegen_mapped(file, code)?;
            let worklets = swc::worklets_mapped(file, &spec.code, version)?;
            Ok(Stepped { map: maps::join(spec.map.as_ref(), worklets.map.as_ref()), code: worklets.code })
        }
        (false, true, Some(version)) => {
            let strip = swc::strip_flow_mapped(file, code)?;
            let worklets = swc::worklets_mapped(file, &strip.code, version)?;
            Ok(Stepped { map: maps::join(strip.map.as_ref(), worklets.map.as_ref()), code: worklets.code })
        }
        (false, true, None) => swc::strip_flow_mapped(file, code),
        (false, false, Some(version)) => swc::worklets_mapped(file, code, version),
        (false, false, None) => Ok(Stepped { code: code.to_string(), map: None }),
    }
}

/// [`source_transforms`] with the joined map of React Compiler and the SWC steps (dev mode with maps). `None`: no
/// step changed the module.
///
/// # Errors
///
/// As [`source_transforms`].
fn source_transforms_mapped(
    step: Option<&Step>,
    id: &str,
    code: &str,
    worklets_version: Option<&str>,
    is_source: bool,
    file: impl FnOnce() -> String,
) -> Result<Option<Stepped>, BuildError> {
    let file = std::cell::LazyCell::new(file);
    let compiled = compile(step, id, code, worklets_version, || file.clone())?.map(|module| Stepped { code: module.code, map: module.map });
    let code = compiled.as_ref().map_or(code, |module| module.code.as_str());
    let is_spec = swc::is_codegen_spec(id, code);
    let script = ScriptText::new(code);
    let flow = reads_as_flow(id, &script, || file.clone())?;
    let fields = untyped_fields(id, &file, &script, flow || is_source, true)?;
    let code = fields.as_ref().map_or(code, |fields| fields.code.as_str());
    let worklets = worklets_version.filter(|_| needs_worklets(id, code, is_spec, flow));
    if !is_spec && !flow && worklets.is_none() {
        return Ok(then(compiled, fields));
    }
    let stepped = native_transforms_mapped(&file, code, is_spec, flow, worklets)?;
    Ok(then(then(compiled, fields), Some(stepped)))
}

/// The name under which the bundle registers the app (`ONE_APP_NAME`, read by One's `createApp`). The native
/// binary starts the component of its module name, which One's `prebuild` takes from `native.app.name` in
/// `vite.config.ts`; Ferrobase does not read that file, so an app gives the same name in `package.json` as
/// `"ferrobase": { "nativeAppName": "<name>" }`. Without it, the name of the web build (`package.json` `name`),
/// with a warning: a binary whose `native.app.name` differs stops at start ("has not been registered").
/// The fingerprint reads the name with this function too: a new name needs a new binary.
///
/// # Errors
///
/// A [`BuildError::NativeAppName`] when `package.json` cannot be read or is not valid JSON (as for the
/// fingerprint), when `ferrobase` is not an object, or when `nativeAppName` is not a text of one or more
/// characters.
pub(crate) fn native_app_name(app: &Path) -> Result<(String, Option<Diagnostic>), BuildError> {
    let text = std::fs::read_to_string(app.join("package.json"))
        .map_err(|error| BuildError::NativeAppName { reason: format!("cannot be read: {error}") })?;
    let package: serde_json::Value =
        ferrobase_json::from_str(&text).map_err(|error| BuildError::NativeAppName { reason: format!("not valid JSON: {error}") })?;
    let configured = match ferrobase_config::app_key(&package, ferrobase_config::AppKey::NativeAppName)
        .map_err(|_| BuildError::NativeAppName { reason: "ferrobase must be an object".into() })?
    {
        None => None,
        Some(serde_json::Value::String(name)) if !name.is_empty() => Some(name.clone()),
        Some(_) => {
            return Err(BuildError::NativeAppName {
                reason: "ferrobase.nativeAppName must be the app's native.app.name of vite.config.ts, a text of one or more characters"
                    .into(),
            });
        }
    };
    if let Some(name) = configured {
        return Ok((name, None));
    }
    let name = app_name(app);
    let warning = Diagnostic::new(
        "native_app_name_default",
        format!(
            "ferrobase.nativeAppName is not set, so the bundle registers the app as {}, the package name; the native binary \
             must start the same name (native.app.name of vite.config.ts), or it stops at start",
            serde_json::Value::from(name.as_str())
        ),
    )
    .in_file("package.json");
    Ok((name, Some(warning)))
}

/// The package whose version the worklets transform needs.
const WORKLETS: &str = "react-native-worklets";

/// The `version` of the app's `react-native-worklets`, found as the bundler finds it (the app's
/// `node_modules`, else the `node_modules` of a directory above the app), or none when it is not installed.
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] (step `worklets`) when the package file is not JSON or has no
/// `version` text, and a [`BuildError::Io`] when it cannot be read.
fn worklets_version(app: &Path) -> Result<Option<String>, BuildError> {
    package_version(app, WORKLETS).map_err(|error| match error {
        VersionError::Read { path, source } => BuildError::Io { action: "read", path, source },
        VersionError::Invalid { path, reason } => BuildError::NativeTransform { step: "worklets", file: display(app, &path), reason },
    })
}

/// Whether the module `id` is a script of `react-native-reanimated` or `react-native-worklets`: their
/// source needs the worklets transform, or the app throws at the first worklet.
fn is_worklets_package_code(id: &str) -> bool {
    let id = id.replace('\\', "/");
    let script = [".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs"].iter().any(|ext| id.ends_with(ext));
    script && (id.contains("/node_modules/react-native-reanimated/") || id.contains("/node_modules/react-native-worklets/"))
}

/// The error for the module `file` of Reanimated or worklets in a build that found no
/// `react-native-worklets`: it names each `node_modules` that the search read.
fn worklets_missing(app: &Path, file: String) -> BuildError {
    let searched: Vec<String> = app.ancestors().map(|dir| crate::sources::path_from(app, &dir.join("node_modules"))).collect();
    BuildError::NativeTransform {
        step: "worklets",
        file,
        reason: format!(
            "this module needs the worklets transform, and {WORKLETS} is not installed (no {WORKLETS}/package.json in {}); install {WORKLETS}",
            searched.join(", ")
        ),
    }
}

/// The Rolldown options of a native build. `shim` turns a missing export into `undefined`.
///
/// In dev mode: no minify (the names stay), the development JSX transform (`dev::preamble::jsx_options`), Rolldown's
/// dev mode with its runtime and the incremental build. The routes are not lazy and the code is not split (spec 8):
/// the build is one chunk with each route, as in production.
fn bundler_options(inputs: &NativeInputs<'_>, shim: bool) -> BundlerOptions {
    let production = production_options(inputs, shim);
    match inputs.mode {
        NativeMode::Production => production,
        NativeMode::Dev { fast_refresh } => BundlerOptions {
            // Rolldown's dev mode builds only the ESM form (fact N2); `dev::lower` makes the text that Hermes runs.
            format: Some(OutputFormat::Esm),
            // Dead code only, with no other minify step: the define of `NODE_ENV` then drops the production builds of
            // React (their `require` is in a branch that is never taken), and each name stays.
            minify: Some(RawMinifyOptions::DeadCodeEliminationOnly),
            // The intro keeps the notice as its first line: no SWC pass prints the chunk in the build.
            post_banner: None,
            keep_names: Some(true),
            // Stage 3: a map of the chunk and of each patch, with the source names of the web build (relative to the
            // app; a linked package by its label), so that no name is absolute.
            sourcemap: inputs.maps.then_some(SourceMapType::File),
            sourcemap_path_transform: inputs.maps.then(|| crate::web::map_path_transform(inputs.app)),
            transform: Some(BundlerTransformOptions {
                jsx: Some(Either::Right(crate::dev::preamble::jsx_options(fast_refresh))),
                ..production.transform.clone().unwrap_or_default()
            }),
            experimental: Some(ExperimentalOptions {
                incremental_build: Some(true),
                dev_mode: Some(DevModeOptions {
                    implement: Some(crate::dev::DEV_RUNTIME.to_string()),
                    lazy: Some(false),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..production
        },
    }
}

fn production_options(inputs: &NativeInputs<'_>, shim: bool) -> BundlerOptions {
    let NativeInputs { app, options, tsconfig, defines, mode, .. } = *inputs;
    BundlerOptions {
        input: Some(vec![InputItem { name: Some("main".into()), import: ENTRY.into() }]),
        cwd: Some(app.to_path_buf()),
        platform: Some(rolldown::Platform::Neutral),
        format: Some(OutputFormat::Iife),
        shim_missing_exports: Some(shim),
        code_splitting: Some(rolldown::CodeSplittingMode::Bool(false)),
        intro: Some(rolldown::AddonOutputOption::String(Some(prelude(options.platform, mode)))),
        // The prelude's first line is vxrn's notice. The SWC pass of `render_chunk` prints no comment;
        // the post-banner is added after that pass and after minification, so the notice is the bundle's first line.
        post_banner: Some(rolldown::AddonOutputOption::String(Some(notice(NativeMode::Production).to_string()))),
        minify: Some(RawMinifyOptions::Bool(options.minify)),
        keep_names: Some(!options.minify),
        define: Some(defines.iter().cloned().collect()),
        // React Native and many packages ship JSX in `.js` files (`crate::syntax`).
        module_types: Some(crate::syntax::module_types()),
        resolve: Some(resolve::native_resolve_options(options.platform, app)),
        // Only the app's own tsconfig; none above it, so that the build does not depend on the machine.
        tsconfig: Some(tsconfig.map_or(TsConfig::Auto(false), |t| TsConfig::Manual(t.file().to_path_buf()))),
        transform: Some(BundlerTransformOptions {
            jsx: Some(Either::Right(JsxOptions { runtime: Some("automatic".into()), ..Default::default() })),
            target: Some(Either::Left("es2020".to_string())),
            ..Default::default()
        }),
        ..Default::default()
    }
}

struct Bundled {
    output: rolldown::BundleOutput,
    env_warnings: Vec<Diagnostic>,
    /// The `exports_fallback` warnings of the run (plan nb-nb5).
    fallback_warnings: Vec<Diagnostic>,
    assets: Vec<NativeAsset>,
    /// What React Compiler did in this run (its warnings are in `Collected::pending`).
    react_compiler: ReactCompilerReport,
    /// The analysis of the iOS link set of this run (none with no catalog).
    link_scan: Option<Arc<link_set::LinkScan>>,
}

/// One bundle run. Each run has its own React Compiler step, so the report is of the run whose output the
/// build keeps (as in the web build). When Rolldown has ended, the run gives the report and the warnings of React
/// Compiler to `collected` (also when the run fails after that), in place of those of an earlier run.
async fn run(
    inputs: &NativeInputs<'_>,
    shim: bool,
    collected: &mut Collected,
) -> Result<Result<Bundled, Vec<BuildDiagnostic>>, BuildError> {
    let app = inputs.app;
    // The step, or the state of the report when the setting is off. A native bundle has no source map.
    let step = match inputs.react_compiler {
        // The bundle reads `.js` with JSX (`module_types` in the bundler options), as React Native apps write it,
        // and the compiler does not outline functions (each worklet stays where the worklets transform finds it).
        Setting::On => Ok(Arc::new(Step::new(app, false, Build::Native, inputs.cache.cloned())?.watched(&inputs.options.watch))),
        Setting::Off(state) => Err(state),
    };
    let findings = Findings::default();
    let link_scan = inputs.link_files.map(|files| Arc::new(link_set::LinkScan::new(files.clone())));
    let plugin = Pluginable::new(plugin(inputs, step.as_ref().ok().cloned(), &findings, link_scan.clone())?);
    let plugins = vec![Arc::new(plugin)];
    #[cfg(feature = "test-support")]
    let plugins = plugins.into_iter().chain(crate::module_order::plugin()).collect();
    let mut bundler = Bundler::with_plugins(bundler_options(inputs, shim), plugins).map_err(BuildError::Bundler)?;
    let result = bundler.generate().await;
    // The compiler is done with each module that Rolldown read: its report holds also when the run fails below.
    let (report, react_compiler_warnings) = match &step {
        Ok(step) => step.finish(),
        Err(state) => (off_report(state), Vec::new()),
    };
    collected.bundle_run(report.clone(), react_compiler_warnings);
    if let Some(error) = findings.take_error() {
        return Err(error);
    }
    let env_report = take(&findings.env_report);
    let assets = findings.take_assets();
    let fallback_warnings = findings.fallback_warnings();
    Ok(match result {
        Ok(output) => Ok(Bundled {
            output,
            env_warnings: env_report.warnings(ClientTarget::Native(inputs.options.platform)),
            fallback_warnings,
            assets,
            react_compiler: report,
            link_scan,
        }),
        Err(errors) => Err(errors.into_vec()),
    })
}

fn failure(diagnostics: &[BuildDiagnostic], app: &Path) -> BuildError {
    BuildError::Native(diagnostics.iter().map(|d| Diagnostic::from_rolldown(d, app)).collect())
}

/// Bundles the app at `app` for `options.platform`, in memory: the code of the one chunk and the
/// warnings. Writes no file.
///
/// The routes are One's for the platform (`routes::scan_routes_for`). An import that does not resolve
/// in app code is an error. A missing export is an error when app code imports it; when only
/// dependencies have missing exports, the bundle runs again with them shimmed (as `undefined`), and
/// each one becomes a warning, as in the web build.
///
/// # Errors
///
/// A missing app directory, a route error, app code that imports server code, a file that the read
/// rule refuses, an SWC error (`BuildError::NativeTransform`), Rolldown errors (`BuildError::Native`),
/// One's catalog or SDK manifest that cannot be read (`BuildError::IosLinkSetInvalid`; [`link_set`]), or a cancelled
/// build (`BuildError::Cancelled`).
///
/// The React Compiler cache is `options.cache`, checked against `outputs`, the directories that the caller replaces
/// ([`Cache::open`]: with React Compiler off it is not touched); a refused cache is an error before any other work.
/// The warnings go to `collected`, with the React Compiler report of the last bundle run, so that the caller has them
/// also after an error.
pub(crate) async fn bundle_native(
    app: &Path,
    options: &NativeOptions,
    outputs: &[&Path],
    collected: &mut Collected,
) -> Result<NativeBundle, BuildError> {
    if options.cancel.is_cancelled() {
        return Err(BuildError::Cancelled);
    }
    let app = app.canonicalize().map_err(|source| BuildError::AppDir { path: app.to_path_buf(), source })?;
    let app = app.as_path();
    let react_compiler = crate::react_compiler::setting(app, options.react_compiler)?;
    let cache = Cache::open(react_compiler, options.cache.as_deref(), outputs, app)?;
    let target = ClientTarget::Native(options.platform);
    let client = options.watch.client_packages();
    let native_modules = check_client_packages(app, &client)?;
    let scan = scan_routes_with(app, target, &client)?;
    let tsconfig = Tsconfig::load(app)?;
    let public = PublicEnv::load(app, &options.env, EnvMode::Production)?.with_schema_version(options.schema_version.as_deref());
    let (native_name, name_warning) = native_app_name(app)?;
    let defines = client_defines(target, &native_name, &public, EnvMode::Production);
    let build = options.watch.build_identity();
    let entry_code =
        Arc::new(Mutex::new(NativeEntry::of(app, &scan, NativeMode::Production, &client, &build, options.watch.package_imports())?));
    let worklets_version = worklets_version(app)?;
    let absorbed = AbsorbedAliases::of_app(app, Side::Native)?;
    let uniwind = Uniwind::detect(app)?;
    // One's files of the iOS link set are read before the bundle, so a bad file fails first.
    let link_files = match options.platform {
        Platform::Ios => link_set::OneLinkFiles::of_app(app)?,
        Platform::Android => None,
    };
    let css_entries = Arc::default();
    let styles = Arc::default();
    let resolutions = Arc::default();
    collected.warnings.extend(scan.warnings.iter().map(|w| Diagnostic::new("route_warning", w.clone())));
    collected.warnings.extend(entry_code.lock().unwrap_or_else(PoisonError::into_inner).help_warnings.iter().cloned());
    collected.warnings.extend(name_warning);
    let inputs = NativeInputs {
        app,
        options,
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
        mode: NativeMode::Production,
        refresh_runtime: None,
        maps: false,
        link_files: link_files.as_ref(),
    };
    let owners = entry_code.lock().unwrap_or_else(PoisonError::into_inner).owners.clone();
    let bundled = match run(&inputs, false, collected).await? {
        Ok(bundled) => bundled,
        Err(errors) if errors.iter().all(|d| is_dependency_missing_export(d, app, &owners)) => {
            collected.warnings.extend(errors.iter().map(|d| Diagnostic::from_rolldown(d, app)));
            run(&inputs, true, collected).await?.map_err(|errors| failure(&errors, app))?
        }
        Err(errors) => return Err(failure(&errors, app)),
    };
    let mut fatal = Vec::new();
    for warning in bundled.output.warnings {
        match warning.kind().to_string().as_str() {
            // A directive has no effect in one chunk; each shim is a MISSING_EXPORT warning already.
            "MODULE_LEVEL_DIRECTIVE" | "SHIMMED_EXPORT" => {}
            "UNRESOLVED_IMPORT" => fatal.push(warning),
            _ => collected.warnings.push(Diagnostic::from_rolldown(&warning, app)),
        }
    }
    if !fatal.is_empty() {
        return Err(failure(&fatal, app));
    }
    collected.warnings.extend(bundled.env_warnings);
    collected.warnings.extend(bundled.fallback_warnings);
    collected.keep_pending();
    // uniwind's CSS entry, by the rule of the web build.
    let entries: Vec<PathBuf> = take(&css_entries).into_iter().collect();
    let entry = uniwind_entry(app, uniwind.is_some(), &entries)?;
    let mut styles = take(&styles);
    let styles = entry.and_then(|entry| styles.remove(entry));
    if let Some(styles) = &styles {
        collected.warnings.extend(styles.warnings.iter().map(|w| Diagnostic::new("style_warning", w.clone())));
    }
    let mut chunks = bundled.output.assets.into_iter().filter_map(|o| match o {
        Output::Chunk(chunk) => Some(chunk),
        Output::Asset(_) => None,
    });
    let code = chunks.next().ok_or(BuildError::NoEntryChunk)?.code.clone();
    if options.cancel.is_cancelled() {
        return Err(BuildError::Cancelled);
    }
    // One's plugin finds the SDK frameworks in the code of the output chunk.
    let ios_link_set = match options.platform {
        Platform::Ios => Some(bundled.link_scan.map_or_default(|scan| scan.finish(&code))),
        Platform::Android => None,
    };
    Ok(NativeBundle {
        code,
        assets: bundled.assets,
        styles: styles.map(|styles| styles.module),
        uniwind_resolutions: take(&resolutions).finish(),
        react_compiler: bundled.react_compiler,
        ios_link_set,
        native_modules,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_platform_reads_and_writes_its_name() {
        for platform in [Platform::Ios, Platform::Android] {
            assert_eq!(platform.as_str().parse::<Platform>(), Ok(platform));
            assert_eq!(platform.to_string(), platform.as_str());
        }
        let error = "web".parse::<Platform>().unwrap_err();
        assert!(error.contains("ios") && error.contains("android"), "{error}");
    }

    /// G41 scope: a plain `.js` file of the app with no `@flow` comment is not Flow, so a field with no value stays (the
    /// class defines it as `undefined`). The same file with `@flow` gets Babel's rule and loses the field. (A plain
    /// script of `node_modules` loses it too: `untyped_fields`.) The app file keeps its bytes also when the source test
    /// does not take it (`is_source` false): the path scope of the rule leaves it out.
    #[test]
    fn a_field_with_no_value_stays_in_a_file_that_is_not_flow() {
        let compact = |text: &str| text.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        let id = "/a/app/x.js";
        let code = "class A { x }\nexport default A;\n";
        let file = || display(Path::new("/a"), Path::new(id));
        assert_eq!(module_transforms(id, code, None, false, file).unwrap(), None);
        let kept = module_transforms(id, code, None, true, file).unwrap().unwrap_or_else(|| code.to_string());
        assert!(compact(&kept).contains("classA{x"), "{kept}");
        let flow = format!("// @flow\n{code}");
        let stripped = module_transforms(id, &flow, None, true, file).unwrap().unwrap_or(flow);
        assert!(compact(&stripped).contains("classA{}"), "{stripped}");
    }

    /// A client package's companion under `node_modules` is source that React Compiler reads. A companion script with
    /// Flow and no `@flow` comment is Flow to the build (the Flow parse), so the compiler does not read it (its parser
    /// would refuse the types, a `react_compiler_failed` warning): the report counts a Flow file, and the strip runs.
    #[test]
    fn a_flow_companion_with_no_flow_comment_is_not_compiled() {
        use crate::react_compiler::{Build, CompileWatch, Step};
        let dir = ferrobase_testlog::private_tempdir();
        let app = dir.path().canonicalize().unwrap();
        let companion = app.join("node_modules/@acme/notes-client");
        std::fs::create_dir_all(companion.join("routes")).unwrap();
        std::fs::write(app.join("package.json"), "{\"name\": \"t\"}").unwrap();
        std::fs::write(companion.join("package.json"), "{\"name\": \"@acme/notes-client\"}").unwrap();
        let package = crate::ClientPackage {
            name: "notes".into(),
            version: "1.0.0".into(),
            dir: companion.clone(),
            companion: Some("@acme/notes-client".into()),
            companion_missing: None,
            routes: Some("routes".into()),
            public_routes: None,
            nav: None,
            settings: Vec::new(),
            help: None,
            native_modules: Vec::new(),
            schema: None,
            required_peers: Vec::new(),
            optional_peers: Vec::new(),
            absent_optional_peers: Vec::new(),
            slot_types: std::collections::BTreeMap::new(),
            slots: Vec::new(),
            help_tokens: std::collections::BTreeMap::new(),
            config_bools: Vec::new(),
        };
        let watch = CompileWatch::new().with_client_packages(vec![package]);
        let step = Step::new(&app, false, Build::Native, None).unwrap().watched(&watch);
        let id = companion.join("routes/index.js").display().to_string();
        let code =
            "export default function Index(props: { label: string }): string {\n  const text = props.label + ' x';\n  return text;\n}\n";
        assert!(step.wants(&id, code), "the test needs a companion file that the compiler reads");
        let out = source_transforms(Some(&step), &id, code, None, true, || display(&app, Path::new(&id))).unwrap();
        let out = out.expect("the companion is stripped");
        assert!(!out.contains(": string") && out.contains("function Index(props)"), "{out}");
        let (report, _) = step.finish();
        assert_eq!((report.flow_files, report.failed_files, report.compiled_files + report.unchanged_files), (1, 0, 0), "{report:?}");
    }

    #[test]
    fn the_native_app_name_comes_from_ferrobase_native_app_name_or_the_package_name() {
        let dir = ferrobase_testlog::private_tempdir();
        let app = dir.path();
        let name_with = |package: &str| {
            std::fs::write(app.join("package.json"), package).unwrap();
            native_app_name(app)
        };
        let (name, warning) = name_with(r#"{"name": "notes", "ferrobase": {"nativeAppName": "Notes"}}"#).unwrap();
        assert_eq!(name, "Notes");
        assert!(warning.is_none(), "{warning:?}");
        // Without the key: the package name, and a warning that names the key and the name the binary must start.
        for (package, expected) in
            [(r#"{"name": "notes", "ferrobase": {"nativeFiles": {}}}"#, "notes"), (r#"{"name": "notes"}"#, "notes"), ("{}", "app")]
        {
            let (name, warning) = name_with(package).unwrap();
            assert_eq!(name, expected, "{package}");
            let warning = warning.unwrap_or_else(|| panic!("no warning for {package}"));
            assert_eq!(warning.code, "native_app_name_default");
            assert_eq!(warning.file.as_deref(), Some("package.json"));
            for part in ["ferrobase.nativeAppName", &format!("\"{expected}\""), "native.app.name"] {
                assert!(warning.message.contains(part), "{part}: {}", warning.message);
            }
        }
        for wrong in [r#"{"ferrobase": {"nativeAppName": ""}}"#, r#"{"ferrobase": {"nativeAppName": 1}}"#, r#"{"ferrobase": []}"#] {
            let error = name_with(wrong).unwrap_err();
            assert_eq!(error.code(), "native_app_name", "{wrong}");
        }
    }

    #[test]
    fn an_unreadable_or_invalid_package_json_is_an_error_for_the_native_app_name() {
        let dir = ferrobase_testlog::private_tempdir();
        let app = dir.path();
        let error = native_app_name(app).unwrap_err();
        assert_eq!(error.code(), "native_app_name");
        assert!(error.to_string().starts_with("package.json: cannot be read"), "{error}");
        std::fs::write(app.join("package.json"), "{ not json").unwrap();
        let error = native_app_name(app).unwrap_err();
        assert_eq!(error.code(), "native_app_name");
        assert!(error.to_string().starts_with("package.json: not valid JSON"), "{error}");
        assert!(!error.to_string().contains(&app.display().to_string()), "no absolute path: {error}");
    }

    /// A production bundle keeps vxrn's values; a dev bundle has the development values, then phase 1 of the native
    /// shell and the marker of the module scope as its last line.
    #[test]
    fn the_prelude_has_the_values_of_its_mode() {
        let production = prelude(Platform::Ios, NativeMode::Production);
        assert!(production.contains("globalThis.__DEV__ = false;\n") && production.contains("process.env.NODE_ENV = \"production\";\n"));
        assert!(!production.contains("__ferrobase_dev__") && !production.contains(swc::MODULE_SCOPE_MARKER));
        let dev = prelude(Platform::Android, NativeMode::Dev { fast_refresh: false });
        assert!(dev.contains("globalThis.__DEV__ = true;\n") && dev.contains("process.env.NODE_ENV = \"development\";\n"));
        assert!(dev.contains("process.env.ONE_PLATFORM = \"android\";"));
        assert!(dev.contains(dev_stubs::SHELL_HEAD));
        assert_eq!(dev.trim_end().lines().last(), Some(swc::MODULE_SCOPE_MARKER));
        for text in [&production, &dev] {
            assert!(!text.contains("__DEV_VALUE__") && !text.contains("__NODE_ENV_VALUE__") && !text.contains("__PLATFORM__"));
        }
    }

    /// The ruling of 2026-12-11: the notice line of a dev bundle says development values; production is unchanged.
    #[test]
    fn the_notice_line_names_the_values_of_its_mode() {
        let production = "// Copied from vxrn 2.24.0 src/runtime/native-prelude.ts (MIT), production values.";
        let dev = "// Copied from vxrn 2.24.0 src/runtime/native-prelude.ts (MIT), development values.";
        assert_eq!(notice(NativeMode::Production), production);
        assert_eq!(notice(NativeMode::Dev { fast_refresh: true }), dev);
        assert_eq!(prelude(Platform::Ios, NativeMode::Production).lines().next(), Some(production));
        assert_eq!(prelude(Platform::Ios, NativeMode::Dev { fast_refresh: false }).lines().next(), Some(dev));
        assert_eq!(prelude(Platform::Ios, NativeMode::Dev { fast_refresh: false }).matches("Copied from vxrn").count(), 1);
    }

    #[test]
    fn the_prelude_keeps_the_notice_of_vxrn_and_has_the_platform_mark() {
        assert!(PRELUDE.lines().next().is_some_and(|line| line.contains("vxrn") && line.contains("MIT")));
        assert!(PRELUDE.contains("process.env.ONE_PLATFORM = \"__PLATFORM__\""));
    }
}
