//! The web SPA build of a One app (onestack.dev), ported from the Vite build that One runs.
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use rolldown::{
    Bundler, BundlerOptions, BundlerTransformOptions, ChunkFilenamesOutputOption, DevModeOptions, Either, ExperimentalOptions, InputItem,
    JsxOptions, OutputFormat, Platform, RawMinifyOptions, SourceMapPathTransform, SourceMapType,
    plugin::{
        __inner::Pluginable, HookBuildEndArgs, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookNoopReturn, HookResolveIdArgs,
        HookResolveIdOutput, HookResolveIdReturn, HookTransformArgs, HookTransformAstArgs, HookTransformAstReturn, HookTransformOutput,
        HookTransformOutputMap, HookTransformReturn, HookUsage, Plugin, PluginContext, PluginContextResolveOptions,
        SharedLoadPluginContext, SharedTransformPluginContext,
    },
};
use rolldown_common::{Output, ResolvedId, RollupPreRenderedChunk, TsConfig};
use rolldown_error::{BuildDiagnostic, DiagnosticOptions};

use tracing::Instrument;

use crate::absorbed::{AbsorbedAliases, Side};
use crate::assets::{AssetSink, CODE_EXTENSIONS, extension, is_asset_extension};
use crate::client_packages::{ByName, ClientOwners, ClientPackage, ClientRefusal, check_client_packages};
use crate::css;
use crate::depfix;
use crate::dev::preamble::{FOOTER, jsx_options};
use crate::diagnostic::{Diagnostic, locate_specifier};
use crate::duplicates;
use crate::env::{ClientTarget, DefinedNames, EnvMode, EnvReport, PublicEnv, client_defines, scan_env_uses};
use crate::error::{BuildError, Collected, FailedBuild, io};
use crate::output::{BuildManifest, BuildOptions, Destination, ManifestParts, ServerFiles, SourceMaps, write_manifest};
use crate::package_imports::Judged;
use crate::packages_module::{FileRefusal, PackageIds, PackagesModules, Step as PackagesStep};
use crate::public::copy_public;
use crate::react_compiler::{
    Build, CompileWatch, ReactCompilerReport, Setting, Step, cache::Cache, is_source, off_report, source_packages,
};
use crate::resolve::{MissingImports, Tsconfig, explain_unresolved, failed_import_reads, web_resolve_options};
use crate::routes::{EntryRefusal, RouteKind, RouteMounts, RouteScan, chunk_name, route_table_files, route_table_module, scan_routes_with};
use crate::sources::{Refusal, check_read, check_script, display, is_hidden_without_extension, path_from};
use crate::tailwind::{self, TAILWIND_VERSION, check_version};
use crate::uniwind::Uniwind;

const ENTRY: &str = "virtual:one-entry";
const ENTRY_RESOLVED: &str = "\0virtual:one-entry";

/// What a web build wrote, relative to the output directory, and what Rolldown warned about.
///
/// `files` lists every written file once; the other lists are subsets of it.
#[derive(Debug, Default)]
pub struct WebOutput {
    /// The files written, sorted, with `/` as separator.
    pub files: Vec<String>,
    /// The stylesheets in link order, as paths relative to the output (`assets/app-<hash>.css`); all of them
    /// are in `files`. Part 5a writes none (no CSS import) or one: all the app's CSS in import order.
    pub stylesheets: Vec<String>,
    /// The files copied from `public/`, as paths relative to the output, sorted; all of them are in `files`.
    pub public_files: Vec<String>,
    /// The warnings that do not stop the build: Rolldown's, the route scan's, the env check's, the
    /// stylesheets' and `vite_config_ignored`. Each has a stable code and, when known, its place.
    pub warnings: Vec<Diagnostic>,
    /// The public env values that the bundle defines, `(name, value)`, sorted by name. The build id hashes them.
    pub public_env: Vec<(String, String)>,
    /// The manifest, as written to `build.json`.
    pub manifest: BuildManifest,
    /// What React Compiler did.
    pub react_compiler: ReactCompilerReport,
}

/// The module that One's own server sends for a route artifact that does not exist
/// (`one/src/server/oneServe.ts`, the `app.get('*')` handler, from line 1003), or `None` for any
/// other path.
///
/// On link intent One's client imports, for the target URL, `/assets/<url>_<key>_preload.js`,
/// `<url>_<key>_preload_css.js` and `<url>_<key>_vxrn_loader.js` (`one/src/router/router.ts`,
/// `doPreload`, line 895). `<url>` is the URL that the link opens (`/notes/7` → `notes_7`; `_` in it
/// is `__`, `one/src/utils/cleanUrl.ts`) and `<key>` is One's `CACHE_KEY`, a random number that the
/// client makes at start when `ONE_CACHE_KEY` is not set (`one/src/constants.ts`, line 37). Both are
/// known only at run time, so a build cannot write these files and the server answers them by
/// pattern, as One's server does: `_<digits>_preload.js` gets an empty module,
/// `_<digits>_preload_css.js` gets `export default Promise.resolve()`, and any name that ends with
/// `_vxrn_loader.js` gets a loader that returns `undefined` (an SPA has no loaders). One's patterns
/// apply to the path anywhere; this one takes only paths under `/assets/`, where the client asks.
#[must_use]
pub fn one_artifact_stub(url_path: &str) -> Option<&'static str> {
    let name = url_path.strip_prefix("/assets/")?;
    let numbered = |suffix: &str| {
        name.strip_suffix(suffix)
            .and_then(|rest| rest.rsplit_once('_'))
            .is_some_and(|(_, digits)| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
    };
    if numbered("_preload.js") {
        Some("")
    } else if numbered("_preload_css.js") {
        Some("export default Promise.resolve()")
    } else if name.ends_with("_vxrn_loader.js") {
        Some("export function loader() { return undefined }")
    } else {
        None
    }
}

fn json_string(text: &str) -> String {
    serde_json::to_string(text).expect("a string always serializes")
}

/// The JSON text `text` as a JavaScript module, as Rolldown makes it in a production build: the value as the default
/// export, and each non-empty key of an object as a named export (a string name when the key is no identifier).
/// `JSON.parse` keeps a key such as `__proto__` an own property.
fn json_module(text: &str) -> Result<String, serde_json::Error> {
    let value: serde_json::Value = ferrobase_json::from_str(text)?;
    let mut code = format!("const json = JSON.parse({});\nexport default json;\n", json_string(&value.to_string()));
    if let serde_json::Value::Object(map) = &value {
        for (index, key) in map.keys().enumerate().filter(|(_, key)| !key.is_empty() && *key != "default") {
            let key = json_string(key);
            code.push_str(&format!("const key{index} = json[{key}];\nexport {{ key{index} as {key} }};\n"));
        }
    }
    Ok(code)
}

/// `ONE_APP_NAME` is the `name` of `<app>/package.json`; without it, the fixed name `app`. The name of the app
/// directory is not used: it differs from machine to machine, and the output must not.
pub(crate) fn app_name(app: &Path) -> String {
    let from_package = std::fs::read_to_string(app.join("package.json"))
        .ok()
        .and_then(|text| ferrobase_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|json| json.get("name").and_then(|n| n.as_str()).map(String::from));
    from_package.unwrap_or_else(|| "app".to_string())
}

/// The web plugin: One's entry, the read rule, the server-code guard, the CSS stubs, the assets, the env checks and
/// React Compiler.
#[derive(Debug)]
pub(crate) struct OneEntryPlugin {
    app: PathBuf,
    /// The app's server code by canonical path (`crate::server_module::ServerCode`).
    server_code: crate::server_module::ServerCode,
    /// The app's uniwind setup, when it lists uniwind: its resolver rule and its `config.js` suffix apply.
    uniwind: Option<Uniwind>,
    /// The route table: the dev build replaces it when the routes change.
    routes: Arc<Mutex<RouteState>>,
    /// The assets of this build, imported from code.
    assets: Arc<AssetSink>,
    /// The CSS files that code imports (ids, as Rolldown resolved them), each loaded as an empty module.
    css_files: Arc<Mutex<BTreeSet<String>>>,
    /// The modules that the `transform` hook saw, relative to the app.
    transformed: Arc<Mutex<BTreeSet<String>>>,
    /// The CSS files in import order, set when the module graph is complete.
    css_order: Arc<Mutex<Vec<String>>>,
    /// The imports that this version refuses (styles, queries, file types), with the key to sort them by.
    unsupported: Arc<Mutex<Vec<(String, BuildError)>>>,
    /// The imports of server code that were refused: `(importer relative to the app, import as written, import chain)`.
    refused: Arc<Mutex<Vec<Refused>>>,
    /// The app's tsconfig, for the message of an import that does not resolve.
    tsconfig: Option<Tsconfig>,
    /// The modules that `transform` judged for a duplicate declaration on their loaded text (NB-2, R1).
    judged: Arc<duplicates::Judged>,
    /// The package entry of a tsconfig alias to a package directory (G47), when the app has a tsconfig.
    alias_entries: Option<crate::resolve::AliasEntries>,
    /// One line for each import of app code that did not resolve.
    unresolved: Arc<Mutex<Vec<Diagnostic>>>,
    /// The names that the define list gives a value.
    defined: DefinedNames,
    /// What app code uses of `process.env` and `import.meta.env`.
    env_report: Arc<Mutex<EnvReport>>,
    /// The React Compiler step, when the setting is on.
    react_compiler: Option<Arc<Step>>,
    /// The version of the app's `react-native-worklets`, when it has the package: the worklets transform runs.
    worklets_version: Option<String>,
    /// Whether the build makes source maps: the transform hook then gives the map of its steps.
    maps: bool,
    /// The kind of the build.
    mode: Mode,
    /// What each import resolved to (see [`Resolutions`]).
    resolved: Arc<Mutex<Resolutions>>,
    /// In dev mode, what each failed import of app code would read ([`PluginState::missing`]).
    missing: Arc<Mutex<MissingImports>>,
    /// In dev mode, the ids of the modules that the `load` hook saw since the dev build last took the set.
    loaded: Arc<Mutex<BTreeSet<String>>>,
    /// The package roots of the app, for the source test of React Compiler (`react_compiler::is_source`), which also
    /// picks the modules that get the dev footer and the modules that keep their class fields.
    sources: BTreeMap<PathBuf, String>,
    /// With Fast Refresh: the `runtime.js` of `react-refresh` (`preamble::refresh_runtime`), which the refresh script
    /// holds. `None`: no footer.
    refresh_runtime: Option<PathBuf>,
    /// The roots of the packages of which the build has one copy (the backstop of the one-copy rule).
    one_copy: crate::sources::OneCopyRoots,
    /// The packages that One absorbs and the app does not list, each with the web entry of One's copy.
    absorbed: AbsorbedAliases,
    /// The member check of the imports by npm name (spec 14.4.4): this build's own, as Rolldown gives only a warning.
    members: crate::package_imports::MemberCheck,
}

impl OneEntryPlugin {
    /// The edits of the `transform` hook after the compiler step and the worklets transform, for a module that neither
    /// changed (`code` is the text after One's dependency patches, `patched` those patches): uniwind's suffix, or the
    /// port of `one:remove-server-from-client`, or the patches. `None`: the module stays as it is.
    ///
    /// Each edit returns `map: null`, never an omitted map: Rolldown takes an omitted map as a broken one, and the module
    /// then has no mappings at all (fact U9, group 3 fixes).
    fn edit(&self, id: &str, code: &str, patched: Option<&str>) -> Option<HookTransformOutput> {
        let output = |code: String| HookTransformOutput { code: Some(code), map: HookTransformOutputMap::Null, ..Default::default() };
        // The patches of the web (`depfix`) change no line count: an export after the last line, or a field
        // declaration in place, which moves the columns of that line only.
        self.edit_text(id, code).or_else(|| patched.map(str::to_string)).map(output)
    }

    /// Uniwind's suffix or the port of `one:remove-server-from-client` on the text `code` of the module `id`, or `None`
    /// when neither applies. Neither edit moves a position, so the map of an earlier step stays true.
    fn edit_text(&self, id: &str, code: &str) -> Option<String> {
        if let Some(suffix) = self.uniwind.as_ref().and_then(|u| u.config_suffix(id)) {
            // The suffix follows the last line: no position moves.
            return Some(format!("{code}{suffix}"));
        }
        const SERVER_IMPORT: &str = "import { AsyncLocalStorage } from \"node:async_hooks\"";
        if !id.contains("one-server-only") || !code.contains(SERVER_IMPORT) {
            return None;
        }
        // The class takes the place of the import, padded to its length, so no position moves.
        Some(code.replace(SERVER_IMPORT, &format!("{:<width$}", "class AsyncLocalStorage {}", width = SERVER_IMPORT.len())))
    }

    /// Whether Fast Refresh is on: the footer (the refresh transform is an option of the build; the refresh runtime is
    /// in the refresh script of the dev page, not in the build).
    fn fast_refresh(&self) -> bool {
        self.refresh_runtime.is_some()
    }

    /// Whether `id` is a file of the root layout (see [`RouteState::root_layouts`]).
    fn is_root_layout(&self, id: &str) -> bool {
        self.routes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).root_layouts.contains(id)
    }
}

/// What each import of each module resolved to: importer id, then the specifier as written, then the module id. The
/// import chain of `server_code_imported` reads it in each mode ([`import_chain`]); the dev build also finds the importer
/// of a missing export with it.
pub(crate) type Resolutions = std::collections::HashMap<String, BTreeMap<String, String>>;

/// The module ids of an import chain in `resolved` from a root (a module that no recorded import reaches) to
/// `importer`, both included. A module reaches the graph only by an import that resolved before it, so the chain is whole
/// when a hook refuses an import of `importer`. The roots are ranked: `entry` first, then a dev lazy proxy (the engine
/// makes it for a dynamic import, so no import of it is recorded), then any other root. A dev file that lost its last
/// importer keeps its old edges and is such an other root, so it starts the chain only when nothing better does. Of two
/// roots of one rank the shorter chain wins, then the root first in byte order, so the chain of one graph is always the
/// same. Just `importer` when no recorded import reaches it, also in a cycle that no root reaches.
pub(crate) fn import_chain(resolved: &Resolutions, entry: &str, importer: &str) -> Vec<String> {
    let mut importers: std::collections::HashMap<&str, BTreeSet<&str>> = std::collections::HashMap::new();
    for (from, imports) in resolved {
        for id in imports.values() {
            if id != from {
                importers.entry(id.as_str()).or_default().insert(from.as_str());
            }
        }
    }
    let rank = |module: &str| -> u8 {
        if module == entry {
            0
        } else if module.ends_with(rolldown_common::LAZY_PROXY_QUERY) {
            1
        } else {
            2
        }
    };
    // A walk back from `importer`, one level at a time: each module keeps the next module of its chain, and each root is
    // a candidate (rank, depth, id).
    let mut next_of: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
    let mut queue = std::collections::VecDeque::from([(importer, 0_usize)]);
    let mut best: Option<(u8, usize, &str)> = None;
    while let Some((module, depth)) = queue.pop_front() {
        let Some(from) = importers.get(module) else {
            let candidate = (rank(module), depth, module);
            best = Some(best.map_or(candidate, |old| old.min(candidate)));
            continue;
        };
        for parent in from {
            if *parent != importer && !next_of.contains_key(parent) {
                next_of.insert(parent, module);
                queue.push_back((parent, depth + 1));
            }
        }
    }
    let Some((_, _, mut module)) = best else { return vec![importer.to_string()] };
    let mut chain = vec![module.to_string()];
    while let Some(next) = next_of.get(module) {
        module = next;
        chain.push(module.to_string());
    }
    chain
}

