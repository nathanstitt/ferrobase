//! Builds with Rolldown, with no Node: the server module, each package's schema bundle, the web SPA
//! and the React Native bundle; and the runtime fingerprint of an app binary for each platform.
mod absorbed;
mod after_hooks;
mod assets;
mod build_identity;
mod client_packages;
#[cfg(feature = "test-support")]
pub mod compiler_bounds;
mod css;
mod depfix;
pub mod dev;
mod diagnostic;
mod duplicates;
mod env;
mod error;
mod fingerprint;
#[cfg(feature = "test-support")]
pub mod fixture_lock;
mod help;
mod manifest_bundle;
#[cfg(feature = "test-support")]
pub mod module_order;
mod native;
mod output;
mod package_files;
mod package_imports;
mod packages_module;
mod page_ids;
mod pnpm_patches;
mod private_temp;
mod public;
mod quickjs;
mod react_compiler;
mod resolve;
mod routes;
mod schema_bundle;
mod server_module;
mod server_npm;
mod sources;
mod syntax;
mod tailwind;
mod text;
mod uniwind;
pub mod walk;
mod web;

pub use after_hooks::{after_hook_fingerprint, fingerprint_after_hooks, fingerprint_server_code};
pub use build_identity::{
    BUILD_COMMIT_ENV, CommitSource, GIT_SMALL_CAP, IdentityEnv, IdentityPackage, PACKED_REFS_CAP, SOURCE_DATE_EPOCH_ENV, git_head,
    read_build_identity,
};
pub use client_packages::{ClientNav, ClientPackage, ClientPackages, ClientSettings, ClientSlotEntry, companion_link};
pub use diagnostic::{Diagnostic, hides_text, printable};
pub use env::{BuildEnv, PUBLIC_PREFIX, process_environment};
pub use error::{
    BuildError, CrossPackageImport, ExportMissing, FailedBuild, NativeModuleReason, OptionalForm, OptionalUse, PackageImportFacts,
};
pub use fingerprint::{
    FINGERPRINT_MAX_DEPTH, FINGERPRINT_MAX_FILES, Fingerprint, InstalledPackage, NativePackage, debug_fingerprint, fingerprint,
    installed_package, update_fingerprint,
};
pub use help::{HelpRead, HelpTopic, read_help_topics};
pub use packages_module::PACKAGES_MODULE;

/// The source of `ferrobase:packages` for `packages`, the help topics `topics` (by package), the mounts of the app
/// `mounts` and the build identity `build`, for the tests of the crate.
#[cfg(feature = "test-support")]
#[doc(hidden)]
#[must_use]
pub fn packages_module_for_tests(
    packages: &[ClientPackage],
    topics: &std::collections::BTreeMap<String, Vec<HelpTopic>>,
    mounts: &PackageMounts,
    build: &ferrobase_data::BuildIdentity,
) -> String {
    packages_module::packages_module(packages, topics, mounts, build)
}

/// The source of the help module of `topic` of the package `package` (help directory `help`, image files `image_files`
/// below it), for the tests of the crate.
#[cfg(feature = "test-support")]
#[doc(hidden)]
#[must_use]
pub fn help_module_for_tests(package: &str, help: &str, topic: &HelpTopic, image_files: &[String]) -> String {
    packages_module::help_module(package, help, topic, image_files)
}
pub use manifest_bundle::{build_manifest_bundle_in, build_manifest_bundle_with_files};
pub use output::{
    BuildManifest, BuildOptions, Cancel, FORMAT_VERSION, FileEntry, ManifestError, PIPELINE_VERSION, ReactCompiler, ServerFiles,
    ServerModuleFile, ServerPackageFile, ServerStepFile, SourceMaps, no_duplicate_keys, read_manifest,
};
pub use package_files::is_package_directory;
pub use package_imports::{
    ExportsError, ImportingPackage, OPTIONAL_QUERY, PackageExports, PackageImports, import_package_name, optional_specifiers,
    parse_exports, type_entries,
};
pub use pnpm_patches::{patch_key_includes, workspace_patched_dependencies};
pub use public::public_files;
pub use quickjs::{MEMORY_LIMIT, ScriptError};
pub use react_compiler::{CompileWatch, FailedFile, FunctionDiagnostic, ReactCompilerReport, SLOW_COMPILE, SkippedFunction};
pub use resolve::{GENERATED_MARK, GENERATED_TSCONFIG, MissingSet, app_tsconfig_paths};
pub use routes::{
    CORE_PATH_FIRST_SEGMENTS, PackageMounts, RESERVED_MOUNTS, Route, RouteKind, RouteScan, package_mounts, package_mounts_of,
    route_table_module, scan_routes,
};
pub use schema_bundle::{
    USERS_FILE, build_schema_bundle, build_schema_bundle_at, build_schema_bundle_with_files, build_users_bundle_with_files,
};
pub use server_module::{
    OutputModule, SERVER_EXTENSIONS, ServerBundle, ServerBundlePackage, ServerEntries, ServerEntry, ServerPackageInput, ServerStart,
    StepModule, build_server_bundle_with_files, build_server_bundle_with_imports, has_data_steps, server_entry,
};
pub use sources::MODULE_TREE_MARKER;
pub use text::{same_generated_text, shell_word};
pub use web::{EntryCss, WebOutput, build_web, build_web_with_report, one_artifact_stub, tailwind_entry_css};