/// A refused import of server code: the importer as an error names it, the import as written, the import chain and the
/// hint (`BuildError::ServerCodeImported`).
pub(crate) type Refused = (String, String, Vec<String>, Option<Box<str>>);

/// The hint of a refused import whose target is the module `target` (`None`: `ferrobase:server`), from the guard.
pub(crate) fn refused_hint(server_code: &crate::server_module::ServerCode, target: Option<&str>) -> Option<Box<str>> {
    let file = split_query(target?).0;
    let canonical = Path::new(file).canonicalize().unwrap_or_else(|_| PathBuf::from(file));
    server_code.inline_type_hint(&canonical).map(Box::from)
}

/// The virtual module that the server build gives to the hook files.
pub(crate) const SERVER_MODULE: &str = "ferrobase:server";

/// The importer of an error of the `load` hook, which knows no importer.
pub(crate) const NO_IMPORTER: &str = "(no importer)";

impl OneEntryPlugin {
    /// Records that `specifier` of `importer` resolved to the module `id` ([`Resolutions`]), and in dev mode removes the
    /// record of its failure.
    fn record(&self, importer: &str, specifier: &str, id: &str) {
        self.resolved
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(importer.to_string())
            .or_default()
            .insert(specifier.to_string(), id.to_string());
        self.forget_failure(importer, specifier);
    }

    /// In dev mode, records what the failed import `specifier` of `importer` (app code) would read (plan nb-g40, R2).
    fn record_failure(&self, ctx: &PluginContext, importer: &str, specifier: &str) {
        if matches!(self.mode, Mode::Dev { .. }) {
            let resolver = ctx.resolver().clone_default_resolver();
            // The paths and the bounds in one form, the canonical one that the watcher reports (R5): the id of a route
            // file of a linked package is its link path.
            let file = crate::resolve::canonical_importer(importer);
            let owner = self.routes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).owners.dir_of(&file);
            let (paths, roots) =
                failed_import_reads(&self.app, self.tsconfig.as_ref(), &file, specifier, resolver.options(), owner.as_deref());
            self.missing.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(importer, specifier, paths, roots);
        }
    }

    /// In dev mode, records what the `ferrobase:packages/file/…` id `specifier` of `importer` would read in the package
    /// directory `dir` (canonical) when it did not resolve (a settings component that a manifest names): a new file
    /// there can repair it.
    fn record_file_failure(&self, ctx: &PluginContext, importer: &str, specifier: &str, dir: &Path, path: &str) {
        if matches!(self.mode, Mode::Dev { .. }) {
            let resolver = ctx.resolver().clone_default_resolver();
            let paths = crate::resolve::package_file_reads(dir, path, resolver.options());
            self.missing.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(importer, specifier, paths, []);
        }
    }

    /// In dev mode, the import `specifier` of `importer` resolved: a record of its failure goes.
    fn forget_failure(&self, importer: &str, specifier: &str) {
        if matches!(self.mode, Mode::Dev { .. }) {
            self.missing.lock().unwrap_or_else(std::sync::PoisonError::into_inner).resolved(importer, specifier);
        }
    }

    /// Refuses the import `specifier` of the module `importer`, which resolved to the server file `target` (`None`: the
    /// import names `ferrobase:server`).
    fn refuse(&self, importer: &str, specifier: &str, target: Option<&str>) -> anyhow::Error {
        self.refuse_as(display_name(&self.app, Path::new(importer)), Some(importer), specifier, target)
    }

    /// As `refuse`, for an importer that has a name already: the entry and the `load` hook (no module of the graph,
    /// `importer_id` `None`, no chain), a virtual module, or a file whose name the map gives.
    fn refuse_as(&self, importer: String, importer_id: Option<&str>, specifier: &str, target: Option<&str>) -> anyhow::Error {
        let chain = importer_id.map_or_else(Vec::new, |id| self.chain_to(id, specifier, target));
        let hint = refused_hint(&self.server_code, target);
        let error = BuildError::ServerCodeImported {
            importer: importer.clone(),
            import: specifier.to_string(),
            chain: chain.clone(),
            hint: hint.clone(),
        };
        self.refused.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((importer, specifier.to_string(), chain, hint));
        anyhow::anyhow!(error)
    }

    /// The import chain of a refused import of `importer`: the names of the modules from the start of the graph to it
    /// ([`import_chain`]; virtual modules left out), then the server file `target` or the import as written.
    fn chain_to(&self, importer: &str, specifier: &str, target: Option<&str>) -> Vec<String> {
        let ids = import_chain(&self.resolved.lock().unwrap_or_else(std::sync::PoisonError::into_inner), ENTRY_RESOLVED, importer);
        let mut chain: Vec<String> = ids.iter().filter(|id| !id.starts_with('\0')).map(|id| self.load_name(id)).collect();
        chain.push(target.map_or_else(|| specifier.to_string(), |file| self.load_name(file)));
        // A dev lazy proxy has the name of its file: the two are one step.
        chain.dedup();
        chain
    }

    /// See [`RouteState::lazy_route_file`].
    fn lazy_route_file(&self, importer: &str, specifier: &str) -> Option<String> {
        self.routes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).lazy_route_file(&self.app, importer, specifier)
    }

    /// The module id of the route file `file` that the entry imports: the server-code guard first, then the rule of
    /// place of the file's kind (`RouteMounts::check`).
    fn entry_target(&self, file: &str) -> Result<String, anyhow::Error> {
        let checked = self
            .routes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mounts
            .check(&self.app, file, |id| self.is_server_file(id));
        checked.map_err(|refusal| match refusal {
            EntryRefusal::Server => self.refuse_as(ENTRY.to_string(), None, file, None),
            EntryRefusal::Outside(reason) => self.refused_file_as(ENTRY.to_string(), file, Refusal { path: file.to_string(), reason }),
        })
    }

    /// Records an import that this version does not support and makes the hook fail.
    fn unsupported(&self, importer: &str, specifier: &str, reason: &str) -> anyhow::Error {
        let importer = display_name(&self.app, Path::new(importer));
        let error = BuildError::UnsupportedImport { importer: importer.clone(), import: specifier.to_string(), reason: reason.to_string() };
        let message = error.to_string();
        self.unsupported.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((format!("{importer}\0{specifier}"), error));
        anyhow::anyhow!(message)
    }

    /// G47: the bare specifier and the resolution of the `exports` file of a tsconfig alias to a package directory
    /// (`resolve::AliasEntries`), resolved from `origin`, when it is not the file `resolved` that the alias gave. `None`
    /// keeps `resolved`.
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
        let key = || format!("{}\0{}", display_name(&self.app, Path::new(importer)), args.specifier);
        let (bare, file) = match entries.package_entry(tsconfig, Path::new(origin), importer, args.specifier, args.kind) {
            Ok(Some(found)) => found,
            Ok(None) => return Ok(None),
            Err(error) => return Err(self.record_error(key(), error)),
        };
        if Path::new(resolved.id.as_str()).canonicalize().is_ok_and(|current| current == file) {
            return Ok(None);
        }
        let options = PluginContextResolveOptions { import_kind: args.kind, skip_self: true, ..Default::default() };
        match ctx.resolve(&file.to_string_lossy(), Some(origin), Some(options)).await? {
            Ok(entry) => Ok(Some((bare, entry))),
            Err(_) => {
                Err(self.unsupported(importer, args.specifier, &format!("the package entry {bare} of the tsconfig alias does not resolve")))
            }
        }
    }

    /// The imports of style and asset files that this version refuses, from the specifier alone.
    fn check_specifier(&self, importer: &str, specifier: &str) -> Result<(), anyhow::Error> {
        let (path, query) = split_query(specifier);
        let ext = extension(path);
        if matches!(ext.as_str(), "scss" | "sass" | "less" | "styl" | "stylus") {
            return Err(self.unsupported(
                importer,
                specifier,
                &format!("the .{ext} format is not supported in this version; use plain CSS"),
            ));
        }
        if path.to_ascii_lowercase().ends_with(".module.css") {
            return Err(self.unsupported(
                importer,
                specifier,
                "CSS modules are not supported in this version; import plain CSS for its side effects",
            ));
        }
        if (ext == "css" || is_asset_extension(&ext)) && matches!(query, "inline" | "raw") {
            return Err(self.unsupported(
                importer,
                specifier,
                &format!("the ?{query} form is not supported in this version; ?url gives the file's URL"),
            ));
        }
        if ext == "css" && !query.is_empty() && query != "url" {
            return Err(self.unsupported(
                importer,
                specifier,
                &format!("a query (?{query}) on a CSS import is not supported in this version; import the file with no query, or with ?url for its URL"),
            ));
        }
        Ok(())
    }

    /// uniwind's resolver rule on the web (its Vite plugin, `resolveId` and the `react-native` alias):
    /// `react-native` is uniwind's web components, except from uniwind's own `dist`, where it is
    /// `react-native-web`; react-native-web's own `./createOrderedCSSStyleSheet` import is uniwind's
    /// version of the file. `None` when the rule does not apply (no uniwind, or another import).
    ///
    /// Rolldown's resolver resolves each file that the rule gives, and the output keeps the facts of that
    /// resolution (`with_facts`): another importer can get the same file with a plain import.
    async fn uniwind_rule(
        &self,
        ctx: &PluginContext,
        importer: &str,
        args: &HookResolveIdArgs<'_>,
    ) -> Result<Option<HookResolveIdOutput>, anyhow::Error> {
        let Some(uniwind) = &self.uniwind else { return Ok(None) };
        let importer_path = importer.replace('\\', "/");
        let stylesheet = args.specifier == "./createOrderedCSSStyleSheet"
            || args.specifier.replace('\\', "/").ends_with("react-native-web/dist/exports/StyleSheet/dom/createOrderedCSSStyleSheet.js");
        let target = if stylesheet && importer_path.contains("react-native-web/dist/exports/StyleSheet") {
            uniwind.ordered_stylesheet().display().to_string()
        } else if args.specifier != "react-native" {
            return Ok(None);
        } else if uniwind.is_own_dist(importer) {
            "react-native-web".to_string()
        } else {
            uniwind.components().display().to_string()
        };
        let options = PluginContextResolveOptions { import_kind: args.kind, skip_self: true, ..Default::default() };
        match ctx.resolve(&target, Some(importer), Some(options)).await? {
            Ok(resolved) => Ok(Some(with_facts(&resolved, resolved.id.to_string()))),
            Err(_) => Err(anyhow::anyhow!(
                "{}: cannot resolve {}, which uniwind's web components need",
                display(&self.app, Path::new(importer)),
                display(&self.app, Path::new(&target))
            )),
        }
    }

    /// The resolution of the import of `args`, a package that One absorbs, to `target`, the web entry of One's copy.
    /// The build chose the file, so the request resolves from the app's `package.json` and every rule judges the import
    /// as written from there, as a one-copy import (R6). A target that does not resolve fails the build: no fall back to
    /// the npm copy.
    async fn absorbed_target(
        &self,
        ctx: &PluginContext,
        importer: &str,
        args: &HookResolveIdArgs<'_>,
        target: &Path,
    ) -> HookResolveIdReturn {
        let origin = self.app.join("package.json").display().to_string();
        let options = PluginContextResolveOptions { import_kind: args.kind, skip_self: true, ..Default::default() };
        let resolved = match ctx.resolve(&target.display().to_string(), Some(&origin), Some(options)).await? {
            Ok(resolved) => resolved,
            Err(error) => {
                let reason = format!("One absorbs this package and its copy {} does not resolve ({error})", path_from(&self.app, target));
                return Err(self.unsupported(importer, args.specifier, &reason));
            }
        };
        let id = resolved.id.as_str();
        // As the main path: the dev graph gets the edge before the checks, so a failed check keeps it.
        self.record(importer, args.specifier, id);
        if self.is_server_file(id) {
            return Err(self.refuse(importer, args.specifier, Some(id)));
        }
        if let Err(error) = self.one_copy.check(&self.app, importer, &origin, args.specifier, id) {
            let key = format!("{}\0{}", display_name(&self.app, Path::new(importer)), args.specifier);
            return Err(self.record_error(key, error));
        }
        if !importer.starts_with('\0') && self.client_rule(importer, args.specifier, id)?.is_none() {
            let (file, _) = split_query(id);
            let by_alias = self.tsconfig.as_ref().is_some_and(|t| t.has_alias(args.specifier));
            check_script(&self.app, Path::new(&origin), args.specifier, by_alias, Path::new(file))
                .map_err(|refusal| self.refused_file(importer, args.specifier, refusal))?;
        }
        Ok(Some(with_facts(&resolved, id.to_string())))
    }

    /// Records an import of a file that the read rule refuses (`crate::sources`) and makes the hook fail.
    fn refused_file(&self, importer: &str, specifier: &str, refusal: Refusal) -> anyhow::Error {
        self.refused_file_as(display_name(&self.app, Path::new(importer)), specifier, refusal)
    }

    /// As `refused_file`, for an importer that has a name already (the entry, which is no file).
    fn refused_file_as(&self, importer: String, specifier: &str, refusal: Refusal) -> anyhow::Error {
        let import = if Path::new(specifier).is_absolute() { path_from(&self.app, Path::new(specifier)) } else { specifier.to_string() };
        let error = BuildError::FileRefused { importer: importer.clone(), import, path: refusal.path, reason: refusal.reason };
        let message = error.to_string();
        self.unsupported.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((format!("{importer}\0{specifier}"), error));
        anyhow::anyhow!(message)
    }

    /// The name of the module `id` in an error of the `load` hook, which has no importer: relative to the app, or
    /// `packages/<name>/<path>` for a file of a package that the app links from outside it. Never a path of this machine.
    fn load_name(&self, id: &str) -> String {
        let file = Path::new(split_query(id).0);
        let named = self.routes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).owners.name_outside_app(file);
        named.unwrap_or_else(|| display(&self.app, file))
    }

    /// As `unsupported`, for an importer that has a name already (a virtual module of the build).
    fn unsupported_as(&self, importer: String, specifier: &str, reason: &str) -> anyhow::Error {
        let error = BuildError::UnsupportedImport { importer: importer.clone(), import: specifier.to_string(), reason: reason.to_string() };
        self.record_error(format!("{importer}\0{specifier}"), error)
    }

    /// Records `error` with the others, under `key`, and makes the hook fail.
    fn record_error(&self, key: String, error: BuildError) -> anyhow::Error {
        let message = error.to_string();
        self.unsupported.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((key, error));
        anyhow::anyhow!(message)
    }

    /// The ids of `ferrobase:packages` (`crate::packages_module`): `None` when the import is no concern of that module
    /// family.
    async fn packages_step(&self, ctx: &PluginContext, importer: &str, args: &HookResolveIdArgs<'_>) -> Option<HookResolveIdReturn> {
        let step = self.routes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).package_ids.step(importer, args.specifier)?;
        Some(match step {
            PackagesStep::Id(id) => {
                // The edge keeps the import chain of a package file that the module family loads whole (to the route).
                self.record(importer, args.specifier, &id);
                Ok(Some(HookResolveIdOutput::from_id(id)))
            }
            // No plugin resolves it, so Rolldown reports an unresolved import.
            PackagesStep::Unknown => Ok(None),
            PackagesStep::Refused(reason) => {
                Err(self.unsupported_as(crate::packages_module::importer_name(importer), args.specifier, &reason))
            }
            PackagesStep::File(request) => self.package_file(ctx, importer, args.specifier, &request).await,
        })
    }

    /// Spec 14.4.3: an import by the npm name of a package of the map. `None`: the map does not judge the import. Else the
    /// entry file (ruling 3), with the server-code guard and the rule of the package's own files on it, by its canonical
    /// path: one module for a package that the app links. A refusal is recorded with the others.
    async fn entry_step(&self, ctx: &PluginContext, importer: &str, specifier: &str) -> Option<HookResolveIdReturn> {
        let by_name = self.routes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).owners.by_name(importer, specifier)?;
        let ByName { label, query, judged, own } = by_name;
        let key = format!("{label}\0{specifier}");
        let (package, dir, targets) = match judged {
            Err(error) => return Some(Err(self.record_error(key, error))),
            Ok(Judged::Absent) => return Some(Err(self.unsupported_as(label, specifier, crate::package_imports::ABSENT_OPTIONAL))),
            Ok(Judged::Entry { package, dir, targets, .. }) => (package, dir, targets),
        };
        let platform_files = crate::package_imports::platform_files(crate::resolve::WEB_EXTENSIONS);
        let found = match crate::package_imports::resolve_entry(ctx, &dir, &targets, &platform_files).await {
            Ok(found) => found,
            Err(error) => return Some(Err(error)),
        };
        let Some((resolved, canonical)) = found else {
            return Some(Err(self.record_error(key, crate::package_imports::entry_missing(&label, specifier, &package))));
        };
        let file = canonical.to_string_lossy().into_owned();
        if self.is_server_file(&file) {
            return Some(Err(self.refuse_as(label, Some(importer), specifier, Some(&file))));
        }
        if let Err(refusal) = crate::sources::check_package_file(&self.app, &dir, &canonical) {
            return Some(Err(self.refused_file_as(label, specifier, refusal)));
        }
        if !own && let Err(error) = self.members.check(importer, specifier, &label, &package, &canonical, &dir) {
            return Some(Err(self.record_error(key, error)));
        }
        let ext = extension(&file);
        let url = query == "url" && (ext == "css" || is_asset_extension(&ext));
        if !query.is_empty() && !url {
            let reason =
                format!("the ?{query} form is not supported on the entry of a package; ?url gives the URL of a CSS file or an asset");
            return Some(Err(self.unsupported_as(label, specifier, &reason)));
        }
        let id = if is_script(&file) {
            file
        } else {
            let with_query = if url { format!("{file}?url") } else { file };
            match self.checked_file(importer, None, specifier, &with_query, Some(canonical)) {
                Ok(id) => id,
                Err(error) => return Some(Err(error)),
            }
        };
        self.record(importer, specifier, &id);
        Some(Ok(Some(with_facts(&resolved, id))))
    }

    /// Ruling 10: the file of a `ferrobase:packages/file/…` id, resolved from the canonical package directory with the
    /// platform files of the web, then judged as a file of that package: the server-code guard first, then the owner and
    /// the read rule of the package's own files (`PackageIds::check`).
    async fn package_file(
        &self,
        ctx: &PluginContext,
        importer: &str,
        specifier: &str,
        request: &crate::packages_module::FileRequest,
    ) -> HookResolveIdReturn {
        let name = crate::packages_module::importer_name(importer);
        let Ok(dir) = request.dir.canonicalize() else {
            return Err(self.record_error(format!("{name}\0{specifier}"), crate::packages_module::missing(&self.app, request)));
        };
        let origin = dir.join("package.json").display().to_string();
        // A plain import: the inner resolve must not be a dynamic import, which dev mode would make a lazy proxy again.
        let options =
            PluginContextResolveOptions { import_kind: rolldown_common::ImportKind::Import, skip_self: true, ..Default::default() };
        let Ok(resolved) = ctx.resolve(&format!("./{}", request.path), Some(&origin), Some(options)).await? else {
            self.record_file_failure(ctx, importer, specifier, &dir, &request.path);
            return Err(self.record_error(format!("{name}\0{specifier}"), crate::packages_module::missing(&self.app, request)));
        };
        self.forget_failure(importer, specifier);
        if self.is_server_file(resolved.id.as_str()) {
            return Err(self.refuse_as(name, Some(importer), specifier, Some(resolved.id.as_str())));
        }
        let checked = {
            let routes = self.routes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            routes.package_ids.check(&self.app, &routes.owners, request, resolved.id.as_str())
        };
        match checked {
            Ok(canonical) => {
                let id = canonical.to_string_lossy().into_owned();
                self.record(importer, specifier, &id);
                Ok(Some(with_facts(&resolved, id)))
            }
            Err(FileRefusal::Cross(error)) => Err(self.record_error(format!("{name}\0{specifier}"), error)),
            Err(FileRefusal::File(refusal)) => Err(self.refused_file_as(name, specifier, refusal)),
        }
    }

    /// Ruling 7 for an import in a file of a package ([`ClientOwners::judge`]): the canonical target that the importer
    /// may read, `None` when the rule of the app judges the import. A refusal is recorded with the others.
    fn client_rule(&self, importer: &str, specifier: &str, resolved: &str) -> Result<Option<PathBuf>, anyhow::Error> {
        let judged = self.routes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).owners.judge(importer, specifier, resolved);
        judged.map_err(|refusal| match refusal {
            ClientRefusal::File(refusal) => {
                let named =
                    self.routes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).owners.name_outside_app(Path::new(importer));
                self.refused_file_as(named.unwrap_or_else(|| display_name(&self.app, Path::new(importer))), specifier, refusal)
            }
            ClientRefusal::Cross { key, error } => {
                let message = error.to_string();
                self.unsupported.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((key, error));
                anyhow::anyhow!(message)
            }
        })
    }

    /// Whether `id` is app code: a file of the app, or a file of a package (also a link to a place outside the app, or
    /// the companion of a Rust package).
    fn is_client_code(&self, id: &str) -> bool {
        self.routes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).owners.is_client_code(id)
    }

    /// The read rule for a resolved import that is no script (an asset, `?url`, CSS, JSON, text): the
    /// canonical target must be one that the importer may read, and its type (judged on the canonical
    /// name, so a symlink cannot rename a file) must be one that the build copies or bundles. Returns the
    /// module id: the canonical path, with the query of `resolved`.
    fn checked_file(
        &self,
        importer: &str,
        one_copy: Option<&str>,
        specifier: &str,
        resolved: &str,
        client: Option<PathBuf>,
    ) -> Result<String, anyhow::Error> {
        let (file, query) = split_query(resolved);
        // A file of a one-copy package is judged from the app, where the build resolved it (as a script is).
        let (importer_file, _) = split_query(one_copy.unwrap_or(importer));
        let specifier_path = split_query(specifier).0;
        // A file that ruling 7 let a package read is judged already (`client_rule`).
        let canonical = match client {
            Some(canonical) => canonical,
            None => check_read(&self.app, Path::new(importer_file), specifier_path, Path::new(file))
                .map_err(|refusal| self.refused_file(importer, specifier, refusal))?,
        };
        let ext = extension(&canonical.to_string_lossy());
        if ext != "css" && !is_asset_extension(&ext) && !CODE_EXTENSIONS.contains(&ext.as_str()) {
            return Err(self.unsupported(
                importer,
                specifier,
                &format!(
                    "the file {} is of the type .{ext}, which is not supported; the build bundles code, plain CSS and these assets: {}",
                    display(&self.app, &canonical),
                    crate::assets::ASSET_EXTENSIONS.join(", ")
                ),
            ));
        }
        let id = canonical.to_string_lossy().into_owned();
        Ok(if query.is_empty() { id } else { format!("{id}?{query}") })
    }

    /// A file of the app's server code: under `packages/<p>/server/`, or a package's `server.<ext>`.
    ///
    /// The id is made canonical first: a link to a file or a directory leads to its real path, and on a file system
    /// that ignores case, the resolver can return the path as the import wrote it (`Server/index`), and the
    /// canonical path has the case on disk.
    fn is_server_file(&self, id: &str) -> bool {
        let (file, _) = split_query(id);
        let canonical = Path::new(file).canonicalize().unwrap_or_else(|_| PathBuf::from(file));
        self.server_code.contains(&canonical)
    }
}

/// Whether the file of `id` is a script that Rolldown bundles as code (or has no extension, as some
/// package entry files): the read rule of `crate::sources` covers every other file.
pub(crate) fn is_script(id: &str) -> bool {
    let ext = extension(split_query(id).0);
    ext.is_empty() || matches!(ext.as_str(), "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx")
}

/// An id or specifier split at its first `?`: the path, and the query (empty when there is none).
pub(crate) fn split_query(id: &str) -> (&str, &str) {
    id.split_once('?').unwrap_or((id, ""))
}

/// The output of `resolve_id` for the id `id` of the file that Rolldown's resolver gave as `resolved`,
/// with the facts of that resolution: its `sideEffects` and its `package.json`.
///
/// Rolldown loads modules in parallel, and the first resolution of an id that gets to its module loader
/// makes the module (`rolldown` 1.3.2, `module_loader.rs`, `try_spawn_new_task`). An output with no
/// `package.json` makes a module that has lost its package's `"sideEffects": false`, and a plain import
/// of the same file keeps it. If two resolutions of one file had different facts, the output would
/// depend on the importer that the loader saw first.
pub(crate) fn with_facts(resolved: &ResolvedId, id: String) -> HookResolveIdOutput {
    HookResolveIdOutput {
        side_effects: resolved.side_effects,
        package_json_path: resolved.package_json.as_ref().map(|p| p.realpath().to_string_lossy().into_owned()),
        ..HookResolveIdOutput::from_id(id)
    }
}

/// A path relative to the app, with `/`, as errors name files.
fn relative(app: &Path, file: &Path) -> String {
    file.strip_prefix(app).unwrap_or(file).to_string_lossy().replace('\\', "/")
}

/// The name of a file in an error: relative to the app inside it; the part from the last
/// `node_modules` for a package; else a path from the app (`../linked/x.js`). Never absolute.
fn display_name(app: &Path, file: &Path) -> String {
    display(app, file)
}