pub use native::dev::{
    BundleError, DevNative, NativeDevBundle, NativeDevOptions, NativeDevOutput, NativeTask, StyleInputs, StyleScan, UsedAssets, head_line,
    lower, lower_mapped, lower_patch, stale_style_entries, style_module_runs_first,
};
pub use native::{
    BYTECODE_VERSION, Bytecode, HERMES_COMMIT, HERMES_TAG, HermesCompiler, IosLinkSet, KnownBytecode, LinkCatalog, LinkUsage, LinkedSet,
    NATIVE_FORMAT_VERSION, NativeFingerprint, NativeManifest, NativeOptions, NativeOutput, Platform, SdkManifest, UPDATE_CREATED_AT,
    UPDATE_FORMAT, UPDATE_LAUNCH_PATH, UpdateAsset, UpdateError, UpdateManifest, UpdateMetadata, app_ios_link_set, app_link_catalog,
    asset_hash, build_native, build_native_with_report, bytecode_version, check_linked, check_update_fields, compiled_link_set,
    is_dom_component, read_native_manifest, read_native_manifest_allowing, update_id, update_id_of, update_manifest, update_manifest_json,
};

/// One's member rewrite of the iOS bundle (`native::one_members`) on the module `id` with the code `code`, against
/// One's `one-shared.native.js` at `shared`, for the tests of the crate: the new code (none when the module stays), the
/// escapes, and the modules that the new imports name.
#[doc(hidden)]
#[must_use]
pub fn one_members_rewrite_for_tests(shared: &std::path::Path, code: &str, id: &str) -> (Option<String>, Vec<String>, Vec<String>) {
    let rewritten = native::one_members::OneMembers::new(shared).rewrite(code, id);
    (rewritten.code, rewritten.escapes, rewritten.imports)
}

/// Whether One's object, against One's `one-shared.native.js` at `shared`, resolves `One.<path>` whole (the member
/// table of One's member rewrite), for the tests of the crate: the `resolves` argument of
/// [`LinkCatalog::analyze_module`].
#[doc(hidden)]
pub fn one_members_resolves_for_tests(shared: &std::path::Path) -> impl Fn(&[String]) -> bool {
    let members = native::one_members::OneMembers::new(shared);
    move |path| members.resolves(path)
}

/// The file that Rolldown's resolver, made as the web build makes it (`resolve::web_resolve_options()`, the browser
/// platform, the app as `cwd`, no tsconfig), gives for an import of `specifier` from the file `importer`, for the tests
/// of the module tree (plan 4g, fact B8). The read rule of the build is not applied.
///
/// # Errors
/// The text of the resolve error.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn web_resolve_for_tests(app: &std::path::Path, importer: &std::path::Path, specifier: &str) -> Result<std::path::PathBuf, String> {
    web_resolve_kind(app, importer, specifier, rolldown_common::ImportKind::Import)
}