impl Plugin for OneEntryPlugin {
    fn name(&self) -> Cow<'static, str> {
        "ferrobase:one-entry".into()
    }

    /// A dev session's build sees each package as it is now (`resolve::AliasEntries::clear_cache`): a full build. The
    /// files of the one-copy backstop start empty at each scan (Rolldown runs `build_start` for a partial scan too), so
    /// that it holds no file of a package as it was before a change. Its roots live on (`OneCopyRoots::clear_roots`).
    async fn build_start(&self, _ctx: &PluginContext, _args: &rolldown::plugin::HookBuildStartArgs<'_>) -> HookNoopReturn {
        if let Some(entries) = &self.alias_entries {
            entries.clear_cache();
        }
        self.one_copy.clear_files();
        Ok(())
    }

    /// As `build_start`, for each task of a dev session after a change (an HMR task runs no `build_start`).
    async fn watch_change(&self, _ctx: &PluginContext, _path: &str, _event: rolldown_common::WatcherChangeKind) -> HookNoopReturn {
        if let Some(entries) = &self.alias_entries {
            entries.clear_cache();
        }
        Ok(())
    }

    /// The entry; the route files that the entry imports, by their path relative to the app; and the
    /// refusal of server code: `ferrobase:server`, a file under `packages/<p>/server/`, or a package's `server.*`,
    /// imported by any module.
    async fn resolve_id(&self, ctx: &PluginContext, args: &HookResolveIdArgs<'_>) -> HookResolveIdReturn {
        if args.specifier == ENTRY {
            return Ok(Some(HookResolveIdOutput::from_id(ENTRY_RESOLVED)));
        }
        let Some(importer) = args.importer else { return Ok(None) };
        if importer == ENTRY_RESOLVED {
            if let Some(file) = crate::routes::entry_route_file(args.specifier) {
                // Defence in depth: the scan refuses links in `app/` and in a routes directory, and the route table is
                // still checked here (the guard of server code, then the rule of place of the file). The edge makes the
                // entry the first root of an import chain (`import_chain`).
                let id = self.entry_target(file)?;
                self.record(importer, args.specifier, &id);
                return Ok(Some(HookResolveIdOutput::from_id(id)));
            }
            return Ok(None);
        }
        // In dev mode a route is lazy: Rolldown's proxy of the route file imports it by its path. The route table
        // named the file, so it gets the check of the entry's import, not the read rule: the real path of a package
        // that the app links is outside the app, and the rule of a package's own file does not know the package.
        if let Some(file) = self.lazy_route_file(importer, args.specifier) {
            let id = self.entry_target(&file)?;
            self.record(importer, args.specifier, &id);
            return Ok(Some(HookResolveIdOutput::from_id(id)));
        }
        // `ferrobase:packages`, its help modules and the files that they import; also each import of those two virtual
        // modules, which the module family judges before the rule of a virtual importer below.
        if let Some(answer) = self.packages_step(ctx, importer, args).await {
            return answer;
        }
        // The guard judges the imported file, whoever imports it: app code, an installed package or a linked one.
        if args.specifier == SERVER_MODULE {
            return Err(self.refuse(importer, args.specifier, None));
        }
        // No import skips the read rule because its importer is virtual (see `crate::sources::virtual_importer`).
        if let Some(label) = crate::sources::virtual_importer(importer) {
            return Err(self.unsupported(label, args.specifier, crate::sources::VIRTUAL_IMPORTER_REASON));
        }
        // Spec 14.4: an import by the npm name of a package of the map, before `node_modules` (ruling 6).
        if let Some(answer) = self.entry_step(ctx, importer, args.specifier).await {
            return answer;
        }
        // One aliases an absorbed name that the app does not list to its own copy on the web too, for every importer: in
        // its Vite config (`one.ts:366-376`) and in `one build` (`build.ts:1504`).
        if let Some(target) = self.absorbed.target(args.specifier) {
            return self.absorbed_target(ctx, importer, args, target).await;
        }
        if let Some(output) = self.uniwind_rule(ctx, importer, args).await? {
            self.record(importer, args.specifier, &output.id);
            return Ok(Some(output));
        }
        let app_code = self.is_client_code(importer);
        self.check_specifier(importer, args.specifier)?;
        let options = PluginContextResolveOptions { import_kind: args.kind, skip_self: true, ..Default::default() };
        // `file.css?url` and `image.png?url`: the file's URL. The id keeps the query so that `load` sees it.
        let (path, query) = split_query(args.specifier);
        let url_form = query == "url" && (extension(path) == "css" || is_asset_extension(&extension(path)));
        let specifier = if url_form { path } else { args.specifier };
        // One copy of React, the client and TanStack DB: a file outside the app or of a client package gets the app's
        // (`sources::one_copy_origin`).
        let package_file = self.routes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).owners.owns(importer);
        let one_copy = crate::sources::one_copy_origin(&self.app, importer, specifier, package_file);
        let mut resolution = ctx.resolve(specifier, Some(one_copy.as_deref().unwrap_or(importer)), Some(options)).await?;
        // Ruling 8: a file of a package that is a link to a place outside the app has no `node_modules` above it, so its
        // bare imports resolve from the app, as they do for a file of the app. The plugin then gives the result itself,
        // because Rolldown would resolve the import from the importer again and fail.
        let retry = one_copy.is_none()
            && resolution.is_err()
            && app_code
            && !Path::new(importer).starts_with(&self.app)
            && crate::sources::package_name(specifier).is_some();
        if retry {
            let origin = self.app.join("package.json").display().to_string();
            let options = PluginContextResolveOptions { import_kind: args.kind, skip_self: true, ..Default::default() };
            resolution = ctx.resolve(specifier, Some(&origin), Some(options)).await?;
        }
        // G47: a tsconfig alias to a package directory takes the package's `exports` file (`resolve::AliasEntries`), which
        // the checks below judge with the alias as written and the one-copy backstop by the package's bare specifier.
        let mut entry_specifier = None;
        if let Ok(resolved) = &resolution
            && !url_form
        {
            let origin = if retry {
                self.app.join("package.json").display().to_string()
            } else {
                one_copy.clone().unwrap_or_else(|| importer.to_string())
            };
            if let Some((bare, entry)) = self.alias_entry(ctx, importer, &origin, args, resolved).await? {
                resolution = Ok(entry);
                entry_specifier = Some(bare);
            }
        }
        // The plugin gives each result that it resolved from the app itself, and each package entry of an alias.
        let resolved_from_app = (retry || one_copy.is_some()) && resolution.is_ok();
        let from_app = resolved_from_app || (entry_specifier.is_some() && resolution.is_ok());
        if let Ok(resolved) = &resolution {
            self.record(importer, args.specifier, resolved.id.as_str());
            let origin = if resolved_from_app { self.app.join("package.json").display().to_string() } else { importer.to_string() };
            let copy_specifier = entry_specifier.as_deref().unwrap_or(specifier);
            if let Err(error) = self.one_copy.check(&self.app, importer, &origin, copy_specifier, resolved.id.as_str()) {
                let message = error.to_string();
                let key = format!("{}\0{specifier}", display_name(&self.app, Path::new(importer)));
                self.unsupported.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((key, error));
                return Err(anyhow::anyhow!(message));
            }
        }
        // Ruling 7: what a file of a package may read. The server-code guard below speaks first for a server file.
        let mut client = None;
        if let Ok(resolved) = &resolution
            && !importer.starts_with('\0')
            && !resolved.id.starts_with('\0')
            && !self.is_server_file(resolved.id.as_str())
        {
            client = self.client_rule(importer, args.specifier, resolved.id.as_str())?;
        }
        // The read rule covers every real file, scripts included: a script is no exception (an extensionless
        // file such as `.env` is valid JavaScript). The server-code guard below speaks first for a server file.
        if let Ok(resolved) = &resolution
            && client.is_none()
            && !importer.starts_with('\0')
            && !resolved.id.starts_with('\0')
            && is_script(resolved.id.as_str())
            && !self.is_server_file(resolved.id.as_str())
        {
            // A one-copy package is judged from the app, where the build resolved it (as the native build does): the rule
            // of the module tree, that a package of the tree imports only its lock row, does not hold for it.
            let (importer_file, _) = split_query(one_copy.as_deref().unwrap_or(importer));
            let (file, _) = split_query(resolved.id.as_str());
            let by_alias = self.tsconfig.as_ref().is_some_and(|t| t.has_alias(args.specifier));
            check_script(&self.app, Path::new(importer_file), split_query(args.specifier).0, by_alias, Path::new(file))
                .map_err(|refusal| self.refused_file(importer, args.specifier, refusal))?;
        }
        match resolution {
            Ok(resolved) if self.is_server_file(resolved.id.as_str()) => {
                Err(self.refuse(importer, args.specifier, Some(resolved.id.as_str())))
            }
            Ok(resolved) if !importer.starts_with('\0') && !resolved.id.starts_with('\0') && !is_script(resolved.id.as_str()) => {
                let id = self.checked_file(importer, one_copy.as_deref(), args.specifier, resolved.id.as_str(), client)?;
                Ok(Some(with_facts(&resolved, if url_form { format!("{}?url", split_query(&id).0) } else { id })))
            }
            Ok(resolved) if url_form => Ok(Some(with_facts(&resolved, format!("{}?url", resolved.id)))),
            Ok(resolved) if app_code => {
                let ext = extension(resolved.id.as_str());
                if !ext.is_empty() && ext != "css" && !is_asset_extension(&ext) && !CODE_EXTENSIONS.contains(&ext.as_str()) {
                    return Err(self.unsupported(
                        importer,
                        args.specifier,
                        &format!(
                            "the file type .{ext} is not supported; the build bundles code, plain CSS and these assets: {}",
                            crate::assets::ASSET_EXTENSIONS.join(", ")
                        ),
                    ));
                }
                Ok(from_app.then(|| with_facts(&resolved, resolved.id.to_string())))
            }
            Ok(resolved) => Ok(from_app.then(|| with_facts(&resolved, resolved.id.to_string()))),
            // A library's own unresolved import stays Rolldown's to report.
            Err(_) if !app_code => Ok(None),
            Err(_) => {
                self.record_failure(ctx, importer, args.specifier);
                let message = explain_unresolved(&self.app, self.tsconfig.as_ref(), Path::new(importer), args.specifier);
                let named =
                    self.routes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).owners.name_outside_app(Path::new(importer));
                let file = named.unwrap_or_else(|| crate::resolve::relative(&self.app, Path::new(importer)));
                let mut found = Diagnostic::new("unresolved_import", message.clone()).in_file(file.clone());
                // Rolldown's own diagnostic has no place for an import that this plugin refused, so the place
                // is the first quoted use of the specifier in the importer's text.
                if let Some((line, column)) =
                    std::fs::read_to_string(importer).ok().and_then(|source| locate_specifier(&source, args.specifier))
                {
                    found = found.at(line, column);
                }
                self.unresolved.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(found);
                Err(anyhow::anyhow!("{file}: {message}"))
            }
        }
    }

    async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
        if matches!(self.mode, Mode::Dev { .. }) {
            self.loaded.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(args.id.to_string());
        }
        // The second line of the guard: a server file is never loaded, whatever path led to it.
        if self.is_server_file(args.id) {
            return Err(self.refuse_as(NO_IMPORTER.to_string(), None, &self.load_name(args.id), None));
        }
        let found = {
            let routes = self.routes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            crate::packages_module::load_module(args.id, &routes.packages_code, &routes.schemas_code, &routes.help_modules)
        };
        if let Some(code) = found {
            return Ok(Some(HookLoadOutput {
                code: code.into(),
                module_type: Some(rolldown_common::ModuleType::Js),
                ..Default::default()
            }));
        }
        let (file, query) = split_query(args.id);
        let ext = extension(file);
        // The second line of the read rule: no hidden file with no extension is ever loaded.
        if !args.id.starts_with('\0') && is_hidden_without_extension(Path::new(file)) {
            let name = self.load_name(args.id);
            return Err(self.refused_file_as(
                NO_IMPORTER.to_string(),
                &name,
                Refusal {
                    path: name.clone(),
                    reason: "is a hidden file with no extension; it is no script and no import may load it".into(),
                },
            ));
        }
        if !args.id.starts_with('\0') && (ext == "css" || is_asset_extension(&ext)) {
            if ext == "css" && query.is_empty() {
                // Out of the JS graph: the stylesheet is built from the list of files, after the bundle.
                self.css_files.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(file.to_string());
                return Ok(Some(HookLoadOutput {
                    code: "export {}".into(),
                    module_type: Some(rolldown_common::ModuleType::Js),
                    ..Default::default()
                }));
            }
            let name = self.assets.emit_module(args.id, Path::new(file))?;
            let url = json_string(&format!("/assets/{name}"));
            return Ok(Some(HookLoadOutput {
                code: format!("export default {url}").into(),
                module_type: Some(rolldown_common::ModuleType::Js),
                ..Default::default()
            }));
        }
        // Rolldown's own JSON and text modules are empty inside a lazy chunk (spec 9, fact R13), so dev mode loads
        // them as JavaScript.
        if matches!(self.mode, Mode::Dev { .. }) && !args.id.starts_with('\0') && query.is_empty() && matches!(ext.as_str(), "json" | "txt")
        {
            let name = display(&self.app, Path::new(file));
            let text = std::fs::read_to_string(file).map_err(|error| anyhow::anyhow!("{name}: cannot read the file: {error}"))?;
            let code = if ext == "json" {
                json_module(&text).map_err(|error| anyhow::anyhow!("{name}: the file is not JSON: {error}"))?
            } else {
                format!("export default {}\n", json_string(&text))
            };
            return Ok(Some(HookLoadOutput {
                code: code.into(),
                module_type: Some(rolldown_common::ModuleType::Js),
                ..Default::default()
            }));
        }
        if args.id != ENTRY_RESOLVED {
            return Ok(None);
        }
        // No preamble: the refresh script of the dev page puts the refresh runtime into React's hook before any chunk
        // runs (the blocker fix of Task 30, spec 22).
        let code = self.routes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).entry_code.clone();
        Ok(Some(HookLoadOutput { code: code.into(), ..Default::default() }))
    }

    /// The steps of [`OneEntryPlugin::transform_steps`], then the duplicate check of NB-2 on the module as loaded
    /// (`crate::duplicates`, R1): the steps change the text that Metro never sees (React Compiler, the worklets strip,
    /// the dev footer), so a module that a step changed is judged on its loaded text here, and any other module on
    /// Rolldown's AST in `transform_ast`.
    async fn transform(&self, _ctx: SharedTransformPluginContext, args: &HookTransformArgs<'_>) -> HookTransformReturn {
        let output = self.transform_steps(args)?;
        let found = duplicates::judge_transformed(&self.judged, &self.app, args.id, args.module_type, args.code, output.is_some());
        match found {
            Some(error) => Err(self.fail_duplicate(args.id, error)),
            None => Ok(output),
        }
    }

    /// The duplicate check of NB-2 on Rolldown's AST of a TypeScript module that `transform` left as loaded.
    async fn transform_ast(&self, _ctx: &PluginContext, args: HookTransformAstArgs<'_>) -> HookTransformAstReturn {
        match duplicates::judge_ast(&self.judged, &self.app, &args) {
            Some(error) => Err(self.fail_duplicate(args.id, error)),
            None => Ok(args.ast),
        }
    }

    /// The CSS files in import order: depth-first through the static imports, from the entry, then from
    /// each route file in route order, each file once, at its first place. A file that no walk reached
    /// (a dynamic import of a module that is no route) follows, sorted by path. A file that no static or dynamic
    /// import reaches is not in the list: in an incremental build of dev mode, a file whose import was removed.
    async fn build_end(&self, ctx: &PluginContext, args: Option<&HookBuildEndArgs<'_>>) -> HookNoopReturn {
        let css = self.css_files.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let roots = self.routes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).roots.clone();
        let mut order: Vec<String> = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for root in &roots {
            let mut stack = vec![root.clone()];
            while let Some(id) = stack.pop() {
                if !seen.insert(id.clone()) {
                    continue;
                }
                if css.contains(&id) {
                    order.push(id);
                } else if let Some(info) = ctx.get_module_info(&id) {
                    stack.extend(info.imported_ids.iter().rev().map(ToString::to_string));
                }
            }
        }
        let mut reachable: BTreeSet<String> = BTreeSet::new();
        let mut stack = roots;
        while let Some(id) = stack.pop() {
            if !reachable.insert(id.clone()) {
                continue;
            }
            if let Some(info) = ctx.get_module_info(&id) {
                stack.extend(info.imported_ids.iter().chain(&info.dynamically_imported_ids).map(ToString::to_string));
            }
        }
        order.extend(css.into_iter().filter(|id| !seen.contains(id) && reachable.contains(id)));
        *self.css_order.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = order;
        // A scan that ended with no error has two files of one entry of a one-copy package: the build stops before its
        // output. `PluginState::take_error` gives the error (it judges the same files).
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
            | HookUsage::BuildEnd
    }
}

impl OneEntryPlugin {
    /// Records a `duplicate_declaration` of the module `id` as the hooks record their errors, and gives the error for
    /// the hook to return.
    fn fail_duplicate(&self, id: &str, error: BuildError) -> anyhow::Error {
        let message = error.to_string();
        let key = display_name(&self.app, Path::new(id));
        self.unsupported.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((key, error));
        anyhow::anyhow!(message)
    }

    /// One's dependency patches of the web build (`crate::depfix`) first, then the env checks of app code (see
    /// `crate::env`: they read the source and change nothing), then React Compiler on app and package source
    /// (see `crate::react_compiler`) and the Reanimated worklets transform when the app has `react-native-worklets`
    /// (`native::web_transforms`, the gate and the steps of the native build), and last the port of
    /// `one:remove-server-from-client` (the client has no AsyncLocalStorage) or uniwind's `config.js` suffix, also on
    /// the text of those steps. The patches and the last two edits are for files of `node_modules`, which the compiler
    /// never reads. Rolldown removes TypeScript and JSX after this hook.
    fn transform_steps(&self, args: &HookTransformArgs<'_>) -> HookTransformReturn {
        self.transformed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(relative(&self.app, Path::new(args.id)));
        // The module is read again, so its imports are resolved again after this hook: the old ones may be gone.
        if matches!(self.mode, Mode::Dev { .. }) {
            self.resolved.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(args.id);
            self.missing.lock().unwrap_or_else(std::sync::PoisonError::into_inner).forget(args.id);
        }
        let patched = match depfix::apply(depfix::Target::Web, args.id, args.code) {
            Ok(patched) => patched,
            Err(error) => {
                let message = error.to_string();
                let key = display_name(&self.app, Path::new(args.id));
                self.unsupported.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((key, error));
                return Err(anyhow::anyhow!(message));
            }
        };
        // The `?optional` step of app code (ruling 10). The patches above are for files of `node_modules` only, so at most
        // one of the two changes a module.
        let with =
            |answer: &mut dyn FnMut(&ClientOwners)| answer(&self.routes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).owners);
        let patched = match crate::client_packages::optional_step(&with, args.id, patched.as_deref().unwrap_or(args.code)) {
            Ok((optional, members)) => {
                self.members.transformed(args.id, members);
                optional.or(patched)
            }
            Err((key, error)) => return Err(self.record_error(key, error)),
        };
        let code = patched.as_deref().unwrap_or(args.code);
        if code.contains("env") && self.is_client_code(args.id) {
            let uses = scan_env_uses(args.id, code);
            if !uses.is_empty() {
                let file = relative(&self.app, Path::new(args.id));
                self.env_report.lock().unwrap_or_else(std::sync::PoisonError::into_inner).add(&file, &uses, &self.defined);
            }
        }
        let transformed = crate::native::web_transforms(
            &self.app,
            self.react_compiler.as_deref(),
            args.id,
            code,
            self.worklets_version.as_deref(),
            is_source(&self.app, &self.sources, args.id),
            self.maps,
        );
        let output = match transformed {
            // Uniwind's suffix and the server-only edit apply to the text of the steps too: they move no position, so
            // the map of the steps stays true.
            Ok(Some(stepped)) => {
                let map = stepped.map.map_or(HookTransformOutputMap::Null, Into::into);
                let code = self.edit_text(args.id, &stepped.code).unwrap_or(stepped.code);
                Some(HookTransformOutput { code: Some(code), map, ..Default::default() })
            }
            Ok(None) => self.edit(args.id, code, patched.as_deref()),
            Err(error) => {
                let message = error.to_string();
                let key = display_name(&self.app, Path::new(args.id));
                self.unsupported.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((key, error));
                return Err(anyhow::anyhow!(message));
            }
        };
        // The dev footer goes last: after the compiler step, so the compiler's cache key does not change, and after
        // uniwind's suffix and each other edit, so that it is the last statement before the registrations of the
        // refresh transform (fact F3). It follows the last line, so no position moves (spec 9).
        if !(self.fast_refresh() && is_source(&self.app, &self.sources, args.id)) || self.is_root_layout(args.id) {
            return Ok(output);
        }
        Ok(Some(match output {
            Some(mut output) => {
                let code = output.code.take().unwrap_or_else(|| args.code.to_string());
                output.code = Some(format!("{code}{FOOTER}"));
                output
            }
            // `map: null` (not an omitted map): the module keeps its mappings (fact U9). An omitted map breaks the chain,
            // and the module has no mappings at all.
            None => HookTransformOutput {
                code: Some(format!("{}{FOOTER}", args.code)),
                map: HookTransformOutputMap::Null,
                ..Default::default()
            },
        }))
    }
}

/// The start of One's SPA `index.html`, to the end of the globals that One's client expects (also the dev page's).
pub(crate) const HTML_HEAD: &str = r#"<!DOCTYPE html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<script>globalThis['global'] = globalThis</script>
<script>globalThis['__vxrnIsSPA'] = true</script>
<script>globalThis["__one_server_context__"] = {"loaderProps":{"path":location.pathname,"params":{}},"loaderData":{}}</script>
<script>globalThis.__oneLoadedCSS = new Set([])</script>
"#;

/// Ports One's SPA `index.html`: the globals One's client expects, then the entry chunk.
/// `stylesheets` are URLs; with none there is no `<link>`.
fn write_html(out: &Path, file_names: &[String], stylesheets: &[String]) -> Result<(), BuildError> {
    let entry = file_names.iter().find(|name| name.starts_with("entry") && name.ends_with(".js")).ok_or(BuildError::NoEntryChunk)?;
    let links: String = stylesheets.iter().map(|href| format!("<link rel=\"stylesheet\" href=\"{href}\">\n")).collect();
    let html = format!("{HTML_HEAD}{links}<script type=\"module\" src=\"/assets/{entry}\"></script>\n</head><body></body></html>\n");
    std::fs::write(out.join("index.html"), html).map_err(io("write", out.join("index.html")))?;
    Ok(())
}

/// The names of the chunks that are not the entry: `route-<name>-[hash].js` for the chunk of a route
/// file (`route_chunks` maps its module id to `<name>`), `chunk-[hash].js` for any other chunk (shared
/// code, and the dynamic imports of dependencies). The `rolldown` crate takes a function here, which
/// sees the chunk's facade module.
fn chunk_filenames(route_chunks: Arc<BTreeMap<String, String>>) -> ChunkFilenamesOutputOption {
    ChunkFilenamesOutputOption::Fn(Arc::new(move |chunk: &RollupPreRenderedChunk| {
        let route = chunk.facade_module_id.as_ref().and_then(|id| route_chunks.get(id.as_str()));
        let name = route.map_or_else(|| "chunk-[hash].js".to_string(), |name| format!("route-{name}-[hash].js"));
        Box::pin(async move { Ok(name) })
    }))
}

/// The name of a source in a source map: Rolldown gives a path relative to the directory of the map, which
/// holds the build's temporary directory, so the name is made from the absolute path of the source and
/// the app as an error names it: relative to the app inside it, from the last `node_modules` for a
/// package (also a package that is a link to a directory outside the app), else a path from the app. A
/// virtual module (`\0virtual:one-entry`) keeps its name without the NUL byte. Never an absolute path.
pub(crate) fn map_source_name(app: &Path, map_dir: &Path, source: &str) -> String {
    if let Some(virtual_name) = source.rsplit('/').next().and_then(|last| last.strip_prefix('\0')) {
        return virtual_name.to_string();
    }
    let file = crate::sources::normalize(&map_dir.join(source));
    let name = display(app, &file);
    if name == ".." || name.starts_with("../") {
        // Outside the app, in no `node_modules`: a linked package. Its place on this machine is no name.
        return crate::sources::linked_package_label(&file)
            .unwrap_or_else(|| format!("external/{}", file.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned())));
    }
    name
}

/// Rolldown's hook that renames the sources of each map (see `map_source_name`). The server module uses it too.
pub(crate) fn map_path_transform(app: &Path) -> SourceMapPathTransform {
    let app = app.to_path_buf();
    SourceMapPathTransform::new(Arc::new(move |sources: Vec<String>, map_path: &str| {
        let app = app.clone();
        let map_dir = Path::new(map_path).parent().map_or_default(Path::to_path_buf);
        Box::pin(async move { Ok(sources.iter().map(|source| map_source_name(&app, &map_dir, source)).collect()) })
    }))
}