/// As [`web_resolve_for_tests`], for a `require()` of `specifier`: the resolver takes the `require` condition, not
/// `import`.
///
/// # Errors
/// The text of the resolve error.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn web_require_for_tests(app: &std::path::Path, importer: &std::path::Path, specifier: &str) -> Result<std::path::PathBuf, String> {
    web_resolve_kind(app, importer, specifier, rolldown_common::ImportKind::Require)
}

#[cfg(feature = "test-support")]
fn web_resolve_kind(
    app: &std::path::Path,
    importer: &std::path::Path,
    specifier: &str,
    kind: rolldown_common::ImportKind,
) -> Result<std::path::PathBuf, String> {
    use oxc_resolver::FileSystem as _;
    let resolver = rolldown_resolver::Resolver::new(
        rolldown_fs::OsFileSystem::new(false),
        app.to_path_buf(),
        rolldown_common::Platform::Browser,
        &rolldown_common::TsConfig::Auto(false),
        resolve::web_resolve_options(),
    );
    resolver
        .resolve(Some(importer), specifier, kind, false)
        .map(|resolved| std::path::PathBuf::from(resolved.path.as_str()))
        .map_err(|error| error.to_string())
}

/// The Tailwind version that uniwind's native path of `app` compiles as (the dependency of uniwind's own
/// `@tailwindcss/node`), for the tests of the crate; `None` when the app does not list uniwind.
///
/// # Errors
///
/// As the uniwind setup of a build: uniwind or tailwindcss is missing or not the supported version, or uniwind's
/// `@tailwindcss/node` is missing or does not depend on an exact Tailwind version that the compiler supports.
#[doc(hidden)]
pub fn uniwind_native_tailwind_version_for_tests(app: &std::path::Path) -> Result<Option<String>, BuildError> {
    let Some(uniwind) = uniwind::Uniwind::detect(app)? else { return Ok(None) };
    Ok(Some(uniwind.native_tailwind_settings()?.version.to_string()))
}

/// uniwind's native style module of the app's CSS entry for `platform`, as the native build of `app` makes it (a
/// bundle in memory, plain JavaScript, not minified), for the tests of the crate.
///
/// # Errors
///
/// As the native build; `BuildError::Uniwind` when the app has no uniwind style module (it does not list uniwind).
#[doc(hidden)]
pub async fn uniwind_native_module_for_tests(app: &std::path::Path, platform: Platform) -> Result<String, BuildError> {
    let options = NativeOptions {
        platform,
        minify: false,
        bytecode: Bytecode::PlainJs,
        fingerprint: None,
        env: BuildEnv::new(),
        cancel: Cancel::new(),
        react_compiler: ReactCompiler::FromApp,
        cache: None,
        watch: CompileWatch::default(),
        known_bytecode: Vec::new(),
        schema_version: None,
    };
    native::bundle_native(app, &options, &[], &mut error::Collected::default())
        .await?
        .styles
        .ok_or_else(|| BuildError::Uniwind { reason: "the app has no uniwind style module: its package.json does not list uniwind".into() })
}

/// uniwind's native style module of the app's CSS entry for `platform`, as the first build of the native dev engine
/// makes it, for the tests of the crate.
///
/// # Errors
///
/// As `DevNative::start`; `BuildError::Uniwind` when the first build made no style module.
#[doc(hidden)]
pub async fn uniwind_native_dev_module_for_tests(app: &std::path::Path, platform: Platform) -> Result<String, BuildError> {
    let options = NativeDevOptions {
        platform,
        env: BuildEnv::new(),
        fast_refresh: false,
        react_compiler: ReactCompiler::FromApp,
        cache: None,
        maps: false,
        watch: CompileWatch::default(),
        engine: 1,
    };
    let (dev, _) = DevNative::start(app, options).await?;
    let module = dev.style_module();
    dev.close().await?;
    module.ok_or_else(|| BuildError::Uniwind { reason: "the first build of the dev engine made no uniwind style module".into() })
}

/// The checks of the text for Hermes that the native dev engine runs on the chunk of each good build (Review 9), for
/// the measurement of the cost of the end of a build.
///
/// # Errors
///
/// The error of the step for `chunk`.
#[doc(hidden)]
pub fn hermes_dev_check_for_tests(chunk: &str) -> Result<(), BuildError> {
    native::swc::hermes_dev_check(chunk, native::swc::HermesText::Chunk)
}