/// The Rolldown options of the web build: One's entry, web platform extensions, the
/// `react-native-web` alias and the defines. `shim` turns a missing export into `undefined`
/// instead of an error; see `build_web` for when it is on.
///
/// In dev mode: shims always (the dev build reads the shims of app code as errors, see `crate::dev`), no minify,
/// served source maps, fixed file names, Rolldown's dev mode with its runtime and lazy routes, and the incremental build. The output
/// directory is a name only: the dev engine writes nothing.
pub(crate) fn options(
    inputs: &BuildInputs<'_>,
    shim: bool,
    route_chunks: Arc<BTreeMap<String, String>>,
    defines: Vec<(String, String)>,
) -> BundlerOptions {
    let production = production_options(inputs, shim, route_chunks, defines);
    match inputs.mode {
        Mode::Production => production,
        Mode::Dev { fast_refresh } => BundlerOptions {
            transform: Some(BundlerTransformOptions { jsx: Some(Either::Right(jsx_options(fast_refresh))), ..Default::default() }),
            shim_missing_exports: Some(true),
            minify: Some(RawMinifyOptions::Bool(false)),
            sourcemap: Some(SourceMapType::File),
            sourcemap_path_transform: Some(map_path_transform(inputs.app)),
            entry_filenames: Some("entry.js".to_string().into()),
            chunk_filenames: Some("chunk-[name].js".to_string().into()),
            dir: Some(inputs.app.join(".ferrobase-dev").join("assets").display().to_string()),
            experimental: Some(ExperimentalOptions {
                incremental_build: Some(true),
                // Each route file is a lazy compile for one page (spec 9, "Routes").
                dev_mode: Some(DevModeOptions {
                    implement: Some(crate::dev::DEV_RUNTIME.to_string()),
                    lazy: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..production
        },
    }
}

fn production_options(
    inputs: &BuildInputs<'_>,
    shim: bool,
    route_chunks: Arc<BTreeMap<String, String>>,
    defines: Vec<(String, String)>,
) -> BundlerOptions {
    let BuildInputs { app, out, minify, source_maps, tsconfig, .. } = *inputs;
    BundlerOptions {
        // A map in a directory is written beside its file by Rolldown, with no comment (`Hidden`), and moved
        // when the build is done; a served map has the comment (`File`).
        sourcemap: match source_maps {
            SourceMaps::None => None,
            SourceMaps::Directory(_) => Some(SourceMapType::Hidden),
            SourceMaps::Served => Some(SourceMapType::File),
        },
        sourcemap_path_transform: (!matches!(source_maps, SourceMaps::None)).then(|| map_path_transform(app)),
        input: Some(vec![InputItem { name: Some("entry".into()), import: ENTRY.into() }]),
        entry_filenames: Some("entry-[hash].js".to_string().into()),
        chunk_filenames: Some(chunk_filenames(route_chunks)),
        cwd: Some(app.to_path_buf()),
        dir: Some(out.join("assets").display().to_string()),
        platform: Some(Platform::Browser),
        format: Some(OutputFormat::Esm),
        shim_missing_exports: Some(shim),
        minify: Some(RawMinifyOptions::Bool(minify)),
        define: Some(defines.into_iter().collect()),
        resolve: Some(web_resolve_options()),
        // `.js` with JSX, as in the native build (`crate::syntax`).
        module_types: Some(crate::syntax::module_types()),
        // Only the app's own tsconfig; none above it, so that the build does not depend on the machine.
        tsconfig: Some(tsconfig.map_or(TsConfig::Auto(false), |t| TsConfig::Manual(t.file().to_path_buf()))),
        transform: Some(BundlerTransformOptions {
            jsx: Some(Either::Right(JsxOptions { runtime: Some("automatic".into()), ..Default::default() })),
            ..Default::default()
        }),
        // No `// <path>` line at the start of each module of an output with no minify: Rolldown writes the path relative
        // to the app, which for a package that the app links from far away spells the directories of this machine
        // (final review of 4e, I3). The map names each source.
        experimental: Some(ExperimentalOptions { attach_debug_info: Some(rolldown_common::AttachDebugInfo::None), ..Default::default() }),
        ..Default::default()
    }
}

/// Removes the files that an earlier build wrote: `assets/` (hashed names, so old ones never get replaced) and
/// `index.html`. Nothing else, because `out` may be a directory that the user chose and that holds other files.
fn clear_output(out: &Path) -> Result<(), BuildError> {
    match std::fs::remove_dir_all(out.join("assets")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(io("clear", out.join("assets"))(e)),
        _ => {}
    }
    match std::fs::remove_file(out.join("index.html")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(io("clear", out.join("index.html"))(e)),
        _ => {}
    }
    Ok(())
}

/// One line for a Rolldown diagnostic: its kind, where it is (paths relative to the app), and its message.
pub(crate) fn describe(diagnostic: &BuildDiagnostic, app: &Path) -> String {
    let options = DiagnosticOptions { cwd: app.to_path_buf() };
    let place = diagnostic
        .to_diagnostic_with(&options)
        .get_primary_location()
        .map(|(file, line, column, _)| format!("{file}:{line}:{}", column + 1))
        .or_else(|| diagnostic.id().map(|id| options.stabilize_path(id)));
    let message = diagnostic.to_message_with(&options).replace('\n', " ");
    match place {
        Some(place) => format!("{} in {place}: {message}", diagnostic.kind()),
        None => format!("{}: {message}", diagnostic.kind()),
    }
}

/// The one definition of app code: a file whose canonical path is inside the app directory with no
/// `node_modules` component below it. Everything else is library code: a file under any `node_modules`,
/// and a file outside the app directory (a package that the app links, whose real path is outside).
/// The unresolved-import error, the server-code guard, the missing-export rule and the env checks
/// apply to app code only.
pub(crate) fn is_app_code(app: &Path, id: &str) -> bool {
    Path::new(id).strip_prefix(app).is_ok_and(|rest| !rest.components().any(|c| c.as_os_str() == "node_modules"))
}

/// A missing export whose importer is library code: third-party packages import names behind
/// platform checks that a web build does not take. One in app code is a mistake.
/// A file of a package is app code (ruling 7), also when the app links the package from outside it.
pub(crate) fn is_dependency_missing_export(diagnostic: &BuildDiagnostic, app: &Path, owners: &ClientOwners) -> bool {
    diagnostic.kind().to_string() == "MISSING_EXPORT" && diagnostic.id().is_some_and(|id| !is_app_code(app, &id) && !owners.owns(&id))
}

fn failure(diagnostics: &[BuildDiagnostic], app: &Path) -> BuildError {
    BuildError::Web(diagnostics.iter().map(|d| Diagnostic::from_rolldown(d, app)).collect())
}

/// The web bundle, with a second run that shims the missing exports of libraries, and its warnings sorted:
/// an unresolved import is an error, the others go to the warnings of `collected`.
async fn bundle_web(inputs: &BuildInputs<'_>, collected: &mut Collected) -> Result<Bundled, BuildError> {
    let app = inputs.app;
    // One route table for both runs: it reads the help topics of the packages once, and their warnings join once.
    let routes = RouteState::of(app, inputs.scan, inputs.client, inputs.build, inputs.watch.package_imports())?;
    collected.warnings.extend(routes.help_warnings.iter().cloned());
    let bundled = match bundle(inputs, &routes, false, collected).await? {
        Ok(bundled) => bundled,
        Err(errors) if errors.iter().all(|d| is_dependency_missing_export(d, app, &routes.owners)) => {
            collected.warnings.extend(errors.iter().map(|d| Diagnostic::from_rolldown(d, app)));
            bundle(inputs, &routes, true, collected).await?.map_err(|errors| failure(&errors, app))?
        }
        Err(errors) => return Err(failure(&errors, app)),
    };
    let mut fatal = Vec::new();
    for warning in &bundled.output.warnings {
        match warning.kind().to_string().as_str() {
            // "use client" directives have no effect in an SPA bundle; each shim is a MISSING_EXPORT warning already.
            "MODULE_LEVEL_DIRECTIVE" | "SHIMMED_EXPORT" => {}
            // The plugin edits the text of two modules (One's server-only import, uniwind's `config.js`) and
            // gives no map for the edit; Rolldown warns for each such file. The maps of those two files are
            // right everywhere except on the edited line, so the warning is no news for the user.
            "SOURCEMAP_BROKEN" => {}
            "UNRESOLVED_IMPORT" => fatal.push(warning),
            _ => collected.warnings.push(Diagnostic::from_rolldown(warning, app)),
        }
    }
    if !fatal.is_empty() {
        return Err(BuildError::Web(fatal.into_iter().map(|d| Diagnostic::from_rolldown(d, app)).collect()));
    }
    Ok(bundled)
}

/// The error of a failed web bundle, with the error of the server module when that fails too: one run shows the
/// errors of the two parts, the web errors first. A cancelled build is only cancelled.
async fn with_server_errors(
    web: BuildError,
    app: &Path,
    fields_modules: &BTreeMap<String, String>,
    imports: &crate::PackageImports,
    app_argument: &str,
) -> BuildError {
    if matches!(web, BuildError::Cancelled) {
        return web;
    }
    match crate::server_module::build_directory_packages(app, fields_modules, imports, app_argument).await.0 {
        Ok(_) => web,
        Err(server) => BuildError::WebAndServer { web: Box::new(web), server: Box::new(server) },
    }
}

struct Bundled {
    output: rolldown::BundleOutput,
    /// The assets that code imported.
    assets: Arc<AssetSink>,
    /// The CSS files that code imports, in import order.
    css_files: Vec<String>,
    /// One warning for each env name of app code that is not defined.
    env_warnings: Vec<Diagnostic>,
    /// What React Compiler did in this run (its warnings are in `Collected::pending`).
    react_compiler: ReactCompilerReport,
}

/// The module id of each file of the route table (the absolute path that the entry's import resolves
/// to), with the name part of its chunk.
fn route_chunk_names(app: &Path, scan: &RouteScan) -> BTreeMap<String, String> {
    let mut names = BTreeMap::new();
    for route in &scan.routes {
        for file in std::iter::once(&route.file).chain(&route.fallback) {
            names.insert(scan.source_of(app, file).display().to_string(), chunk_name(route));
        }
    }
    names
}

/// The kind of a web build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// `ferrobase build` and `serve`: a product in a directory.
    Production,
    /// `ferrobase dev`: the output in memory, for the dev engine.
    Dev {
        /// Whether the build prepares React Fast Refresh: the refresh transform and the dev footer (the refresh runtime
        /// is in the refresh script of the dev page).
        fast_refresh: bool,
    },
}

impl Mode {
    /// The env files and the fixed defines of the build (`env::EnvMode`).
    pub(crate) fn env_mode(self) -> EnvMode {
        match self {
            Mode::Production => EnvMode::Production,
            Mode::Dev { .. } => EnvMode::Development,
        }
    }

    /// The build of the React Compiler step.
    pub(crate) fn compiler_build(self) -> Build {
        match self {
            Mode::Production => Build::Web,
            Mode::Dev { .. } => Build::WebDev,
        }
    }
}

/// What one web build reads, the same for both bundle runs (with and without shimmed exports).
pub(crate) struct BuildInputs<'a> {
    pub(crate) app: &'a Path,
    pub(crate) out: &'a Path,
    pub(crate) minify: bool,
    pub(crate) source_maps: &'a SourceMaps,
    pub(crate) scan: &'a RouteScan,
    /// The client packages that the scan read, from the watch at the start of the build.
    pub(crate) client: &'a [ClientPackage],
    /// The build identity, from the watch at the start of the build: one value for `ferrobase:packages` and `build.json`.
    pub(crate) build: &'a ferrobase_data::BuildIdentity,
    pub(crate) tsconfig: Option<&'a Tsconfig>,
    pub(crate) public: &'a PublicEnv,
    pub(crate) uniwind: Option<&'a Uniwind>,
    /// The packages that One absorbs and the app does not list, read once for the build.
    pub(crate) absorbed: &'a AbsorbedAliases,
    pub(crate) react_compiler: Setting,
    /// The React Compiler cache of the build, for both bundle runs.
    pub(crate) cache: Option<&'a Arc<Cache>>,
    /// The React Compiler compiles that run now, for both bundle runs.
    pub(crate) watch: &'a CompileWatch,
    pub(crate) mode: Mode,
    /// With `Mode::Dev { fast_refresh: true }`: the `runtime.js` of `react-refresh`, which the refresh script holds. The
    /// dev build gives it only when it found one (`preamble::refresh_runtime`); else Fast Refresh is off.
    pub(crate) refresh_runtime: Option<&'a Path>,
}

/// The route table that the plugin gives: the dev build replaces it when it reads the routes again.
#[derive(Debug, Clone)]
pub(crate) struct RouteState {
    /// The source of `virtual:one-entry`: One's route table and `createApp`.
    pub(crate) entry_code: String,
    /// The ids that the import order of the CSS starts from: the entry, then each route file in route order.
    pub(crate) roots: Vec<String>,
    /// The files of the route table as the table imports them (relative to the app, or a `ferrobase:packages/file/…`
    /// name), sorted: the lazy routes of dev mode.
    pub(crate) files: Vec<String>,
    /// The directory of each package outside the app, whose route files are `ferrobase:packages/file/…` names (ruling 49
    /// of plan 4e): [`RouteState::source_of`] maps them.
    pub(crate) outside: BTreeMap<String, PathBuf>,
    /// The ids of the root layout (its file and the file without a platform suffix): no dev footer. One calls the root
    /// layout as a function and keeps its first module, so a hot update cannot reach it; with no footer it is no
    /// component module, and its change reloads the page (spec 11, the table).
    pub(crate) root_layouts: BTreeSet<String>,
    /// Where each route file of a package must be: the entry's import of the file is checked against it.
    pub(crate) mounts: RouteMounts,
    /// The packages by canonical directory: the read rule of their client code. Made again at each full build, with the
    /// route table, so that a package that the watch gets later is no library code.
    pub(crate) owners: ClientOwners,
    /// The source of `ferrobase:packages` (`crate::packages_module`).
    pub(crate) packages_code: String,
    /// The source of `ferrobase:packages/schemas`.
    pub(crate) schemas_code: String,
    /// The source of each help module, by `<package>/<topic>`.
    pub(crate) help_modules: BTreeMap<String, String>,
    /// What the plugin resolves and checks the ids of `ferrobase:packages` with.
    pub(crate) package_ids: PackageIds,
    /// The warnings of the help directories (`help_file_ignored`, `help_empty`): the build adds them to its warnings.
    pub(crate) help_warnings: Vec<Diagnostic>,
}

impl RouteState {
    /// The route table of the routes of `scan`, in the app `app`, for the packages `client` and the build identity
    /// `build`, with the map of the imports by npm name `imports`.
    ///
    /// # Errors
    ///
    /// The errors of [`RouteMounts::of`] and of the help topics of the packages ([`PackagesModules::of`]).
    pub(crate) fn of(
        app: &Path,
        scan: &RouteScan,
        client: &[ClientPackage],
        build: &ferrobase_data::BuildIdentity,
        imports: crate::PackageImports,
    ) -> Result<Self, BuildError> {
        let PackagesModules { code, schemas, help, warnings, ids } = PackagesModules::of(app, client, &scan.mounts, build)?;
        Ok(Self {
            packages_code: code,
            schemas_code: schemas,
            help_modules: help,
            package_ids: ids,
            help_warnings: warnings,
            mounts: RouteMounts::of(app, &scan.routes, client, &scan.mounts)?,
            owners: ClientOwners::new(app, client, imports)?,
            root_layouts: scan
                .routes
                .iter()
                .filter(|r| r.kind == RouteKind::Layout && r.pattern == "/")
                .flat_map(|r| std::iter::once(&r.file).chain(&r.fallback))
                .map(|f| scan.source_of(app, f).display().to_string())
                .collect(),
            files: route_table_files(&scan.routes),
            outside: scan.outside.clone(),
            entry_code: route_table_module(&scan.routes),
            roots: std::iter::once(ENTRY_RESOLVED.to_string())
                .chain(
                    scan.routes
                        .iter()
                        .flat_map(|r| std::iter::once(&r.file).chain(&r.fallback))
                        .map(|f| scan.source_of(app, f).display().to_string()),
                )
                .collect(),
        })
    }

    /// The source of the route file `file` of the table (see [`RouteScan::source_of`]): the module id that the entry's
    /// import of the file resolves to.
    pub(crate) fn source_of(&self, app: &Path, file: &str) -> PathBuf {
        crate::routes::route_source(app, &self.outside, Path::new(file))
    }

    /// The route file (as the table imports it) when `importer` is the lazy proxy of a file of the route table and
    /// `specifier` is the source of that same file (a file of a package outside the app has its source outside the
    /// app, [`RouteState::source_of`]); else `None`.
    pub(crate) fn lazy_route_file(&self, app: &Path, importer: &str, specifier: &str) -> Option<String> {
        let proxy = importer.strip_suffix(rolldown_common::LAZY_PROXY_QUERY)?;
        if proxy != specifier {
            return None;
        }
        self.files.iter().find(|file| self.source_of(app, file) == Path::new(specifier)).cloned()
    }
}

/// What the plugin finds while Rolldown runs, shared with the code that made the plugin: a bundle run reads it when
/// Rolldown has ended, and the dev build after each task of its engine.
pub(crate) struct PluginState {
    /// The assets that code imported.
    pub(crate) assets: Arc<AssetSink>,
    pub(crate) css_files: Arc<Mutex<BTreeSet<String>>>,
    pub(crate) css_order: Arc<Mutex<Vec<String>>>,
    pub(crate) unsupported: Arc<Mutex<Vec<(String, BuildError)>>>,
    pub(crate) refused: Arc<Mutex<Vec<Refused>>>,
    pub(crate) unresolved: Arc<Mutex<Vec<Diagnostic>>>,
    pub(crate) env_report: Arc<Mutex<EnvReport>>,
    pub(crate) routes: Arc<Mutex<RouteState>>,
    pub(crate) transformed: Arc<Mutex<BTreeSet<String>>>,
    pub(crate) resolved: Arc<Mutex<Resolutions>>,
    /// In dev mode, the record of the failed imports of app code (plan nb-g40, R3): a failed resolve inserts its pair, a
    /// good one and a read of the importer again remove it, and the dev build removes the pairs of a deleted importer
    /// and clears it at a full build.
    pub(crate) missing: Arc<Mutex<MissingImports>>,
    pub(crate) loaded: Arc<Mutex<BTreeSet<String>>>,
    /// The one-copy backstop of the plugin (a clone shares its maps): `take_error` judges its files.
    pub(crate) one_copy: crate::sources::OneCopyRoots,
}

impl PluginState {
    /// An empty state, with the sink `assets` and the route table `routes`.
    pub(crate) fn new(assets: AssetSink, routes: RouteState) -> Self {
        Self {
            assets: Arc::new(assets),
            css_files: Arc::default(),
            css_order: Arc::default(),
            unsupported: Arc::default(),
            refused: Arc::default(),
            unresolved: Arc::default(),
            env_report: Arc::default(),
            routes: Arc::new(Mutex::new(routes)),
            transformed: Arc::default(),
            resolved: Arc::default(),
            missing: Arc::default(),
            loaded: Arc::default(),
            one_copy: crate::sources::OneCopyRoots::default(),
        }
    }

    /// The first error that the plugin found, in the order of a bundle run: server code, an import that this version
    /// refuses, a whole-object use of the env, an import of app code that did not resolve. Each list is emptied.
    pub(crate) fn take_error(&self) -> Option<BuildError> {
        let mut refused = std::mem::take(&mut *self.refused.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        refused.sort();
        if let Some((importer, import, chain, hint)) = refused.into_iter().next() {
            return Some(BuildError::ServerCodeImported { importer, import, chain, hint });
        }
        let mut unsupported = std::mem::take(&mut *self.unsupported.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        unsupported.sort_by(|a, b| a.0.cmp(&b.0));
        if let Some((_, error)) = unsupported.into_iter().next() {
            return Some(error);
        }
        // The files of one-copy packages, judged when the build or the dev compile has ended (a lazy compile and an HMR
        // stage run no `build_end`).
        if let Err(error) = self.one_copy.report() {
            return Some(error);
        }
        if let Some(error) = self.env_report.lock().unwrap_or_else(std::sync::PoisonError::into_inner).error() {
            return Some(error);
        }
        let mut unresolved = std::mem::take(&mut *self.unresolved.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        if !unresolved.is_empty() {
            unresolved.sort_by(|a, b| (&a.file, a.line, a.column, &a.message).cmp(&(&b.file, b.line, b.column, &b.message)));
            unresolved.dedup();
            return Some(BuildError::Web(unresolved));
        }
        None
    }
}

/// The React Compiler step of a build, or the state of its report when the setting is off.
pub(crate) fn react_compiler_step(inputs: &BuildInputs<'_>) -> Result<Result<Arc<Step>, &'static str>, BuildError> {
    Ok(match inputs.react_compiler {
        Setting::On => Ok(Arc::new(
            Step::new(inputs.app, !matches!(inputs.source_maps, SourceMaps::None), inputs.mode.compiler_build(), inputs.cache.cloned())?
                .watched(inputs.watch),
        )),
        Setting::Off(state) => Err(state),
    })
}

/// The web plugin of a build of `inputs`, which records what it finds in `state`. `step` is the React Compiler step.
///
/// # Errors
///
/// A `BuildError::Io` when `<app>/packages` or the app's `react-native-worklets/package.json` cannot be read, and a
/// `BuildError::WebTransform` when that file has no `version` text.
pub(crate) fn plugin(inputs: &BuildInputs<'_>, state: &PluginState, step: Option<Arc<Step>>) -> Result<OneEntryPlugin, BuildError> {
    let BuildInputs { app, tsconfig, public, uniwind, watch, .. } = *inputs;
    Ok(OneEntryPlugin {
        app: app.to_path_buf(),
        server_code: crate::server_module::ServerCode::load(
            app,
            &watch.server_entries(),
            &watch.package_imports(),
            &watch.client_packages(),
        )?,
        uniwind: uniwind.cloned(),
        routes: state.routes.clone(),
        assets: state.assets.clone(),
        css_files: state.css_files.clone(),
        transformed: state.transformed.clone(),
        css_order: state.css_order.clone(),
        unsupported: state.unsupported.clone(),
        refused: state.refused.clone(),
        tsconfig: tsconfig.cloned(),
        judged: Arc::default(),
        alias_entries: tsconfig.map(|_| crate::resolve::AliasEntries::new(app, rolldown_common::Platform::Browser, web_resolve_options())),
        unresolved: state.unresolved.clone(),
        defined: DefinedNames::of(&client_defines(ClientTarget::Web, &app_name(app), public, inputs.mode.env_mode())),
        env_report: state.env_report.clone(),
        react_compiler: step,
        worklets_version: crate::native::web_worklets_version(app)?,
        maps: !matches!(inputs.source_maps, SourceMaps::None),
        mode: inputs.mode,
        resolved: state.resolved.clone(),
        missing: state.missing.clone(),
        loaded: state.loaded.clone(),
        sources: source_packages(app, &watch.client_packages())?,
        refresh_runtime: inputs.refresh_runtime.filter(|_| matches!(inputs.mode, Mode::Dev { fast_refresh: true })).map(Path::to_path_buf),
        one_copy: state.one_copy.clone(),
        absorbed: inputs.absorbed.clone(),
        members: crate::package_imports::MemberCheck::new(crate::resolve::WEB_EXTENSIONS),
    })
}

/// One bundle run. Each run has its own React Compiler step, so the report is of the run whose output the
/// build keeps. When Rolldown has ended, the run gives the report and the warnings of React Compiler to `collected`
/// (also when the run fails after that), in place of those of an earlier run.
async fn bundle(
    inputs: &BuildInputs<'_>,
    routes: &RouteState,
    shim: bool,
    collected: &mut Collected,
) -> Result<Result<Bundled, Vec<BuildDiagnostic>>, BuildError> {
    let BuildInputs { app, out, scan, public, .. } = *inputs;
    clear_output(out)?;
    let step = react_compiler_step(inputs)?;
    let state = PluginState::new(AssetSink::new(out), routes.clone());
    let defines = client_defines(ClientTarget::Web, &app_name(app), public, inputs.mode.env_mode());
    let plugin = Pluginable::new(plugin(inputs, &state, step.as_ref().ok().cloned())?);
    let route_chunks = Arc::new(route_chunk_names(app, scan));
    let plugins = vec![Arc::new(plugin)];
    #[cfg(feature = "test-support")]
    let plugins = plugins.into_iter().chain(crate::module_order::plugin()).collect();
    let mut bundler = Bundler::with_plugins(options(inputs, shim, route_chunks, defines), plugins).map_err(BuildError::Bundler)?;
    let result = bundler.write().await;
    // The compiler is done with each module that Rolldown read: its report holds also when the run fails below.
    let (report, react_compiler_warnings) = match &step {
        Ok(step) => step.finish(),
        Err(state) => (off_report(state), Vec::new()),
    };
    collected.bundle_run(report.clone(), react_compiler_warnings);
    if let Some(error) = state.take_error() {
        return Err(error);
    }
    Ok(match result {
        Ok(output) => Ok(Bundled {
            output,
            assets: state.assets.clone(),
            css_files: state.css_order.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone(),
            env_warnings: state.env_report.lock().unwrap_or_else(std::sync::PoisonError::into_inner).warnings(ClientTarget::Web),
            react_compiler: report,
        }),
        Err(errors) => Err(errors.into_vec()),
    })
}

/// One's rule for the component of a route module (`one/src/utils/getPageExport.ts`): the default
/// export, else the first export whose name is unchanged by upper-casing its first character and is
/// not `loader`.
fn has_component(exports: &[impl AsRef<str>]) -> bool {
    exports.iter().map(AsRef::as_ref).any(|name| {
        name == "default" || (name != "loader" && name.chars().next().is_some_and(|first| first.to_uppercase().eq(std::iter::once(first))))
    })
}

/// A warning for each route file that the web loads and that exports no component (its chunk's
/// export list says so): One renders nothing for it. A `.web` file's plain sibling is not checked:
/// the web never loads it.
fn component_warnings(app: &Path, scan: &RouteScan, output: &[Output]) -> Vec<Diagnostic> {
    let routes: BTreeMap<String, String> = scan
        .routes
        .iter()
        .map(|r| (scan.source_of(app, &r.file).display().to_string(), r.file.to_string_lossy().replace('\\', "/")))
        .collect();
    let mut missing: Vec<&String> = output
        .iter()
        .filter_map(|o| match o {
            Output::Chunk(chunk) => Some(chunk),
            Output::Asset(_) => None,
        })
        .filter(|chunk| chunk.is_dynamic_entry && !has_component(&chunk.exports))
        .filter_map(|chunk| chunk.facade_module_id.as_ref().and_then(|id| routes.get(id.as_str())))
        .collect();
    missing.sort();
    missing
        .into_iter()
        .map(|file| {
            Diagnostic::new(
                "route_without_component",
                "the route file exports no component; One renders nothing for it. Move helpers out of app/",
            )
            .in_file(file.clone())
        })
        .collect()
}

/// The one warning that the app has a Vite config, which the build does not read: the first of
/// `vite.config.ts`, `.js` and `.mjs` that exists.
fn vite_config_warning(app: &Path) -> Option<Diagnostic> {
    ["vite.config.ts", "vite.config.js", "vite.config.mjs"].into_iter().find(|name| app.join(name).is_file()).map(|name| {
        Diagnostic::new(
            "vite_config_ignored",
            format!("{name} is not read: Ferrobase builds with its own settings and runs no Vite plugin; remove the file, or keep it for tools that need it"),
        )
        .in_file(name)
    })
}

/// Builds the app's web SPA into `out`: `index.html`, `assets/*`, the files of `public/`, the server bundle
/// (`server/<package>.js`, the chunks that the packages share, and their maps, from `build_server_bundle_with_files`;
/// its warnings join the build's) and the manifest `build.json`. The manifest lists the server bundle apart from
/// `files`, so it is never served.
/// The app needs its `node_modules` (One, React). Ports `one build` in SPA mode.
///
/// The output is a product: the same app, options and environment give the same files with the same
/// bytes, whatever the path of the app or of `out`. The build writes into a new directory beside `out`,
/// `build.json` last, and then replaces `out` as a whole, so a failed build leaves the last good output
/// as it was, and a file that is gone from `public/` is gone from `out`. `out` must be absent, empty, or a
/// Ferrobase build; any other directory is refused. See `crate::output` for the safe write, the build id
/// and the source maps (`BuildOptions::source_maps`).
///
/// The routes come from `app/` by One's rules (`scan_routes`); each route file is its own chunk,
/// `assets/route-<name>-<hash>.js`, beside `assets/entry-<hash>.js` and the shared
/// `assets/chunk-<hash>.js`. The files that the scan ignores, two dynamic names for one place, and a
/// route file that exports no component are warnings.
///
/// An import that does not resolve is an error. A missing export is an error when app code imports
/// it; when only dependencies have missing exports, the build runs again with them shimmed (as
/// `undefined`) and each one becomes a warning.
///
/// # Errors
///
/// A missing app directory, an output or source map directory that is refused or cannot be written
/// (`OutputNotABuild`, `OutputDir`, `SourceMapsDir`), a route error of `scan_routes`, app
/// code that imports server code (`BuildError::ServerCodeImported`), a React Compiler setting that cannot be
/// read or an app with React older than 19 (`ReactCompilerConfig`, `ReactCompilerReact`), or Rolldown errors
/// (`BuildError::Web`, one line for each, with the file and place).
pub async fn build_web(app: &Path, out: &Path, options: &BuildOptions) -> Result<WebOutput, BuildError> {
    build_web_with_report(app, out, options).await.map_err(|failed| failed.error)
}

/// [`build_web`], and on a failure also the warnings and the React Compiler report that the build had before the
/// error ([`FailedBuild`]): a bundle run that fails after the compiler ran keeps the compiler's report.
///
/// # Errors
///
/// As [`build_web`].
pub async fn build_web_with_report(app: &Path, out: &Path, options: &BuildOptions) -> Result<WebOutput, Box<FailedBuild>> {
    let span =
        tracing::info_span!("web_build", app = %app.display(), duration_ms = tracing::field::Empty, warnings = tracing::field::Empty);
    let started = std::time::Instant::now();
    let mut collected = Collected::default();
    let result = build_web_in_span(app, out, options, &mut collected).instrument(span.clone()).await;
    span.record("duration_ms", u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    if let Ok(output) = &result {
        span.record("warnings", output.warnings.len());
    }
    result.map_err(|error| collected.fail(error))
}

async fn build_web_in_span(app: &Path, out: &Path, options: &BuildOptions, collected: &mut Collected) -> Result<WebOutput, BuildError> {
    let BuildOptions {
        minify,
        env,
        source_maps,
        cancel: _,
        server_fields_modules,
        app_argument,
        server_bundle: _,
        react_compiler,
        cache,
        watch,
        schema_version,
        // `write_manifest` reads it from `options`.
        inputs: _,
    } = options;
    let minify = *minify;
    let app_argument = app_argument.as_str();
    // Rolldown resolves the imports of a dependency against paths that must not depend on the working directory.
    let app = app.canonicalize().map_err(|source| BuildError::AppDir { path: app.to_path_buf(), source })?;
    let app = app.as_path();
    // Everything that can refuse the destinations and the cache comes first, before any file is written.
    let destination = Destination::output(out, app)?;
    let maps_destination = match source_maps {
        SourceMaps::Directory(dir) => Some(Destination::maps(dir, &destination)?),
        SourceMaps::None | SourceMaps::Served => None,
    };
    let outputs: Vec<&Path> = std::iter::once(out)
        .chain(match source_maps {
            SourceMaps::Directory(dir) => Some(dir.as_path()),
            SourceMaps::None | SourceMaps::Served => None,
        })
        .collect();
    let react_compiler = crate::react_compiler::setting(app, *react_compiler)?;
    let cache = Cache::open(react_compiler, cache.as_deref(), &outputs, app)?;
    let client = watch.client_packages();
    let build = watch.build_identity();
    // The server build that this build makes itself (its caller gave none) resolves peer entries by the same map.
    let imports = watch.package_imports();
    check_client_packages(app, &client)?;
    let scan = scan_routes_with(app, ClientTarget::Web, &client)?;
    let tsconfig = Tsconfig::load(app)?;
    let public = PublicEnv::load(app, env, EnvMode::Production)?.with_schema_version(schema_version.as_deref());
    tracing::debug!(routes = scan.routes.len(), files = route_table_files(&scan.routes).len(), "routes");
    collected.warnings.extend(scan.warnings.iter().map(|w| Diagnostic::new("route_warning", w.clone())));
    collected.warnings.extend(vite_config_warning(app));
    let uniwind = Uniwind::detect(app)?;
    let absorbed = AbsorbedAliases::of_app(app, Side::Web)?;
    // The build writes into these directories, beside the destinations; a failure deletes them.
    let stage = destination.stage()?;
    let maps_stage = maps_destination.as_ref().map(Destination::stage).transpose()?;
    if let Some(maps) = &maps_stage {
        // The marker that tells the next build that it may replace this directory.
        let marker = maps.path().join(crate::output::MAPS_MARKER);
        std::fs::write(&marker, "Source maps of a Ferrobase build; the next build replaces this directory.\n")
            .map_err(io("write", marker))?;
    }
    let out = stage.path();
    let inputs = BuildInputs {
        app,
        out,
        minify,
        source_maps,
        scan: &scan,
        client: &client,
        build: &build,
        tsconfig: tsconfig.as_ref(),
        public: &public,
        uniwind: uniwind.as_ref(),
        absorbed: &absorbed,
        react_compiler,
        cache: cache.as_ref(),
        watch,
        mode: Mode::Production,
        refresh_runtime: None,
    };
    let bundled = match bundle_web(&inputs, collected).await {
        Ok(bundled) => bundled,
        // A server module that the caller built has no error to add.
        Err(web) if options.server_bundle.is_some() => return Err(web),
        Err(web) => return Err(with_server_errors(web, app, server_fields_modules, &imports, app_argument).await),
    };
    collected.warnings.extend(bundled.env_warnings);
    collected.keep_pending();
    collected.warnings.extend(component_warnings(app, &scan, &bundled.output.assets));
    // The chunks that the page loads, the entry among them; a source map is no chunk.
    let chunk_names: Vec<String> =
        bundled.output.assets.iter().map(|a| a.filename().to_string()).filter(|name| !name.ends_with(".map")).collect();
    let routes = route_chunks_of(app, &scan, &bundled.output.assets)?;
    // One stylesheet for the whole app, in import order; none when no CSS is imported.
    let css_files: Vec<PathBuf> = bundled.css_files.iter().map(|f| canonical(f)).collect();
    // Tailwind entries become their compiled CSS, at their place in the stylesheet.
    let marks = css::UrlMarks::new()?;
    let (compiled, style_warnings) = tailwind_styles(app, &css_files, uniwind.as_ref(), minify, &marks).await?;
    collected.warnings.extend(style_warnings.into_iter().map(|w| Diagnostic::new("style_warning", w)));
    let mut stylesheets = Vec::new();
    let maps_wanted = !matches!(source_maps, SourceMaps::None);
    if let Some(sheet) = css::bundle_css(app, &css_files, &compiled, &marks, minify, maps_wanted, &bundled.assets)? {
        // The file is named by its text without the comment, which names the map, which is named by the file.
        let name = crate::assets::asset_file_name("app", "css", sheet.code.as_bytes());
        let map = sheet.map.as_deref().map(|map| (map, format!("{name}.map")));
        let code = match (&map, source_maps) {
            (Some((_, map_name)), SourceMaps::Served) => format!("{}\n/*# sourceMappingURL={map_name} */", sheet.code),
            _ => sheet.code.clone(),
        };
        bundled.assets.emit_named(&name, code.as_bytes())?;
        if let Some((map, map_name)) = map {
            match (source_maps, &maps_stage) {
                (SourceMaps::Served, _) => {
                    bundled.assets.emit_named(&map_name, map.as_bytes())?;
                }
                (_, Some(maps)) => write_map(maps.path(), &format!("assets/{map_name}"), map.as_bytes())?,
                _ => {}
            }
        }
        stylesheets.push(format!("assets/{name}"));
    }
    let hrefs: Vec<String> = stylesheets.iter().map(|s| format!("/{s}")).collect();
    write_html(out, &chunk_names, &hrefs)?;
    let public_files = copy_public(app, out)?;
    // The maps that Rolldown wrote beside the chunks leave for their directory, as the files that they belong to stay.
    if let Some(maps) = &maps_stage {
        move_maps(out, maps.path())?;
    }
    let entry = chunk_names.iter().find(|name| name.starts_with("entry-") && name.ends_with(".js")).ok_or(BuildError::NoEntryChunk)?;
    // The server bundle (spec 5.4): in the output under the same build id, and never served (it is not in `files`).
    // It comes after the web bundle, so that a web module that imports server code gets the web guard's error.
    let server = match &options.server_bundle {
        Some(server) => server.clone(),
        None => crate::server_module::build_directory_packages(app, server_fields_modules, &imports, app_argument).await.0?,
    };
    write_server_bundle(out, &server)?;
    let server_files = ServerFiles::of_bundle(&server)?;
    collected.warnings.extend(server.warnings);
    let public_env = public.pairs();
    let manifest = write_manifest(
        out,
        ManifestParts {
            options,
            build: &build,
            public_env: &public_env,
            entry: format!("assets/{entry}"),
            styles: stylesheets.clone(),
            routes,
            server: server_files,
            react_compiler: &bundled.react_compiler.id_text(Build::Web),
            schema_version: schema_version.as_deref(),
        },
    )?;
    let mut files: Vec<String> = manifest.files.keys().chain(manifest.server.files.keys()).cloned().collect();
    files.push("build.json".into());
    files.sort();
    // The last step: the maps, then the output. Until here the destinations are as they were. The token is asked
    // here, in the same synchronous section as the swaps: a caller that has cancelled has won, and nothing changes.
    if !options.cancel.commit() {
        return Err(BuildError::Cancelled);
    }
    if let (Some(destination), Some(stage)) = (&maps_destination, maps_stage) {
        destination.replace(stage)?;
    }
    destination.replace(stage)?;
    let warnings = std::mem::take(&mut collected.warnings);
    Ok(WebOutput { files, stylesheets, public_files, warnings, public_env, manifest, react_compiler: bundled.react_compiler })
}

/// Writes each module of the server bundle and its source map (`server/<file>` and `server/<file>.map`) below `out`, and
/// each stored step module (`server/steps/<package>/<stem>.js`, with no map).
fn write_server_bundle(out: &Path, server: &crate::ServerBundle) -> Result<(), BuildError> {
    for module in &server.modules {
        if !crate::server_module::output_file_ok(&module.file) {
            return Err(BuildError::ServerBundle(vec![Diagnostic::new(
                "server_bundle_failed",
                format!("the server module {:?} is not server/<file>.js with a file of [A-Za-z0-9_-]", module.file),
            )]));
        }
        for (name, text) in [(module.file.clone(), &module.code), (format!("{}.map", module.file), &module.map)] {
            let path = out.join(&name);
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(io("create", dir))?;
            }
            std::fs::write(&path, text).map_err(io("write", path))?;
        }
    }
    for step in &server.step_modules {
        let Some(file) = step.file() else {
            return Err(BuildError::ServerBundle(vec![Diagnostic::new(
                "server_bundle_failed",
                format!("the data step {:?} of the package {:?} has no file name in server/steps/", step.key, step.package),
            )]));
        };
        let path = out.join(&file);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(io("create", dir))?;
        }
        std::fs::write(&path, &step.code).map_err(io("write", path))?;
    }
    Ok(())
}

/// One's route key of each route, with the chunk that holds the route's file (`assets/route-...js`).
fn route_chunks_of(app: &Path, scan: &RouteScan, output: &[Output]) -> Result<BTreeMap<String, String>, BuildError> {
    let chunks: BTreeMap<String, String> = output
        .iter()
        .filter_map(|o| match o {
            Output::Chunk(chunk) => chunk.facade_module_id.as_ref().map(|id| (id.to_string(), format!("assets/{}", chunk.filename))),
            Output::Asset(_) => None,
        })
        .collect();
    scan.routes
        .iter()
        .map(|route| {
            let id = scan.source_of(app, &route.file).display().to_string();
            chunks
                .get(&id)
                .map(|chunk| (route.route.clone(), chunk.clone()))
                .ok_or_else(|| BuildError::RouteChunk { route: route.route.clone() })
        })
        .collect()
}

/// Writes the source map `relative` (a path like `assets/entry-x.js.map`) below `dir`.
fn write_map(dir: &Path, relative: &str, bytes: &[u8]) -> Result<(), BuildError> {
    let target = dir.join(relative);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(io("create", parent))?;
    }
    std::fs::write(&target, bytes).map_err(io("write", target))
}

/// Moves each `.map` file of `out/assets` to the same place below `maps`.
fn move_maps(out: &Path, maps: &Path) -> Result<(), BuildError> {
    let assets = out.join("assets");
    let entries = match std::fs::read_dir(&assets) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io("read", &assets)(e)),
    };
    for entry in entries {
        let entry = entry.map_err(io("read", &assets))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".map") {
            let bytes = std::fs::read(entry.path()).map_err(io("read", entry.path()))?;
            write_map(maps, &format!("assets/{name}"), &bytes)?;
            std::fs::remove_file(entry.path()).map_err(io("write", entry.path()))?;
        }
    }
    Ok(())
}

/// The CSS that the build makes for one Tailwind entry, before it joins the app's stylesheet.
#[derive(Debug)]
pub struct EntryCss {
    /// The CSS.
    pub css: String,
    /// The console lines of uniwind's build code, as warnings.
    pub warnings: Vec<String>,
}

/// The CSS of the Tailwind entry `entry` of `app`, as the web build makes it before the CSS step joins
/// it to the app's stylesheet: with uniwind's adapter when the app lists uniwind and the file has
/// `@import "uniwind"`, else Tailwind alone. `tests/tailwind.rs` compares it with uniwind's Vite build.
///
/// # Errors
///
/// As `build_web` for the styles: a version or setup error of uniwind, a Tailwind error, a refused read.
pub async fn tailwind_entry_css(app: &Path, entry: &Path, minify: bool) -> Result<EntryCss, BuildError> {
    let app = app.canonicalize().map_err(|source| BuildError::AppDir { path: app.to_path_buf(), source })?;
    let entry = entry.canonicalize().map_err(io("read", entry))?;
    let uniwind = Uniwind::detect(&app)?;
    let (mut compiled, warnings) =
        tailwind_styles(&app, std::slice::from_ref(&entry), uniwind.as_ref(), minify, &css::UrlMarks::new()?).await?;
    let css = compiled.remove(&entry).ok_or_else(|| BuildError::Tailwind {
        file: display(&app, &entry),
        reason: "the file has no @import \"tailwindcss\" or \"uniwind\"".into(),
    })?;
    Ok(EntryCss { css, warnings })
}

/// The Tailwind entries among `css_files` (canonical, in import order) and their CSS: the file with
/// `@import "uniwind"` through the uniwind adapter (when the app lists uniwind it must have exactly one),
/// each other file with `@import "tailwindcss"` through Tailwind alone. An app with neither gets an empty
/// map and no Tailwind work. Also uniwind's console lines, as warnings.
async fn tailwind_styles(
    app: &Path,
    css_files: &[PathBuf],
    uniwind: Option<&Uniwind>,
    minify: bool,
    marks: &css::UrlMarks,
) -> Result<(BTreeMap<PathBuf, String>, Vec<String>), BuildError> {
    let entries = tailwind_entries(app, css_files, uniwind)?;
    let mut compiled = BTreeMap::new();
    let mut warnings = Vec::new();
    if let (Some(adapter), Some(entry)) = (uniwind, entries.uniwind) {
        let started = std::time::Instant::now();
        let css = adapter.web_css(app, &entry, minify, marks).await?;
        let file = display(app, &entry);
        tracing::debug!(file, ms = started.elapsed().as_millis(), "uniwind and Tailwind");
        warnings.extend(css.warnings);
        compiled.insert(entry, css.css);
    }
    if !entries.plain.is_empty() {
        check_version(app, "tailwindcss", TAILWIND_VERSION)?;
    }
    for entry in entries.plain {
        let css = tailwind::plain_css(app, &entry, minify, marks)?;
        compiled.insert(entry, css);
    }
    Ok((compiled, warnings))
}

/// The Tailwind entries among the CSS files of a build.
pub(crate) struct TailwindEntries {
    /// uniwind's CSS entry, when the app lists uniwind.
    pub(crate) uniwind: Option<PathBuf>,
    /// Each other file with `@import "tailwindcss"`, in import order.
    pub(crate) plain: Vec<PathBuf>,
}

/// The Tailwind entries among `css_files` (canonical, in import order), by the rules of [`tailwind_styles`]: the
/// file with `@import "uniwind"` (see [`uniwind_entry`]), and each other file with `@import "tailwindcss"`.
///
/// The caller checks the version of `tailwindcss` (`check_version`) when there is a plain entry.
///
/// # Errors
///
/// As [`uniwind_entry`].
pub(crate) fn tailwind_entries(app: &Path, css_files: &[PathBuf], uniwind: Option<&Uniwind>) -> Result<TailwindEntries, BuildError> {
    let mut uniwind_entries = Vec::new();
    let mut plain = Vec::new();
    for file in css_files {
        // A file that cannot be read is the CSS step's error, with its message.
        let Ok(text) = std::fs::read_to_string(file) else { continue };
        if tailwind::imports_package(&text, "uniwind") {
            uniwind_entries.push(file.clone());
        } else if tailwind::imports_package(&text, "tailwindcss") {
            plain.push(file.clone());
        }
    }
    let uniwind = uniwind_entry(app, uniwind.is_some(), &uniwind_entries)?.cloned();
    Ok(TailwindEntries { uniwind, plain })
}

/// Whether the CSS file `file` is a uniwind CSS entry: it has `@import "uniwind"`. A file that cannot be read is not.
pub(crate) fn imports_uniwind(file: &Path) -> bool {
    std::fs::read_to_string(file).is_ok_and(|text| tailwind::imports_package(&text, "uniwind"))
}

/// uniwind's CSS entry among `entries` (the CSS files that the app imports and that have `@import "uniwind"`), the
/// rule of the web and the native build: when the app lists uniwind (`listed`) there is exactly one, else none.
///
/// # Errors
///
/// `BuildError::Uniwind` for an entry when the app does not list uniwind, for no entry when it does, and for two.
pub(crate) fn uniwind_entry<'a>(app: &Path, listed: bool, entries: &'a [PathBuf]) -> Result<Option<&'a PathBuf>, BuildError> {
    match (listed, entries) {
        (false, [first, ..]) => Err(BuildError::Uniwind {
            reason: format!(
                "{} has @import \"uniwind\", but the app's package.json does not list uniwind in its dependencies",
                display(app, first)
            ),
        }),
        (true, []) => Err(BuildError::Uniwind {
            reason: "the app's package.json lists uniwind, but no CSS file that the app imports has @import \"uniwind\"; import the CSS entry (with @import \"tailwindcss\" and @import \"uniwind\") from app/_layout.tsx".into(),
        }),
        (true, [entry]) => Ok(Some(entry)),
        (true, [first, second, ..]) => Err(BuildError::Uniwind {
            reason: format!(
                "two CSS files have @import \"uniwind\" ({} and {}); uniwind has one CSS entry",
                display(app, first),
                display(app, second)
            ),
        }),
        (false, []) => Ok(None),
    }
}

/// The canonical form of a path, or the path as it is when it cannot be made canonical.
fn canonical(path: &str) -> PathBuf {
    Path::new(path).canonicalize().unwrap_or_else(|_| PathBuf::from(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(edges: &[(&str, &str)]) -> Resolutions {
        let mut resolved = Resolutions::new();
        for (from, to) in edges {
            resolved.entry((*from).to_string()).or_default().insert(format!("./{to}"), (*to).to_string());
        }
        resolved
    }

    /// Task 8b, item 3: the chain of a refused import is the shortest one from the best-ranked module that no import
    /// reaches; of two
    /// chains of one length the importer first in byte order wins; a cycle with no root gives the importer alone.
    #[test]
    fn the_import_chain_is_the_shortest_from_a_root() {
        let chain = |edges: &[(&str, &str)]| import_chain(&graph(edges), "e", "x");
        assert_eq!(chain(&[("s", "l1"), ("l1", "l2"), ("l2", "x"), ("r", "a"), ("a", "x")]), ["r", "a", "x"]);
        assert_eq!(chain(&[("r", "b"), ("b", "x"), ("r", "a"), ("a", "x")]), ["r", "a", "x"]);
        assert_eq!(chain(&[("p", "q"), ("q", "p"), ("p", "x")]), ["x"]);
        assert_eq!(chain(&[("x", "x")]), ["x"]);
        assert_eq!(chain(&[]), ["x"]);
        // Fix round 3: the roots are ranked: the entry, then a dev lazy proxy, then any other root (an orphan of a dev
        // session), whatever the length of the chain.
        assert_eq!(chain(&[("o", "x"), ("e", "a"), ("a", "b"), ("b", "x")]), ["e", "a", "b", "x"]);
        assert_eq!(chain(&[("o", "a"), ("a", "x"), ("x?rolldown-lazy=1", "x")]), ["x?rolldown-lazy=1", "x"]);
        assert_eq!(chain(&[("x?rolldown-lazy=1", "a"), ("a", "x"), ("e", "b"), ("b", "c"), ("c", "x")]), ["e", "b", "c", "x"]);
        assert_eq!(chain(&[("x?rolldown-lazy=1", "x")]), ["x?rolldown-lazy=1", "x"]);
        // Of two other roots, the shorter chain wins; of two at one depth, the root first in byte order.
        assert_eq!(chain(&[("s", "l1"), ("l1", "x"), ("r", "x")]), ["r", "x"]);
        assert_eq!(chain(&[("t", "b"), ("b", "x"), ("s", "a"), ("a", "x")]), ["s", "a", "x"]);
    }

    /// Final pass (Task 15): the lazy proxy of a route file maps to the file as the table imports it: a file of the
    /// shell, and the `ferrobase:packages/file/…` name of a file of a package outside the app (its source is outside the
    /// app). A proxy of another module, or a specifier that is not the proxy's own file, maps to nothing.
    #[test]
    fn the_lazy_proxy_of_a_route_file_maps_to_the_file_of_the_table() {
        let app = ferrobase_testlog::private_tempdir();
        let elsewhere = ferrobase_testlog::private_tempdir();
        for (root, file) in [(app.path(), "app/index.tsx"), (elsewhere.path(), "notes/routes/index.tsx")] {
            std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            std::fs::write(root.join(file), "export default function X() { return null }\n").unwrap();
        }
        let notes = ClientPackage {
            name: "notes".into(),
            version: "1.0.0".into(),
            dir: elsewhere.path().join("notes"),
            companion: None,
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
            slot_types: BTreeMap::new(),
            slots: Vec::new(),
            help_tokens: BTreeMap::new(),
            config_bools: Vec::new(),
        };
        let packages = [notes];
        let scan = crate::routes::scan_routes_with(app.path(), ClientTarget::Web, &packages).unwrap();
        let state =
            RouteState::of(app.path(), &scan, &packages, &ferrobase_data::BuildIdentity::unknown(), crate::PackageImports::default())
                .unwrap();
        let proxy = |id: &str| format!("{id}{}", rolldown_common::LAZY_PROXY_QUERY);

        let shell = app.path().join("app/index.tsx").display().to_string();
        assert_eq!(state.lazy_route_file(app.path(), &proxy(&shell), &shell).as_deref(), Some("app/index.tsx"));
        let foreign = elsewhere.path().join("notes/routes/index.tsx").display().to_string();
        assert_eq!(
            state.lazy_route_file(app.path(), &proxy(&foreign), &foreign).as_deref(),
            Some("ferrobase:packages/file/notes/routes/index.tsx")
        );
        // The twins: no proxy, a proxy of another file, and a proxy of a file that is no route.
        assert_eq!(state.lazy_route_file(app.path(), &shell, &shell), None);
        assert_eq!(state.lazy_route_file(app.path(), &proxy(&foreign), &shell), None);
        let other = app.path().join("lib/x.tsx").display().to_string();
        assert_eq!(state.lazy_route_file(app.path(), &proxy(&other), &other), None);
    }

    #[test]
    fn clear_output_removes_old_assets_and_the_index_only() {
        let dir = ferrobase_testlog::private_tempdir();
        std::fs::create_dir_all(dir.path().join("assets")).unwrap();
        std::fs::write(dir.path().join("assets/old-123.js"), "x").unwrap();
        std::fs::write(dir.path().join("index.html"), "x").unwrap();
        std::fs::write(dir.path().join("keep.txt"), "x").unwrap();
        clear_output(dir.path()).unwrap();
        assert!(!dir.path().join("assets").exists());
        assert!(!dir.path().join("index.html").exists());
        assert!(dir.path().join("keep.txt").is_file());
        // Nothing to remove is not an error.
        clear_output(dir.path()).unwrap();
    }

    #[test]
    fn app_code_is_inside_the_app_with_no_node_modules_below_it() {
        let app = Path::new("/work/app");
        assert!(is_app_code(app, "/work/app/app/index.tsx"));
        assert!(is_app_code(app, "/work/app/packages/node_modules_like/x.ts"));
        assert!(!is_app_code(app, "/work/app/node_modules/one/index.js"));
        assert!(!is_app_code(app, "/work/app/lib/node_modules/x/index.js"));
        // A linked package has its real path outside the app; a sibling directory with the app's name as prefix is outside too.
        assert!(!is_app_code(app, "/work/linked/index.js"));
        assert!(!is_app_code(app, "/work/app2/index.js"));
        assert!(!is_app_code(app, "\0virtual:one-entry"));
    }

    #[test]
    fn a_component_is_a_default_export_or_a_capitalized_one_as_one_takes_it() {
        assert!(has_component(&["default"]));
        assert!(has_component(&["loader", "NotesPage"]));
        assert!(!has_component(&["loader", "twice"]));
        assert!(!has_component(&[] as &[&str]));
    }

    #[test]
    fn the_route_artifact_stubs_are_ones() {
        assert_eq!(one_artifact_stub("/assets/notes__x_7_42_preload.js"), Some(""));
        assert_eq!(one_artifact_stub("/assets/notes_42_preload_css.js"), Some("export default Promise.resolve()"));
        assert_eq!(one_artifact_stub("/assets/notes_7_42_vxrn_loader.js"), Some("export function loader() { return undefined }"));
        assert_eq!(one_artifact_stub("/assets/_preload.js"), None);
        assert_eq!(one_artifact_stub("/assets/route-index-abc.js"), None);
    }

    #[test]
    fn the_app_name_comes_from_package_json_or_is_fixed() {
        let dir = ferrobase_testlog::private_tempdir();
        let app = dir.path().join("my-app");
        std::fs::create_dir_all(&app).unwrap();
        // The directory's name is a property of the machine: it is never in the output.
        assert_eq!(app_name(&app), "app");
        std::fs::write(app.join("package.json"), "{}").unwrap();
        assert_eq!(app_name(&app), "app");
        std::fs::write(app.join("package.json"), "{\"name\": \"notes-app\"}").unwrap();
        assert_eq!(app_name(&app), "notes-app");
    }

    #[test]
    fn the_html_has_the_entry_script_and_no_stylesheet_link_without_one() {
        let dir = ferrobase_testlog::private_tempdir();
        write_html(dir.path(), &["other.js".into(), "entry-abc.js".into()], &[]).unwrap();
        let html = std::fs::read_to_string(dir.path().join("index.html")).unwrap();
        assert!(html.contains("<script type=\"module\" src=\"/assets/entry-abc.js\"></script>"));
        assert!(!html.contains("rel=\"stylesheet\""));
        // The refresh script of dev mode is never in the production page (the blocker of Task 30).
        assert!(!html.contains(crate::dev::REFRESH_PATH) && !html.contains("__ferrobase"), "{html}");
        write_html(dir.path(), &["entry-abc.js".into()], &["/assets/a.css".into()]).unwrap();
        let html = std::fs::read_to_string(dir.path().join("index.html")).unwrap();
        assert!(html.contains("<link rel=\"stylesheet\" href=\"/assets/a.css\">"));
    }

    #[test]
    fn the_html_needs_an_entry_chunk() {
        let dir = ferrobase_testlog::private_tempdir();
        assert!(write_html(dir.path(), &["other.js".into()], &[]).is_err());
    }
}