/// The Hermes bytecode step of the native build on the plain JavaScript `js`, with no cancel, for the tests of the
/// compiler's error text.
///
/// # Errors
///
/// The errors of the step.
#[doc(hidden)]
pub async fn hermes_compile_for_tests(compiler: &HermesCompiler, js: &std::path::Path, out: &std::path::Path) -> Result<(), BuildError> {
    native::hermes::compile(compiler, js, out, &Cancel::new()).await
}

/// The two style steps of the end of a native dev build, for a measurement: the time to make uniwind's native style
/// module of the CSS entry `entry` (Tailwind and uniwind's build code), and the time of the check that the start of a
/// task runs to keep a module (a class scan and a read of each stylesheet, Review 11).
///
/// # Errors
///
/// `BuildError::Uniwind` when the app has no uniwind, and the errors of the module.
#[doc(hidden)]
pub async fn native_dev_style_costs_for_tests(
    app: &std::path::Path,
    entry: &std::path::Path,
    platform: Platform,
) -> Result<(std::time::Duration, std::time::Duration), BuildError> {
    let uniwind = uniwind::Uniwind::detect(app)?.ok_or_else(|| BuildError::Uniwind { reason: "the app has no uniwind".into() })?;
    let started = std::time::Instant::now();
    let styles = uniwind.native_module(app, entry, platform, uniwind::StyleMode::Dev { hot: false }).await?;
    let made = started.elapsed();
    let started = std::time::Instant::now();
    let current = styles.still_current();
    let checked = started.elapsed();
    if !current {
        return Err(BuildError::Uniwind { reason: "the module is not current right after it was made".into() });
    }
    Ok((made, checked))
}

pub use uniwind::native_resolve::UniwindResolutions;

/// uniwind's `SUPPORTED_COMPONENTS`, as the native build's resolver rules hold it, for the tests of the crate.
#[doc(hidden)]
#[must_use]
pub fn uniwind_components_for_tests() -> &'static [&'static str] {
    uniwind::native_resolve::SUPPORTED_COMPONENTS
}

/// The requests that uniwind's resolver rules changed and kept in the native build of `app` for `platform` (a bundle
/// in memory, plain JavaScript, not minified), for the tests of the crate. Both lists are empty when the app does not
/// list uniwind. `react_compiler` is the React Compiler option of the build.
///
/// # Errors
///
/// As the native build.
#[doc(hidden)]
pub async fn uniwind_resolutions_for_tests(
    app: &std::path::Path,
    platform: Platform,
    react_compiler: ReactCompiler,
) -> Result<UniwindResolutions, BuildError> {
    let options = NativeOptions {
        platform,
        minify: false,
        bytecode: Bytecode::PlainJs,
        fingerprint: None,
        env: BuildEnv::new(),
        cancel: Cancel::new(),
        react_compiler,
        cache: None,
        watch: CompileWatch::default(),
        known_bytecode: Vec::new(),
        schema_version: None,
    };
    Ok(native::bundle_native(app, &options, &[], &mut error::Collected::default()).await?.uniwind_resolutions)
}

/// The Lightning CSS AST of `code` as JSON in the form of uniwind's `lightningcss` npm package, as uniwind's native
/// style compiler gets it from `__parseCss`, for the tests of the crate.
///
/// # Errors
///
/// The text of Lightning CSS's error when `code` does not parse, or the kind of an AST node that the conversion
/// does not know.
#[doc(hidden)]
pub fn css_ast_npm_form_for_tests(code: &str) -> Result<String, String> {
    uniwind::parse_css_npm_form(code)
}

/// One's dependency patches as the build applies them to the module `id` (an absolute path), for the
/// tests of the crate: of the native build when `native`, else of the web build. `None` when no patch
/// changes the module.
///
/// # Errors
///
/// A `BuildError::StalePatch` when a file that a patch must change does not hold the patch's anchor.
#[doc(hidden)]
pub fn depfix_for_tests(native: bool, id: &str, code: &str) -> Result<Option<String>, BuildError> {
    let target = if native { depfix::Target::Native } else { depfix::Target::Web };
    depfix::apply(target, id, code)
}

/// Compares One's patch list (the text of `vxrn/src/patches/builtInDepPatches.ts`) with the reviewed
/// `lock` (`module<TAB>hash<TAB>lines` lines; `#` starts a comment). One line for each entry that One
/// added, removed or changed; empty when there is no drift.
#[doc(hidden)]
#[must_use]
pub fn one_patch_drift(builtin_dep_patches_ts: &str, lock: &str) -> Vec<String> {
    depfix::drift(builtin_dep_patches_ts, lock)
}

/// The app of [`native_module_for_tests`]: its module ids are absolute paths, and the build names a module as the app
/// `/a` shows it (`/a/node_modules/x/y.js` is `node_modules/x/y.js`).
const TEST_APP: &str = "/a";

/// The SWC transforms that the native build runs on the module `id` (the class-field rule of a plain script of
/// `node_modules`, the codegen of a spec, the Flow strip, the worklets transform with `worklets_version`), for the
/// tests of the crate, in the app `/a`. `None` when none applies. The file in an error is `id` as that app shows it.
///
/// # Errors
///
/// A `BuildError::NativeTransform` of the step that failed.
///
/// The module is not app or package source of a client package (no package is known), so a plain script of
/// `node_modules` gets the class-field rule.
#[doc(hidden)]
pub fn native_module_for_tests(id: &str, code: &str, worklets_version: Option<&str>) -> Result<Option<String>, BuildError> {
    native::module_transforms(id, code, worklets_version, false, || {
        sources::display(std::path::Path::new(TEST_APP), std::path::Path::new(id))
    })
}

/// The results of a script with the Oxc pre-check and with the SWC path alone ([`precheck_comparison_for_tests`]).
#[doc(hidden)]
#[derive(Debug)]
pub struct PrecheckComparison {
    /// A plain script of `node_modules` (`.js .jsx .mjs .cjs`, as the app shows it) that the rules of the name, the
    /// `@flow` comment and the Flow spec do not take.
    pub in_scope: bool,
    /// The pre-check clears the Flow parse.
    pub cleared_flow: bool,
    /// The pre-check clears the class-field rule.
    pub cleared_fields: bool,
    /// With the pre-check: the native build's SWC transforms (no worklets), and the web build's Flow decision (`Debug`).
    pub with_precheck: (String, String),
    /// The same with the SWC path alone.
    pub swc_only: (String, String),
}

/// The native build's SWC transforms (no worklets) and the web build's Flow decision on the module `id` (an absolute
/// path) of the app `app`, with the Oxc pre-check and with the SWC path alone, for the corpus test of the crate.
#[doc(hidden)]
#[must_use]
pub fn precheck_comparison_for_tests(app: &std::path::Path, id: &str, code: &str) -> PrecheckComparison {
    use native::precheck::ScriptText;
    let file = || sources::display(app, std::path::Path::new(id));
    let results = |script: &ScriptText<'_>| {
        let native = native::module_transforms_of(id, script, None, false, file);
        let web = native::swc::needs_flow_strip_on_web(id, script, file);
        (format!("{native:?}"), format!("{web:?}"))
    };
    let script = ScriptText::new(code);
    let with_precheck = results(&script);
    let swc_only = results(&ScriptText::without_precheck(code));
    PrecheckComparison {
        in_scope: native::is_precheck_scope(id, code, &file()),
        cleared_flow: script.clears_flow(),
        cleared_fields: script.clears_fields(),
        with_precheck,
        swc_only,
    }
}

/// The transforms of the native build on the source of the module `id` (an absolute path) of the app `app` (a
/// canonical directory), with the React Compiler step on: the compiler, the codegen of a spec, the Flow strip, the
/// worklets transform with `worklets_version`; and the step's report. The module text is `None` when no step
/// changed it. For the tests of the crate.
///
/// # Errors
///
/// A `BuildError::NativeTransform` of the step that failed, and a `BuildError::Io` when `<app>/packages`
/// cannot be read.
#[doc(hidden)]
pub fn native_source_transforms_for_tests(
    app: &std::path::Path,
    id: &str,
    code: &str,
    worklets_version: Option<&str>,
) -> Result<(Option<String>, ReactCompilerReport), BuildError> {
    let step = react_compiler::Step::new(app, false, react_compiler::Build::Native, None)?;
    let is_source = react_compiler::is_source(app, &react_compiler::source_packages(app, &[])?, id);
    let file = || sources::display(app, std::path::Path::new(id));
    let code = native::source_transforms(Some(&step), id, code, worklets_version, is_source, file)?;
    Ok((code, step.finish().0))
}

/// The compiler stage of the native build alone (the `'worklet'` directives when `worklets_version` is given, then
/// React Compiler) on the module `id` of the app `app` (a canonical directory), and the step's report. `None` when
/// the compiler changed nothing. For the tests of the crate.
///
/// # Errors
///
/// A `BuildError::NativeTransform` of the directive step, and a `BuildError::Io` when `<app>/packages` cannot be
/// read.
#[doc(hidden)]
pub fn native_compile_for_tests(
    app: &std::path::Path,
    id: &str,
    code: &str,
    worklets_version: Option<&str>,
) -> Result<(Option<String>, ReactCompilerReport), BuildError> {
    let step = react_compiler::Step::new(app, false, react_compiler::Build::Native, None)?;
    let module = native::compile(Some(&step), id, code, worklets_version, || sources::display(app, std::path::Path::new(id)))?;
    Ok((module.map(|module| module.code), step.finish().0))
}

/// The `'worklet'` directives that the native build writes before React Compiler, for the tests of the crate.
///
/// # Errors
///
/// A `BuildError::NativeTransform` when `code` does not parse.
#[doc(hidden)]
pub fn worklet_directives_for_tests(id: &str, code: &str) -> Result<Option<String>, BuildError> {
    Ok(native::swc::worklet_directives(id, id, code)?.map(|(marked, _)| marked))
}

/// The view-config codegen of the native build, for the tests of the crate. `id` names the file in an
/// error, and its extension gives the syntax (TypeScript, else Flow).
///
/// # Errors
///
/// A `BuildError::NativeTransform` when `code` does not parse or has no view config.
#[doc(hidden)]
pub fn codegen_for_tests(id: &str, code: &str) -> Result<String, BuildError> {
    native::swc::codegen(id, code)
}

/// The text of one SWC step of the native build in its production form and in the form that also gives a map (fact N6),
/// for the tests of the crate: `step` is `flow-strip`, `codegen` (with the Flow strip for a Flow spec, as the build
/// does), `worklets` (with `worklets_version`), `flow-worklets` (the Flow strip, then the worklets transform), or
/// `class-fields` (the class-field rule of a plain script of `node_modules`; the text unchanged when it removes nothing).
///
/// # Errors
///
/// The error of the production form, then of the mapped form; a `BuildError::NativeTransform` for another `step`.
#[doc(hidden)]
pub fn native_step_texts_for_tests(step: &str, id: &str, code: &str, worklets_version: &str) -> Result<(String, String), BuildError> {
    use native::swc;
    match step {
        "flow-strip" => Ok((swc::strip_flow(id, code)?, swc::strip_flow_mapped(id, code)?.code)),
        "codegen" if swc::is_flow_spec(id) => {
            Ok((swc::codegen_and_strip_flow(id, code)?, swc::codegen_and_strip_flow_mapped(id, code)?.code))
        }
        "codegen" => Ok((swc::codegen(id, code)?, swc::codegen_mapped(id, code)?.code)),
        "worklets" => Ok((swc::worklets(id, code, worklets_version)?, swc::worklets_mapped(id, code, worklets_version)?.code)),
        // The class-field rule of a plain script of `node_modules` (`id` is an absolute path in the app `/a`).
        "class-fields" => {
            let file = sources::display(std::path::Path::new(TEST_APP), std::path::Path::new(id));
            let text = |maps| {
                swc::strip_untyped_fields(id, &file, &native::precheck::ScriptText::new(code), maps)
                    .map(|stepped| stepped.map_or_else(|| code.to_string(), |s| s.code))
            };
            Ok((text(false)?, text(true)?))
        }
        // The Flow strip, then the worklets transform, as the build runs them on a Flow file that is not a spec.
        "flow-worklets" => Ok((
            native::native_transforms(id, code, false, true, Some(worklets_version))?,
            native::native_transforms_mapped(id, code, false, true, Some(worklets_version))?.code,
        )),
        other => Err(BuildError::NativeTransform { step: "test", file: id.to_string(), reason: format!("no step {other}") }),
    }
}

/// Parses a spec as the codegen does and prints it with the same printer, with no transform, for the
/// tests of the crate.
///
/// # Errors
///
/// A `BuildError::NativeTransform` when `code` does not parse.
#[doc(hidden)]
pub fn reprint_for_tests(id: &str, code: &str) -> Result<String, BuildError> {
    native::swc::reprint(id, code)
}

/// Whether the native build runs the view-config codegen on a module, for the tests of the crate.
#[doc(hidden)]
#[must_use]
pub fn is_codegen_spec_for_tests(id: &str, code: &str) -> bool {
    native::swc::is_codegen_spec(id, code)
}

/// The Flow strip of the native build, for the tests of the crate. `id` names the file in an error.
///
/// # Errors
///
/// A `BuildError::NativeTransform` when `code` does not parse.
#[doc(hidden)]
pub fn strip_flow_for_tests(id: &str, code: &str) -> Result<String, BuildError> {
    native::swc::strip_flow(id, code)
}

/// The import and export-from sources that stay after the Flow strip of the native build, in order, for the tests
/// of the crate.
///
/// # Errors
///
/// A `BuildError::NativeTransform` when `code` does not parse.
#[doc(hidden)]
pub fn flow_strip_sources_for_tests(id: &str, code: &str) -> Result<Vec<String>, BuildError> {
    native::swc::flow_strip_sources(id, code)
}

/// The worklets transform of the native build, for the tests of the crate. `plugin_version` is the
/// version of `react-native-worklets`.
///
/// # Errors
///
/// A `BuildError::NativeTransform` when `code` does not parse or the transform reports an error.
#[doc(hidden)]
pub fn worklets_for_tests(id: &str, code: &str, plugin_version: &str) -> Result<String, BuildError> {
    native::swc::worklets(id, code, plugin_version)
}

/// Whether the native build runs the worklets transform on a module, for the tests of the crate.
#[doc(hidden)]
#[must_use]
pub fn needs_worklets_for_tests(id: &str, code: &str) -> bool {
    native::swc::needs_worklets(id, code)
}

/// The block-scoping lowering of the native build, for the tests of the crate.
///
/// # Errors
///
/// A `BuildError::NativeTransform` when `code` does not parse.
#[doc(hidden)]
pub fn lower_block_scoping_for_tests(code: &str, minify: bool) -> Result<String, BuildError> {
    native::swc::lower_block_scoping(code, minify)
}

/// Whether the React Compiler step of a build of `app` compiles the module `id` (an absolute path, as Rolldown
/// gives it), whose text is read from the file, for the tests of the crate.
///
/// # Errors
///
/// A `BuildError::AppDir` when `app` cannot be made canonical, and a `BuildError::Io` when the file or
/// `<app>/packages` cannot be read.
#[doc(hidden)]
pub fn react_compiler_wants_for_tests(app: &std::path::Path, id: &str) -> Result<bool, BuildError> {
    let app = app.canonicalize().map_err(|source| BuildError::AppDir { path: app.to_path_buf(), source })?;
    let step = react_compiler::Step::new(&app, false, react_compiler::Build::Web, None)?;
    let file = web::split_query(id).0;
    let code = std::fs::read_to_string(file).map_err(error::io("read", file))?;
    Ok(step.wants(id, &code))
}

/// The options text of the React Compiler step of the native build (`native`) or of the web build, for the tests
/// of the crate.
#[doc(hidden)]
#[must_use]
pub fn react_compiler_options_for_tests(native: bool) -> String {
    let build = if native { react_compiler::Build::Native } else { react_compiler::Build::Web };
    react_compiler::ReactCompilerReport { state: "on".into(), ..Default::default() }.id_text(build)
}

/// The version of the React Compiler step's code in a cache key (`STEP_VERSION`), for the test that records the hash
/// of that code for each version.
#[doc(hidden)]
#[must_use]
pub fn react_compiler_step_version_for_tests() -> u32 {
    react_compiler::cache::STEP_VERSION
}
