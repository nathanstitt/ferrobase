//! The server code of an app (spec 5.1 to 5.3, plan 4a-2): the code of each package that has server code, bundled by
//! Rolldown in one build with one entry for each package and the chunks that the packages share, in memory. The import of
//! `ferrobase:server` of a file of package `p` stays in the output as an import of `ferrobase:server/<p>`: the runtime
//! gives each package its own instance of the module.
//!
//! What keeps one package from the code of another (plan 4a-2, ruling 7):
//! - a file of a package that imports a file of another package, by a path, by a link or through a file that no package
//!   owns, is `server_cross_package_import`;
//! - a file that is no file of a package (an npm module, a file of the app outside `packages/`) that imports
//!   `ferrobase:server` is `server_import_outside_package`;
//! - the app directory `server/` is `server_dir_removed`;
//! - each output module imports only what the runtime gives it: an entry its own instance and the chunks, a chunk the
//!   chunks.
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use oxc::{
    allocator::Allocator,
    ast::ast::{
        Argument, ArrowFunctionExpression, CallExpression, ExportAllDeclaration, ExportFromDeclaration, Expression, Function,
        ImportDeclaration, ImportExpression, TryStatement,
    },
    ast_visit::{Visit, walk},
    parser::Parser,
    span::SourceType,
    syntax::scope::ScopeFlags,
};
use rolldown::{
    Bundler, BundlerOptions, BundlerTransformOptions, InputItem, OutputFormat, Platform, RawMinifyOptions, ResolveOptions,
    SourceMapPathTransform, SourceMapType,
    plugin::{
        __inner::Pluginable, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn,
        HookTransformArgs, HookTransformOutput, HookTransformOutputMap, HookTransformReturn, HookUsage, Plugin, PluginContext,
        PluginContextResolveOptions, PluginHookMeta, PluginOrder, SharedLoadPluginContext, SharedTransformPluginContext,
    },
};
use rolldown_common::{ImportKind, Output, ResolvedExternal, TsConfig, side_effects::HookSideEffects};
use rolldown_error::BuildDiagnostic;
use tracing::Instrument;

use crate::{
    client_packages::ClientPackage,
    diagnostic::Diagnostic,
    error::{BuildError, CrossPackageImport, PackageImportFacts, io},
    package_imports::{
        Importer, Judged, PackageImports, Side,
        optional::{self, OptionalJudge},
    },
    packages_module::PACKAGES_MODULE,
    resolve::Tsconfig,
    schema_bundle::Reads,
    server_npm::{NODE_BUILTINS, Package, is_node_builtin, package_root},
    sources::{
        Refusal, check_package_file, check_read, check_script, display, in_package_source, linked_package_label, node_package_root,
        path_from,
    },
    web::{SERVER_MODULE, is_script, map_source_name, split_query},
};

/// One package of the server build: its name, its directory, its entry file and the text that its
/// `server/ferrobase-fields.ts` must have.
#[derive(Debug, Clone, Copy)]
pub struct ServerPackageInput<'a> {
    /// The name of the package. The build checks it against the grammar of a package name before it makes a module name
    /// of it.
    pub name: &'a str,
    /// The directory of the package: `packages/<name>` of the app, or the directory that the app links there.
    pub dir: &'a Path,
    /// The entry file, relative to `dir`: the `server` of the manifest of the package (ruling 15). `None`: the package has
    /// no entry file (it can still have data steps).
    pub entry: Option<&'a str>,
    /// The version of the package (its manifest). The build records it, and `serve` loads a build only for the version that
    /// the app has. A build with no manifest (the directory fallback of the web build) gives `""`.
    pub version: &'a str,
    /// The text that `server/ferrobase-fields.ts` of the package must have: the text that `ferrobase types` writes for
    /// the schemas that the package can address. When server code of the package imports the module and the file is
    /// absent or has another text, the build fails with `server_fields_stale`. `None`: no check.
    pub fields_module: Option<&'a str>,
    /// The seed file, relative to `dir`: the `seed` of the manifest (plan 4d). The generated entry of the package registers
    /// a lazy import of it with `__registerSeed`. `None`: the package has no seed.
    pub seed: Option<&'a str>,
}

/// One output module: `server/<file>`, its code and its map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputModule {
    /// `server/<file>`, `<file>` of `[A-Za-z0-9_-]+\.js`.
    pub file: String,
    /// The module text.
    pub code: String,
    /// The source map (version 3, no `sourcesContent`); paths are relative to the app.
    pub map: String,
}

/// One package of a server build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerBundlePackage {
    /// The package.
    pub name: String,
    /// The entry module: `server/<package>.js`.
    pub entry: String,
    /// The version of the package that the code was built from ([`ServerPackageInput::version`]).
    pub version: String,
}

/// The standalone module of one data step whose module exports a `down` (plan 4c, ruling 11). The migration ledger keeps
/// its code, so that a downgrade can run the `down` after the `.data.ts` file is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepModule {
    /// `<package>/<file stem>`: the key under which the step registers.
    pub key: String,
    /// The package of the step.
    pub package: String,
    /// The module text. Its only import is `ferrobase:server/<package>`.
    pub code: String,
}

impl StepModule {
    /// The file of the module in the output: `server/steps/<package>/<stem>.js`. `None` when the key is not
    /// `<package>/<stem>`, or the names do not fit the form of a file of the server bundle.
    #[must_use]
    pub fn file(&self) -> Option<String> {
        let stem = self.key.strip_prefix(self.package.as_str())?.strip_prefix('/')?;
        let name = format!("{stem}.js");
        (file_name_ok(&format!("{}.js", self.package)) && file_name_ok(&name)).then(|| format!("{STEPS_DIR}/{}/{name}", self.package))
    }
}

/// The directory of the stored step modules, relative to the output.
pub(crate) const STEPS_DIR: &str = "server/steps";

/// The server build of an app (ruling 7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerBundle {
    /// Each package, with its entry file and its version, in the order of the input (dependency order).
    pub packages: Vec<ServerBundlePackage>,
    /// The entry module of each package (in the order of `packages`), then the chunks that the packages share (in the
    /// order of their names).
    pub modules: Vec<OutputModule>,
    /// The standalone module of each data step that has a `down`, in the order of the packages and then of the file names.
    pub step_modules: Vec<StepModule>,
    /// `server_install_script` and other warnings.
    pub warnings: Vec<Diagnostic>,
}

/// The module of the field references that `ferrobase types` writes (spec 6.10), relative to its package.
pub(crate) const FIELDS_MODULE: &str = "server/ferrobase-fields.ts";

/// The server code of the app, by canonical path, for the guard of the web and native builds: each file under the
/// canonical `server/` of each package that the build knows (spec 5.1): a directory of `packages/`, and each package of
/// the map and of the client packages, wherever it lives (`node_modules`, an operator store); and each file of the
/// package that its server module graph
/// reaches: the entry (the `server` of its manifest, any file of the package), the data steps, and what they import by a
/// relative path (`import type` and `export type … from` are none, and the walk does not enter a client-only folder:
/// plan wrong-side-imports, ruling 10). The path is the real file, wherever it is, so a file is server code by this path, not by where its
/// import points.
#[derive(Debug, Clone, Default)]
pub(crate) struct ServerCode {
    /// The canonical `server/` directory of each package that has one.
    roots: Vec<PathBuf>,
    /// The canonical files of the server module graph of each package.
    graph: BTreeSet<PathBuf>,
    /// The files of `graph` that it reaches only through an inline type import, with its forms (`Graph::inline_only`).
    inline_only: BTreeMap<PathBuf, InlineForms>,
}

/// The inline type forms on the paths by which server code reaches a file: `import { type X } from` and
/// `export { type X } from`. None: a plain path (or no inline form so far).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct InlineForms {
    import: bool,
    export: bool,
}

impl InlineForms {
    const IMPORT: Self = InlineForms { import: true, export: false };
    const EXPORT: Self = InlineForms { import: false, export: true };

    fn is_plain(self) -> bool {
        !self.import && !self.export
    }

    fn union(self, other: Self) -> Self {
        InlineForms { import: self.import || other.import, export: self.export || other.export }
    }

    /// The hint of a refused import of a file that server code reaches only by these forms (none for a plain path).
    fn hint(self) -> Option<&'static str> {
        match (self.import, self.export) {
            (true, false) => Some(INLINE_IMPORT_HINT),
            (false, true) => Some(INLINE_EXPORT_HINT),
            (true, true) => Some(INLINE_BOTH_HINT),
            (false, false) => None,
        }
    }
}

/// The hint of a refused import of a file that server code reaches only through `import { type X } from`.
const INLINE_IMPORT_HINT: &str = "server code reaches this file only by an inline type import (`import { type X } from …`), \
which the server build keeps as a bare import, so the file runs on the server; in that server file, write `import type`";

/// The hint of a refused import of a file that server code reaches only through `export { type X } from`.
const INLINE_EXPORT_HINT: &str = "server code reaches this file only by an inline type re-export (`export { type X } from …`), \
which the server build keeps as a bare import, so the file runs on the server; in that server file, write `export type`";

/// The hint of a refused import of a file that server code reaches only through both inline type forms.
const INLINE_BOTH_HINT: &str = "server code reaches this file only by inline type imports and re-exports \
(`import { type X } from …`, `export { type X } from …`), which the server build keeps as bare imports, so the file runs \
on the server; in those server files, write `import type` and `export type`";

/// The extensions that a relative import of server code may leave out, as the server build resolves them.
const SOURCE_EXTENSIONS: [&str; 5] = [".ts", ".tsx", ".mjs", ".js", ".json"];

/// Where the server code of one package starts, as its compiled manifest says, relative to the package.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerStart {
    /// The `server` of the manifest. `None`: the default entry `server/index.ts`.
    pub server: Option<String>,
    /// The `seed` of the manifest. `None`: the default `seed.ts`.
    pub seed: Option<String>,
}

impl ServerStart {
    /// The starts that a manifest names (`None`: the default).
    #[must_use]
    pub fn of(server: Option<&str>, seed: Option<&str>) -> Self {
        ServerStart { server: server.map(String::from), seed: seed.map(String::from) }
    }
}

/// The starts of the server code of each package, by package name. The caller that loads the manifests gives it in the
/// options of a build (`ferrobase_build` does not evaluate manifests). A package with no entry here has the default
/// starts.
pub type ServerEntries = BTreeMap<String, ServerStart>;

impl ServerCode {
    /// # Errors
    /// `BuildError::Io` when `packages/`, a package directory, a client-only folder or a file of the server graph cannot
    /// be read: a guard that knows no server code would let it into the bundle. `server_bundle_failed` for a client-only
    /// folder whose real directory is outside its package.
    pub(crate) fn load(
        app: &Path,
        declared: &ServerEntries,
        imports: &PackageImports,
        client: &[ClientPackage],
    ) -> Result<Self, BuildError> {
        let mut code = Self::default();
        let default = ServerStart::default();
        // Each package with JS server code that the build knows, wherever it lives: a directory of `packages/` (the server
        // build of a caller with no package set builds those), and each JS package of the map and of the client packages,
        // so an npm package of the base set and an operator package too (final review I1). A Rust package has no JS server
        // code: the `server/` of its companion is client code (fix round 1 of Task 10b). Its map entry is the companion,
        // and it is the client package with a `companion`. One directory under two names is read with the starts of each:
        // more server code, never less.
        let rust: BTreeSet<&str> =
            client.iter().filter(|package| package.companion.is_some()).map(|package| package.name.as_str()).collect();
        let mut packages = BTreeSet::new();
        for (name, dir) in crate::schema_bundle::package_dirs(app)? {
            packages.insert((name, dir.canonicalize().map_err(io("read", &dir))?));
        }
        let installed = imports.packages().iter().map(|package| (&package.name, &package.dir));
        let js =
            installed.chain(client.iter().map(|package| (&package.name, &package.dir))).filter(|(name, _)| !rust.contains(name.as_str()));
        for (name, dir) in js {
            match dir.canonicalize() {
                Ok(canonical) => {
                    packages.insert((name.clone(), canonical));
                }
                // A package with no directory has no file to guard; the build that reads it reports it.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(io("read", dir)(error)),
            }
        }
        let mut plain = BTreeSet::new();
        for (name, package) in &packages {
            let server = package.join("server");
            if server.is_dir() {
                code.roots.push(server.canonicalize().map_err(io("read", &server))?);
            }
            // Ruling 10: the walk does not enter a client-only folder of the package (from the map only, ruling 16).
            let relative = imports.packages().iter().find(|mapped| &mapped.name == name).map_or(&[][..], |mapped| &mapped.client_only);
            let stops = client_folders(name, package, relative)?;
            let graph = server_graph(package, declared.get(name).unwrap_or(&default), &stops)?;
            plain.extend(graph.files.iter().filter(|file| !graph.inline_only.contains_key(*file)).cloned());
            code.graph.extend(graph.files);
            for (file, forms) in graph.inline_only {
                let known = code.inline_only.entry(file).or_default();
                *known = known.union(forms);
            }
        }
        // One directory under two names: a file that one listing reaches by a plain path is no inline-only file.
        code.inline_only.retain(|file, _| !plain.contains(file));
        Ok(code)
    }

    /// The hint of a refused import of the server file `canonical`, when the server graph reaches it only through an
    /// inline type form (review I1 of Task 3): the fix is `import type` for `import { type X } from`, and
    /// `export type` for `export { type X } from`.
    pub(crate) fn inline_type_hint(&self, canonical: &Path) -> Option<&'static str> {
        let in_root = self.roots.iter().any(|root| canonical.starts_with(root));
        if in_root {
            return None;
        }
        self.inline_only.get(canonical).and_then(|forms| forms.hint())
    }

    /// Whether `canonical` (a canonical path) is server code: a file under the `server/` directory of a package, or a file
    /// of the server module graph of a package. The canonical path has the case on disk, so an import with other letter
    /// case is judged by the real file.
    pub(crate) fn contains(&self, canonical: &Path) -> bool {
        self.graph.contains(canonical) || self.roots.iter().any(|root| canonical.starts_with(root))
    }
}

/// The entry of the server code of a package that its manifest does not name.
const DEFAULT_ENTRY: &str = "server/index.ts";

/// The seed file that a manifest without a `seed` gets.
const SEED_FILE: &str = "seed.ts";

/// The files that the server code of the package at `package` (canonical) starts from: its entry (the `server` of its
/// manifest), its data steps and its seed. A file that does not exist is no start; one that cannot be read is an error.
fn server_entries(package: &Path, start: &ServerStart) -> Result<Vec<PathBuf>, BuildError> {
    let entry = start.server.as_deref().unwrap_or(DEFAULT_ENTRY);
    let seed = start.seed.as_deref().unwrap_or(SEED_FILE);
    let mut names = vec![entry.to_string(), seed.to_string()];
    let migrations = package.join(MIGRATIONS_DIR);
    match std::fs::read_dir(&migrations) {
        Ok(entries) => {
            for found in entries {
                let name = found.map_err(io("read", &migrations))?.file_name().to_string_lossy().into_owned();
                if name.ends_with(DATA_STEP_SUFFIX) {
                    names.push(format!("{MIGRATIONS_DIR}/{name}"));
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(io("read", &migrations)(error)),
    }
    let mut files = Vec::new();
    for name in names {
        let path = package.join(&name);
        match path.canonicalize() {
            Ok(file) if in_package_source(package, &file) => files.push(file),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io("read", &path)(error)),
        }
    }
    Ok(files)
}

/// The canonical files of the server module graph of the package at `package` (canonical): each entry of
/// [`server_entries`] and each file of the package that a file of the graph imports by a relative path. An import that a
/// bare name or a tsconfig alias gives is not followed here: the server build refuses it when it leaves the package.
/// A form that the server build erases (`import type`, `export type … from`) is not followed, and no file of the
/// canonical client-only folders `stops` is entered (ruling 10): the server build refuses a value import of such a file.
///
/// # Errors
/// `BuildError::Io` for a file of the graph that cannot be read.
fn server_graph(package: &Path, start: &ServerStart, stops: &[PathBuf]) -> Result<Graph, BuildError> {
    import_graph(package, server_entries(package, start)?, &Walk { stops, skip_type_only: true })
}

/// The canonical files of the schema graph of the package at `package` (canonical): its `schema` file (relative to the
/// package) and each file of the package that a file of the graph imports by a relative path. A schema file that does
/// not exist gives an empty graph.
///
/// # Errors
/// `BuildError::Io` for a file of the graph that cannot be read.
pub(crate) fn schema_graph(package: &Path, schema: &str) -> Result<BTreeSet<PathBuf>, BuildError> {
    let path = package.join(schema);
    let start = match path.canonicalize() {
        Ok(file) if in_package_source(package, &file) => vec![file],
        Ok(_) => Vec::new(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(io("read", &path)(error)),
    };
    Ok(import_graph(package, start, &Walk { stops: &[], skip_type_only: false })?.files)
}

/// How `import_graph` walks.
struct Walk<'a> {
    /// The canonical folders that the walk does not enter.
    stops: &'a [PathBuf],
    /// Whether a form that the server build erases (`import type`, `export type … from`, `export type *`) is no import.
    skip_type_only: bool,
}

/// The files of an import graph, and the ones that it reaches only through an inline type import.
#[derive(Debug, Default)]
struct Graph {
    files: BTreeSet<PathBuf>,
    /// The files that each path from a start reaches through an import whose names are all inline `type`
    /// (`import { type X } from`, `export { type X } from`), with the inline forms of those paths. The server build keeps
    /// such an import as a bare import, so the file is server code; its fix is `import type` or `export type` (review
    /// I1 of Task 3).
    inline_only: BTreeMap<PathBuf, InlineForms>,
}

/// The files of the package at `package` that the files `pending` reach by relative imports, `pending` included.
fn import_graph(package: &Path, pending: Vec<PathBuf>, walk: &Walk<'_>) -> Result<Graph, BuildError> {
    let resolver = oxc_resolver::Resolver::new(oxc_resolver::ResolveOptions {
        extensions: SOURCE_EXTENSIONS.map(String::from).to_vec(),
        // `tsc` maps `./x.js` to `./x.ts`.
        extension_alias: vec![(".js".to_string(), [".ts", ".tsx", ".js"].map(String::from).to_vec())],
        ..oxc_resolver::ResolveOptions::default()
    });
    // Each file with the inline forms of the paths that reach it so far (none: a plain path). A file is walked again
    // when a plain path reaches it, or a path with a form that it did not have, from its imports that were read once.
    // The forms only grow until they become plain, so each file is walked at most four times.
    let mut reached: BTreeMap<PathBuf, InlineForms> = BTreeMap::new();
    let mut imports: BTreeMap<PathBuf, Vec<(PathBuf, InlineForms)>> = BTreeMap::new();
    let mut pending: Vec<(PathBuf, InlineForms)> = pending.into_iter().map(|file| (file, InlineForms::default())).collect();
    while let Some((file, forms)) = pending.pop() {
        let forms = match reached.get(&file) {
            Some(known) if known.is_plain() => continue,
            Some(known) if !forms.is_plain() && known.union(forms) == *known => continue,
            Some(known) if !forms.is_plain() => known.union(forms),
            _ => forms,
        };
        reached.insert(file.clone(), forms);
        if !imports.contains_key(&file) {
            let found = file_imports(package, &file, walk, &resolver)?;
            imports.insert(file.clone(), found);
        }
        for (target, by_inline) in imports.get(&file).into_iter().flatten() {
            pending.push((target.clone(), forms.union(*by_inline)));
        }
    }
    let inline_only = reached.iter().filter(|(_, forms)| !forms.is_plain()).map(|(file, forms)| (file.clone(), *forms)).collect();
    Ok(Graph { files: reached.into_keys().collect(), inline_only })
}

/// The files of the package at `package` that the file `file` imports by a relative path, each with the inline type form
/// of the import (none for a plain import).
fn file_imports(
    package: &Path,
    file: &Path,
    walk: &Walk<'_>,
    resolver: &oxc_resolver::Resolver,
) -> Result<Vec<(PathBuf, InlineForms)>, BuildError> {
    let text = std::fs::read_to_string(file).map_err(io("read", file))?;
    let Some(dir) = file.parent() else { return Ok(Vec::new()) };
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(file).unwrap_or_else(|_| SourceType::ts());
    let parsed = Parser::new(&allocator, &text, source_type).parse();
    let mut scan = ImportScan { skip_type_only: walk.skip_type_only, ..ImportScan::default() };
    scan.visit_program(&parsed.program);
    let plain = scan.specifiers.into_iter().filter_map(|(specifier, _)| specifier).map(|specifier| (specifier, InlineForms::default()));
    let inline = scan.inline_type_specifiers.into_iter();
    let mut found = Vec::new();
    for (specifier, by_inline) in plain.chain(inline).filter(|(text, _)| text.starts_with("./") || text.starts_with("../")) {
        let target = resolver.resolve(dir, &specifier).ok().and_then(|resolution| resolution.full_path().canonicalize().ok());
        found.extend(
            target
                .filter(|target| in_package_source(package, target) && !walk.stops.iter().any(|folder| target.starts_with(folder)))
                .map(|target| (target, by_inline)),
        );
    }
    Ok(found)
}

/// The name of an entry module for Rolldown, and the prefix of its id: `virtual:ferrobase-server-entry/<package>`. Only an
/// input of the build resolves to it (a source that names it is an unresolved import).
const ENTRY_PREFIX: &str = "virtual:ferrobase-server-entry/";
const ENTRY_PREFIX_RESOLVED: &str = "\0virtual:ferrobase-server-entry/";
/// The id that Rolldown gives a module that a `browser` field maps to `false`.
const EMPTY_MODULE_PREFIX: &str = "\0rolldown/empty.js?";
/// The prefix of the name of the instance of `ferrobase:server` of a package.
const INSTANCE_PREFIX: &str = "ferrobase:server/";
/// The end of the name of a data step file, and the directory of the migrations of a package.
const DATA_STEP_SUFFIX: &str = ".data.ts";
const MIGRATIONS_DIR: &str = "migrations";
/// The source map of a module with no mapped source: version 3, with no source.
const EMPTY_MAP: &str = r#"{"version":3,"sources":[],"names":[],"mappings":""}"#;

/// The directory that Rolldown names the output in, relative to the app. `generate` writes no file, so it never
/// exists; the map's sources are made relative to the app from it.
const OUTPUT_DIR: &str = ".ferrobase-server";

/// The Rolldown warnings that are errors of the server bundle, in app code and in `node_modules` alike.
const FATAL_WARNINGS: [&str; 2] = ["UNRESOLVED_IMPORT", "MISSING_EXPORT"];

/// One package of the build: its name, its canonical directory, and whether it is an input of the build (it has server
/// code: an entry module). A package of the map that is no input owns its files only (ruling 13 of plan package-imports).
#[derive(Debug)]
struct Owner {
    name: String,
    dir: PathBuf,
    input: bool,
    /// The canonical client-only folders of the package (`client.only` of its map entry): server code may not import a
    /// file in one (plan wrong-side-imports, ruling 4).
    client_only: Vec<PathBuf>,
}

/// The packages of a build, by canonical directory, and the canonical app: the owner of a file, and the name of a file
/// as an error and a source map name it. The inputs come first, in the order of the build.
#[derive(Debug)]
struct Owners {
    app: PathBuf,
    packages: Vec<Owner>,
    /// The canonical client-only folders of the app (`ferrobase.clientOnly` of the map): server code may not import a
    /// file in one (Q11 of plan wrong-side-imports).
    app_client_only: Vec<PathBuf>,
}

impl Owners {
    /// The packages `inputs` of `app` (canonical), then each package of the map `imports` that is no input.
    ///
    /// A package of the map whose directory holds the app or the directory of another package is left out: only the
    /// companion of a Rust package can have such a directory (its link leads to the app, to a directory above it or to
    /// another package), it publishes no entry, and each client build refuses that layout (`rust_client_dir`). As an
    /// owner it would give its instance to the files of the app or take the files of another package.
    ///
    /// # Errors
    /// A name that breaks the grammar of a package name, a name twice, a directory that cannot be made canonical.
    fn new(app: &Path, inputs: &[ServerPackageInput<'_>], imports: &PackageImports) -> Result<Owners, BuildError> {
        let failed = |message: String| BuildError::ServerBundle(vec![Diagnostic::new("server_bundle_failed", message)]);
        let mut packages: Vec<Owner> = Vec::new();
        for input in inputs {
            if let Err(error) = ferrobase_data::PackageName::parse(input.name) {
                return Err(failed(format!("{}: the package name {:?} cannot name server code", error, input.name)));
            }
            if packages.iter().any(|owner| owner.name == input.name) {
                return Err(failed(format!("the package name {:?} is in the server build twice", input.name)));
            }
            let dir = input.dir.canonicalize().map_err(io("read", input.dir))?;
            packages.push(Owner { name: input.name.to_string(), dir, input: true, client_only: Vec::new() });
        }
        for package in imports.packages() {
            if packages.iter().any(|owner| owner.name == package.name) {
                continue;
            }
            // The map holds the packages of the installed set, so the directory exists; one that is gone holds no file.
            let Ok(dir) = package.dir.canonicalize() else { continue };
            if app.starts_with(&dir) || packages.iter().any(|owner| owner.dir.starts_with(&dir)) {
                continue;
            }
            packages.push(Owner { name: package.name.clone(), dir, input: false, client_only: Vec::new() });
        }
        // Ruling 16: the folders come from the map only, once per build, so each judgement of the build uses one set.
        for owner in &mut packages {
            if let Some(package) = imports.packages().iter().find(|package| package.name == owner.name) {
                owner.client_only = client_folders(&owner.name, &owner.dir, &package.client_only)?;
            }
        }
        let app_client_only = app_client_folders(app, &packages, imports.shell_client_only())?;
        Ok(Owners { app: app.to_path_buf(), packages, app_client_only })
    }

    /// The package (by index; `None`: the app) and the canonical client-only folder that hold the canonical file
    /// `canonical`.
    fn client_folder_of(&self, canonical: &Path) -> Option<(Option<usize>, &Path)> {
        let of_package = self.packages.iter().enumerate().find_map(|(index, owner)| {
            owner.client_only.iter().find(|folder| canonical.starts_with(folder)).map(|folder| (Some(index), folder.as_path()))
        });
        of_package
            .or_else(|| self.app_client_only.iter().find(|folder| canonical.starts_with(folder)).map(|folder| (None, folder.as_path())))
    }

    /// The `why` of a refused import of a file in the client-only folder `folder` of the package `index` (`None`: of the
    /// app).
    fn client_folder_why(&self, index: Option<usize>, folder: &Path) -> String {
        let Some(index) = index else {
            let relative = folder.strip_prefix(&self.app).map_or_default(|relative| relative.to_string_lossy().replace('\\', "/"));
            return format!("{} is a client-only folder of the app (ferrobase.clientOnly)", shown(&relative));
        };
        let owner = &self.packages[index];
        let relative = folder.strip_prefix(&owner.dir).map_or_default(|relative| relative.to_string_lossy().replace('\\', "/"));
        let name = &owner.name;
        format!("packages/{name}/{} is a client-only folder of the package {name} (client.only)", shown(&relative))
    }

    /// The inputs of the build, with their index.
    fn inputs(&self) -> impl Iterator<Item = (usize, &Owner)> {
        self.packages.iter().enumerate().filter(|(_, owner)| owner.input)
    }

    /// The index of the package whose directory holds `file`: the deepest one. A file under the `node_modules` of a
    /// package is an npm module, no file of the package: it gets no instance of `ferrobase:server`.
    fn owner_of(&self, file: &Path) -> Option<usize> {
        self.packages
            .iter()
            .enumerate()
            .filter(|(_, owner)| in_package_source(&owner.dir, file))
            .max_by_key(|(_, owner)| owner.dir.components().count())
            .map(|(index, _)| index)
    }

    /// `packages/<name>/<path>` for a file of a package (not under its `node_modules`), else the name of `module_name`.
    fn name(&self, file: &Path) -> String {
        self.in_package_name(file).unwrap_or_else(|| module_name(&self.app, file))
    }

    fn in_package_name(&self, file: &Path) -> Option<String> {
        let owner = &self.packages[self.owner_of(file)?];
        let rest = file.strip_prefix(&owner.dir).ok()?;
        Some(format!("packages/{}/{}", owner.name, rest.to_string_lossy().replace('\\', "/")))
    }

    /// The name of a source of a source map, from the directory of the map.
    fn source_name(&self, map_dir: &Path, source: &str) -> String {
        if let Some(at) = source.find('\0') {
            return source[at + 1..].to_string();
        }
        let file = crate::sources::normalize(&map_dir.join(source));
        self.in_package_name(&file).unwrap_or_else(|| map_source_name(&self.app, map_dir, source))
    }

    /// The id of the virtual entry of package `index`.
    fn root(&self, index: usize) -> String {
        format!("{ENTRY_PREFIX_RESOLVED}{}", self.packages[index].name)
    }

    /// The ids of the entries of the inputs.
    fn roots(&self) -> Vec<String> {
        self.inputs().map(|(index, _)| self.root(index)).collect()
    }

    /// The owner of the module `id` (no virtual module).
    fn owner_of_id(&self, id: &str) -> Option<usize> {
        if id.starts_with('\0') {
            return None;
        }
        let file = Path::new(split_query(id).0);
        self.owner_of(&file.canonicalize().unwrap_or_else(|_| file.to_path_buf()))
    }
}

/// The canonical client-only folders `relative` (the `client.only` texts of the manifest) of the package `name` at the
/// canonical `dir`. A folder that does not exist holds no file (ruling 17).
///
/// # Errors
/// `BuildError::Io` for a folder that cannot be made canonical for another reason (fail closed); `server_bundle_failed`
/// for a folder whose real directory is outside the package (a link changed after the manifest load): a folder of one
/// package never names a file of another package or of the app.
fn client_folders(name: &str, dir: &Path, relative: &[String]) -> Result<Vec<PathBuf>, BuildError> {
    let mut folders = Vec::new();
    for text in relative {
        let path = dir.join(text);
        match path.canonicalize() {
            Ok(folder) if folder.starts_with(dir) => folders.push(folder),
            Ok(_) => {
                return Err(failed(format!(
                    "the client-only folder {} of the package {name} (client.only) leads outside the package",
                    shown(text)
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io("read", &path)(error)),
        }
    }
    Ok(folders)
}

/// The canonical client-only folders `relative` of the app (the checked `ferrobase.clientOnly` texts) at the canonical
/// `app`, beside the owners `packages` of the build. A folder that does not exist holds no file (ruling 17).
///
/// # Errors
/// `BuildError::Io` for a folder that cannot be made canonical for another reason (fail closed); `server_bundle_failed`
/// for a folder whose real directory (a link changed after the load) is the app, is outside it, or is, holds or is inside
/// the directory of a package: a folder of the app never names a file of a package.
fn app_client_folders(app: &Path, packages: &[Owner], relative: &[String]) -> Result<Vec<PathBuf>, BuildError> {
    let mut folders = Vec::new();
    for text in relative {
        let path = app.join(text);
        match path.canonicalize() {
            Ok(folder)
                if folder != app
                    && folder.starts_with(app)
                    && packages.iter().all(|owner| !owner.dir.starts_with(&folder) && !folder.starts_with(&owner.dir)) =>
            {
                folders.push(folder);
            }
            Ok(_) => {
                return Err(failed(format!(
                    "the client-only folder {} of the app (ferrobase.clientOnly) leads outside the app or into a package",
                    shown(text)
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io("read", &path)(error)),
        }
    }
    Ok(folders)
}

/// The inputs (by index) whose entry reaches each module of the import graph `edges`: a walk from each root.
fn reach_of(owners: &Owners, edges: &BTreeMap<String, BTreeSet<String>>) -> BTreeMap<String, BTreeSet<usize>> {
    let mut reach: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    for (index, _) in owners.inputs() {
        let root = owners.root(index);
        let mut queue = VecDeque::from([root.as_str()]);
        let mut visited = BTreeSet::from([root.as_str()]);
        while let Some(id) = queue.pop_front() {
            reach.entry(id.to_string()).or_default().insert(index);
            for child in edges.get(id).into_iter().flatten() {
                if visited.insert(child.as_str()) {
                    queue.push_back(child.as_str());
                }
            }
        }
    }
    reach
}

/// The input that a chunk of `module_ids` is for: the one input that reaches each of its modules, when the chunk holds
/// a file of it. `None`: a shared chunk.
fn chunk_input(owners: &Owners, reach: &BTreeMap<String, BTreeSet<usize>>, module_ids: &[&str]) -> Option<usize> {
    let mut reached: BTreeSet<usize> = BTreeSet::new();
    for id in module_ids.iter().filter(|id| !id.starts_with('\0')) {
        reached.extend(reach.get(*id).into_iter().flatten());
    }
    if reached.len() != 1 {
        return None;
    }
    let only = reached.first().copied()?;
    module_ids.iter().any(|id| owners.owner_of_id(id) == Some(only)).then_some(only)
}

/// The name of the file of a chunk that is not an entry, by the inputs that reach it (ruling 13 of plan package-imports):
/// `<package>_[hash].js` for a chunk that holds a file of a package and that only that package reaches (it gets the
/// instance of that package), else `chunk-[hash].js` (no instance). Rolldown names the chunks after it has loaded each
/// module, so `seen` holds the whole graph; the reach of each module is computed once for the build.
fn chunk_filenames(owners: Arc<Owners>, seen: Arc<Mutex<Seen>>) -> rolldown_common::ChunkFilenamesOutputOption {
    let reach: Arc<std::sync::OnceLock<BTreeMap<String, BTreeSet<usize>>>> = Arc::default();
    rolldown_common::ChunkFilenamesOutputOption::Fn(Arc::new(move |chunk| {
        let reach = reach.get_or_init(|| reach_of(&owners, &seen.lock().unwrap_or_else(PoisonError::into_inner).edges));
        let ids: Vec<&str> = chunk.module_ids.iter().map(|id| -> &str { id.as_ref() }).collect();
        let template = match chunk_input(&owners, reach, &ids) {
            Some(index) => format!("{}_[hash].js", owners.packages[index].name),
            None => "chunk-[hash].js".to_string(),
        };
        Box::pin(async move { Ok(template) })
    }))
}

/// The package that a chunk file is named for: `server/<package>_<hash>.js`.
fn chunk_package(file: &str) -> Option<&str> {
    file.split_once('_').map(|(name, _)| name)
}

/// Rolldown's hook that renames the sources of each map.
fn source_path_transform(owners: Arc<Owners>) -> SourceMapPathTransform {
    SourceMapPathTransform::new(Arc::new(move |sources: Vec<String>, map_path: &str| {
        let owners = owners.clone();
        let map_dir = Path::new(map_path).parent().map_or_default(Path::to_path_buf);
        Box::pin(async move { Ok(sources.iter().map(|source| owners.source_name(&map_dir, source)).collect()) })
    }))
}

/// What the plugin saw while Rolldown loaded the modules. Rolldown resolves in parallel, so each list is sorted
/// before it is read.
#[derive(Debug, Default)]
struct Seen {
    /// The import graph: each importer's module id, with the module ids that its imports resolved to.
    edges: BTreeMap<String, BTreeSet<String>>,
    /// The imports of a Node built-in: `(importer id, import as written)`.
    builtins: Vec<(String, String)>,
    /// The imports of a file whose name ends in `.node`: the importer ids.
    addon_imports: BTreeSet<String>,
    /// The value imports of a schema module: `(importer as an error names it, import as written)`.
    schema_imports: Vec<(String, String)>,
    /// The imports that the read rule refused, with a key to sort them by.
    refused: Vec<(String, BuildError)>,
    /// The imports that Rolldown itself makes external (a URL), and the names of `ferrobase:` that no source may use:
    /// `(importer id, import as written)`.
    externals: Vec<(String, String)>,
    /// The packages (by index) of which a module imports their `server/ferrobase-fields.ts` (a value import: `import
    /// type` is removed before the resolve).
    fields_imported: BTreeSet<usize>,
    /// The imports of an entry of another package by its npm name (spec 14.4.3): `(importer id, entry file id)`, with the
    /// import as written. The only steps of the graph into a file of another package.
    entry_edges: BTreeMap<(String, String), String>,
    /// The ids of the files of a package that import `ferrobase:server` (the instance of their package).
    instance_importers: BTreeSet<String>,
    /// The import of client code that the resolve hook refused with the first key (ruling 6): the error of the build is
    /// the same whatever the order of the parallel resolves.
    client_import: Option<ClientImport>,
    /// The count of the other refused imports of client code, which `client_import` does not keep.
    client_imports_more: usize,
}

impl Seen {
    /// Keeps `row` when its key comes before the key of the kept row; counts the row that it drops.
    fn client_import(&mut self, row: ClientImport) {
        if self.client_import.as_ref().is_some_and(|kept| kept.key <= row.key) {
            self.client_imports_more += 1;
            return;
        }
        if self.client_import.replace(row).is_some() {
            self.client_imports_more += 1;
        }
    }
}

#[derive(Debug)]
struct ServerModulePlugin {
    owners: Arc<Owners>,
    /// The app's own tsconfig, for the read rule of a `paths` alias.
    tsconfig: Option<Tsconfig>,
    /// The canonical schema modules: `packages/<package>/schema.ts` and the file of `@ferrobase/client/schema`.
    schema_files: BTreeSet<PathBuf>,
    seen: Arc<Mutex<Seen>>,
    /// What the bundle read (`schema_bundle::read_files`), for the watch of the dev session.
    reads: Arc<Reads>,
    /// The text of the entry of each package, by package name.
    generated: BTreeMap<String, String>,
    /// The map of the installed packages, for the imports by npm name (spec 14.4).
    imports: PackageImports,
    /// The member check of the imports by npm name (spec 14.4.4): this build's own, as Rolldown gives only a warning.
    members: crate::package_imports::MemberCheck,
}

/// The resolve extensions of the server build, in the order that the resolver tries them. The dev session reads them too:
/// a new file with one of them can change the file of an import that the last build resolved.
pub const SERVER_EXTENSIONS: [&str; 5] = [".ts", ".tsx", ".mjs", ".js", ".json"];

/// The names that a relative import of the field module can end in: the file with no extension, or with the extension
/// of the source or of its output (`tsc` maps `.js` to `.ts`).
const FIELDS_IMPORT_NAMES: [&str; 3] = ["ferrobase-fields", "ferrobase-fields.ts", "ferrobase-fields.js"];

/// True when the relative import `specifier` of the file `importer` names `<package_dir>/server/ferrobase-fields.ts`, also
/// when the file does not exist. The path is joined as text, with `.` and `..` removed, so a missing file is found too.
fn names_fields_module(package_dir: &Path, importer: &Path, specifier: &str) -> bool {
    if !(specifier.starts_with("./") || specifier.starts_with("../")) {
        return false;
    }
    let Some(dir) = importer.parent() else { return false };
    let path = joined(dir, specifier);
    let server = package_dir.join("server");
    path.parent() == Some(server.as_path()) && path.file_name().is_some_and(|name| FIELDS_IMPORT_NAMES.iter().any(|n| name == *n))
}

/// `dir` joined with the relative path `specifier` as text, with `.` and `..` removed: no file is read.
fn joined(dir: &Path, specifier: &str) -> PathBuf {
    let mut path = PathBuf::new();
    for component in dir.join(specifier).components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                path.pop();
            }
            other => path.push(other),
        }
    }
    path
}

/// The npm modules that are client code (G77 of plan wrong-side-imports), with each of their submodules. Plain `react`
/// stays allowed (G5); of `react-dom`, the `server` and `static` forms stay allowed (Q13).
const CLIENT_MODULES: [&str; 3] = ["one", "react-native", "react-dom"];

/// The first subpath parts of `react-dom` that server code may import (Q13): `react-dom/server`, `react-dom/static`, and
/// their own forms (`server.browser`, `static.edge`, …, which react-dom 19 publishes beside them).
const REACT_DOM_SERVER_PARTS: [&str; 2] = ["server", "static"];

/// The fixed client module that the import `specifier` names (`react-native` for `react-native/Libraries/…`), or `None`.
/// The text decides, so a module that is not installed is refused too (fail closed). `None` for an allowed form of
/// `react-dom` (Q13).
fn client_module(specifier: &str) -> Option<&'static str> {
    let bare = split_query(specifier).0;
    if bare == PACKAGES_MODULE || bare.strip_prefix(PACKAGES_MODULE).is_some_and(|rest| rest.starts_with('/')) {
        return Some(PACKAGES_MODULE);
    }
    let npm = crate::sources::package_name(bare)?;
    let module = CLIENT_MODULES.into_iter().find(|module| *module == npm)?;
    (module != "react-dom" || !is_react_dom_server_form(bare)).then_some(module)
}

/// Whether `bare` is `react-dom/<part>` with an allowed first part `part` (Q13): `server`, `static`, `server.*` or
/// `static.*`. Each other subpath, and `react-dom` itself, is no allowed form (the allowed list is closed).
fn is_react_dom_server_form(bare: &str) -> bool {
    let Some(rest) = bare.strip_prefix("react-dom/") else { return false };
    let part = rest.split('/').next().unwrap_or_default();
    REACT_DOM_SERVER_PARTS
        .iter()
        .any(|allowed| part == *allowed || part.strip_prefix(allowed).is_some_and(|tail| tail.starts_with('.') && tail.len() > 1))
}

/// The npm package of `path`: the name after its last `node_modules` part (`@scope/name` aware). `None` for a path with
/// no `node_modules` part, or whose name parts are not UTF-8 (no client module has such a name). The parts are read
/// one by one, so a part that is not UTF-8 elsewhere in the path (the app directory) does not hide the package (fail
/// closed).
fn npm_package_of_file(path: &Path) -> Option<String> {
    let parts: Vec<&std::ffi::OsStr> = path.components().map(std::path::Component::as_os_str).collect();
    let at = parts.iter().rposition(|part| *part == "node_modules")?;
    let first = parts.get(at + 1)?.to_str()?;
    if !first.starts_with('@') {
        return Some(first.to_string());
    }
    let second = parts.get(at + 2)?.to_str()?;
    Some(format!("{first}/{second}"))
}

/// Whether the module text `code` may name a fixed client module in an import: a cheap test before the parse of the
/// `?optional` step, which blanks a type-only import of one (ruling 8).
pub(crate) fn names_client_module(code: &str) -> bool {
    let quoted = |module: &str| {
        code.match_indices(module).any(|(at, _)| matches!(code.as_bytes().get(at.wrapping_sub(1)), Some(b'\'' | b'"' | b'`')))
    };
    CLIENT_MODULES.into_iter().chain([PACKAGES_MODULE]).any(quoted)
}

/// Text of a source in a message: escaped, so a control, line separator or bidi character never reaches a terminal or a
/// log raw, and at most 120 characters.
fn shown(text: &str) -> String {
    let escaped = text.escape_debug().to_string();
    match escaped.char_indices().nth(120) {
        Some((at, _)) => format!("{}…", &escaped[..at]),
        None => escaped,
    }
}

/// An import of client code that the resolve hook refused (ruling 6).
#[derive(Debug)]
struct ClientImport {
    /// The importer as an error names it, then the import as written (both escaped): the key of the order.
    key: (String, String),
    /// The module id of the importer, for the chain.
    importer_id: String,
    /// The target: a file as an error names it, else the import as written (escaped in both cases).
    target: String,
    why: String,
}

impl ServerModulePlugin {
    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn external(id: &str) -> HookResolveIdReturn {
        Ok(Some(HookResolveIdOutput { id: id.into(), external: Some(ResolvedExternal::Bool(true)), ..Default::default() }))
    }

    /// Records `error` as the refusal of the import `specifier` of `importer`, and gives the error of the hook.
    fn refuse_with(&self, importer: &str, specifier: &str, error: BuildError) -> anyhow::Error {
        let key = format!("{importer}\0{specifier}");
        let message = error.to_string();
        self.seen().refused.push((key, error));
        anyhow::anyhow!(message)
    }

    fn refuse(&self, importer: &str, specifier: &str, refusal: Refusal) -> anyhow::Error {
        let import =
            if Path::new(specifier).is_absolute() { path_from(&self.owners.app, Path::new(specifier)) } else { specifier.to_string() };
        let importer = self.owners.name(Path::new(importer));
        let error = BuildError::FileRefused { importer: importer.clone(), import, path: refusal.path, reason: refusal.reason };
        self.refuse_with(&importer, specifier, error)
    }

    /// Records the import `specifier` of `importer` (a module id) as an import of client code (`target`, `why`), and
    /// gives the error of the hook, so that Rolldown never loads the target. `build_in_span` makes the error of the
    /// build from the record, with the chain.
    fn refuse_client(&self, importer: &str, specifier: &str, target: Option<String>, why: String) -> anyhow::Error {
        // Each name of a file in the message is escaped as the import is (review M6 of Task 2).
        let name = shown(&self.owners.name(Path::new(split_query(importer).0)));
        let import = shown(specifier);
        let message = format!("{name} imports {import}: client code cannot be imported by server code ({why})");
        let target = target.map_or_else(|| import.clone(), |target| shown(&target));
        self.seen().client_import(ClientImport { key: (name, import), importer_id: importer.to_string(), target, why });
        anyhow::anyhow!(message)
    }

    /// The refusal of the import `specifier` of `importer` when the canonical file `canonical` that it resolved to is in a
    /// client-only folder (ruling 4): the real file decides, so a link cannot hide a client file.
    fn check_client_folder(&self, importer: &str, specifier: &str, canonical: &Path) -> Result<(), anyhow::Error> {
        let Some((index, folder)) = self.owners.client_folder_of(canonical) else { return Ok(()) };
        let why = self.owners.client_folder_why(index, folder);
        Err(self.refuse_client(importer, specifier, Some(self.owners.name(canonical)), why))
    }

    /// Whether the import `specifier` of the file `importer` (a module id) is a relative path that, joined as text to the
    /// importer's canonical directory, lands in a client-only folder: the `?optional` step blanks a type-only import of
    /// it (ruling 8). A path that the text does not settle (a link, an importer that cannot be made canonical) is no
    /// such path, so the import stays and the resolve hook judges its real file (fail closed).
    fn names_client_file(&self, importer: &str, specifier: &str) -> bool {
        let bare = split_query(specifier).0;
        if !(bare.starts_with("./") || bare.starts_with("../")) {
            return false;
        }
        let Ok(importer) = Path::new(split_query(importer).0).canonicalize() else { return false };
        let Some(dir) = importer.parent() else { return false };
        self.owners.client_folder_of(&joined(dir, bare)).is_some()
    }

    /// Whether the module `importer` is a file of the npm package `react-dom` itself, by its canonical path: its imports
    /// of `react-dom` are no imports of server code (ruling 3a). A file that cannot be made canonical is not.
    fn is_react_dom_file(importer: &str) -> bool {
        let file = Path::new(split_query(importer).0).canonicalize().ok();
        file.as_deref().and_then(npm_package_of_file).as_deref() == Some("react-dom")
    }

    /// The package of `importer`, a module id: the package that a virtual entry is for, or the package whose directory holds
    /// the file.
    fn package_of(&self, importer: &str) -> Option<usize> {
        if let Some(name) = importer.strip_prefix(ENTRY_PREFIX_RESOLVED) {
            return self.owners.packages.iter().position(|owner| owner.name == name);
        }
        if importer.starts_with('\0') {
            return None;
        }
        let file = Path::new(split_query(importer).0);
        self.owners.owner_of(&file.canonicalize().unwrap_or_else(|_| file.to_path_buf()))
    }

    /// Records the import `specifier` of `importer` that resolved to the module `id` (the file `canonical`): the edge of
    /// the graph, an import of the field module of a package (by a tsconfig alias too: the resolved file is the module),
    /// and a value import of a schema module.
    fn record(&self, importer: &str, specifier: &str, canonical: &Path, id: String) {
        let mut seen = self.seen();
        if let Some(index) = self.owners.owner_of(canonical)
            && canonical == self.owners.packages[index].dir.join(FIELDS_MODULE)
        {
            seen.fields_imported.insert(index);
        }
        if self.schema_files.contains(canonical) {
            seen.schema_imports.push((self.owners.name(Path::new(split_query(importer).0)), specifier.to_string()));
        }
        seen.edges.entry(importer.to_string()).or_default().insert(id);
    }

    /// Records `error` as the refusal of the import `specifier` of `label`, an `unsupported_import` with `reason`.
    fn unsupported(&self, label: &str, specifier: &str, reason: &str) -> anyhow::Error {
        let error =
            BuildError::UnsupportedImport { importer: label.to_string(), import: specifier.to_string(), reason: reason.to_string() };
        self.refuse_with(label, specifier, error)
    }

    /// Spec 14.4.3 for an import by npm name in a server file, before the resolve: the entry of a required peer, or a
    /// file of the importer's own package (ruling 7). A file of the app outside the packages is the shell: only its
    /// `?optional` imports and its plain imports of a package of `optionalPackages` are judged (spec 14.4.5). `None`: the
    /// import names no package of the map, or the importer is an npm module or a plain import of the shell, and it
    /// resolves as before (ruling 6); the walk after the build refuses a reach into a file of a package from there.
    ///
    /// The importer's package is its owner in `Owners`, the one that the walk after the build judges it as; a file that
    /// no owner has is no package importer, also when a map package that `Owners::new` left out holds it. A file of a
    /// package that the map does not know, or knows as another package, is refused for an import that the map would
    /// judge, never resolved by `node_modules` (fail closed).
    async fn entry_step(
        &self,
        ctx: &PluginContext,
        importer: &str,
        importer_package: Option<usize>,
        specifier: &str,
    ) -> Option<HookResolveIdReturn> {
        let (label, query, judged) = self.judged(importer, importer_package, specifier)?;
        Some(self.entry_of(ctx, importer, importer_package, specifier, query, &label, judged).await)
    }

    /// The file of the import `specifier` of `importer` for the step of the `after` fingerprints: the resolve of the bundle,
    /// through this plugin's `resolve_id` (the map of the packages and its refusals), before the step reads the file.
    /// `None`: the import has no file (it does not resolve, or it is external or virtual).
    ///
    /// # Errors
    /// The refusal of `resolve_id`, which it also records for the report of the build.
    async fn step_import(&self, ctx: &PluginContext, importer: &Path, specifier: &str) -> anyhow::Result<Option<PathBuf>> {
        let options = PluginContextResolveOptions { import_kind: ImportKind::Import, skip_self: false, ..Default::default() };
        let importer = importer.to_string_lossy();
        let Ok(found) = ctx.resolve(specifier, Some(&importer), Some(options)).await? else { return Ok(None) };
        if found.external.is_external() || found.id.starts_with('\0') {
            return Ok(None);
        }
        Ok(Some(PathBuf::from(split_query(&found.id).0)))
    }

    /// The judgement of [`Self::entry_step`], before the resolve: the importer as an error names it, the query of the
    /// import (none for `?optional`), and the judgement. `None`: the map does not judge the import.
    fn judged<'s>(
        &self,
        importer: &str,
        importer_package: Option<usize>,
        specifier: &'s str,
    ) -> Option<(String, &'s str, Result<Judged, BuildError>)> {
        let optional = specifier.ends_with("?optional");
        let (bare, query) = if optional { (specifier, "") } else { split_query(specifier) };
        let npm = crate::sources::package_name(bare)?;
        if !optional && !self.imports.names_package(npm) {
            return None;
        }
        let canonical = Path::new(split_query(importer).0).canonicalize().ok()?;
        let label = self.owners.name(&canonical);
        // The importer's package is the one of the walk and the cross refusal (`Owners`); the map must name the same. A
        // file of the app outside the packages is the shell (spec 14.4.5, review I1); an npm file is judged by no rule of
        // the map.
        let Some(index) = importer_package else {
            if !self.is_shell_file(&canonical) {
                return None;
            }
            let judged = self.imports.judge(Importer::Shell { label: &label }, bare, Side::Server)?;
            return Some((label, query, judged));
        };
        let mapped = self.imports.owner_of(&canonical).filter(|package| package.package().name == self.owners.packages[index].name);
        let judged = match mapped {
            Some(package) => self.imports.judge(Importer::Package { package, label: &label }, bare, Side::Server)?,
            None => Err(self.unknown_importer(index, &label, bare)?),
        };
        Some((label, query, judged))
    }

    /// Whether the canonical file `canonical` is a file of the app outside every package, with no `node_modules` part
    /// below the app: a file of the shell.
    fn is_shell_file(&self, canonical: &Path) -> bool {
        self.owners.owner_of(canonical).is_none() && in_package_source(&self.owners.app, canonical)
    }

    /// The refusal of an import by npm name in a file of the package at `index`, which the map does not know: `None` when
    /// the import names no package of the map.
    fn unknown_importer(&self, index: usize, label: &str, specifier: &str) -> Option<BuildError> {
        let (bare, optional) = specifier.strip_suffix("?optional").map_or((specifier, false), |bare| (bare, true));
        let npm = crate::sources::package_name(bare)?;
        let facts = |peer: &str| {
            Box::new(PackageImportFacts {
                importer: label.to_string(),
                import: specifier.to_string(),
                package: self.owners.packages[index].name.clone(),
                peer: peer.to_string(),
            })
        };
        if optional {
            return Some(BuildError::PackageImportUnknown(facts(npm)));
        }
        let peer = self.imports.by_npm(npm)?;
        Some(BuildError::PackageNotAPeer(facts(&peer.name)))
    }

    /// The module of the judged import `specifier` of `importer` (`label` in an error): the file of the entry (ruling 3,
    /// with no platform files on the server), which must be a file of the judged package that the read rule of its own
    /// files lets it read. An import of another package's entry is an entry edge: the walk after the build follows it as
    /// that package, and its closure must be pure.
    #[expect(clippy::too_many_arguments, reason = "the facts of one import, each from the resolve hook")]
    async fn entry_of(
        &self,
        ctx: &PluginContext,
        importer: &str,
        importer_package: Option<usize>,
        specifier: &str,
        query: &str,
        label: &str,
        judged: Result<Judged, BuildError>,
    ) -> HookResolveIdReturn {
        let (package, dir, targets) = match judged {
            Err(error) => return Err(self.refuse_with(label, specifier, error)),
            Ok(Judged::Absent) => return Err(self.unsupported(label, specifier, crate::package_imports::ABSENT_OPTIONAL)),
            Ok(Judged::Entry { package, dir, targets, .. }) => (package, dir, targets),
        };
        if !query.is_empty() {
            let reason = format!("the ?{query} form is not supported on the server; import the entry of a package with no query");
            return Err(self.unsupported(label, specifier, &reason));
        }
        let missing = || crate::package_imports::entry_missing(label, specifier, &package);
        let Some((resolved, file)) = crate::package_imports::resolve_entry(ctx, &dir, &targets, &[]).await? else {
            return Err(self.refuse_with(label, specifier, missing()));
        };
        // The file of a package inside the directory of the judged one is no file of the judged package.
        let target_package = self.owners.owner_of(&file);
        if target_package.map(|index| self.owners.packages[index].name.as_str()) != Some(package.as_str()) {
            return Err(self.refuse_with(label, specifier, missing()));
        }
        let canonical = check_package_file(&self.owners.app, &dir, &file).map_err(|refusal| self.refuse(importer, specifier, refusal))?;
        // Ruling 5a: the file that the entry resolves to, so `exports` cannot publish a file of a client-only folder to
        // server code; for an own file and for a peer's entry alike.
        self.check_client_folder(importer, specifier, &canonical)?;
        if target_package != importer_package {
            self.members
                .check(importer, specifier, label, &package, &canonical, &dir)
                .map_err(|error| self.refuse_with(label, specifier, error))?;
        }
        let id = resolved.id.to_string();
        if target_package != importer_package {
            self.seen().entry_edges.insert((importer.to_string(), id.clone()), specifier.to_string());
        }
        self.record(importer, specifier, &canonical, id.clone());
        Ok(Some(crate::web::with_facts(&resolved, id)))
    }

    /// The import of `ferrobase:server` by `importer`: the instance of its package, or the refusal.
    fn instance_import(&self, importer: Option<&str>) -> HookResolveIdReturn {
        let Some(importer) = importer else { return Ok(None) };
        match self.package_of(importer) {
            Some(index) => {
                if !importer.starts_with('\0') {
                    self.seen().instance_importers.insert(importer.to_string());
                }
                Self::external(&format!("{INSTANCE_PREFIX}{}", self.owners.packages[index].name))
            }
            None if importer.starts_with('\0') => anyhow::bail!("{}", unknown_virtual(importer, SERVER_MODULE)),
            None => {
                let name = self.owners.name(Path::new(split_query(importer).0));
                let error = BuildError::ServerImportOutsidePackage { importer: name.clone() };
                Err(self.refuse_with(&name, SERVER_MODULE, error))
            }
        }
    }
}

/// The questions of the `?optional` step about the imports of one server file of a package.
struct ServerJudge<'a> {
    plugin: &'a ServerModulePlugin,
    importer: &'a str,
    importer_package: Option<usize>,
}

impl OptionalJudge for ServerJudge<'_> {
    fn presence(&self, specifier: &str) -> Option<Result<bool, BuildError>> {
        let (_, _, judged) = self.plugin.judged(self.importer, self.importer_package, specifier)?;
        Some(judged.map(|judged| matches!(judged, Judged::Entry { .. })))
    }

    fn names_package(&self, npm: &str) -> bool {
        self.plugin.imports.names_package(npm)
    }

    fn is_client_code(&self, specifier: &str) -> bool {
        client_module(specifier).is_some() || self.plugin.names_client_file(self.importer, specifier)
    }
}

impl Plugin for ServerModulePlugin {
    fn name(&self) -> Cow<'static, str> {
        "ferrobase:server-module".into()
    }

    /// `ferrobase:server` (as the instance of the package of its importer) and the Node built-ins are external; each other
    /// import resolves as Rolldown resolves it, and the plugin records it: the graph for the import chains, a `.node` file,
    /// a schema module. The read rule of `crate::sources` applies to each resolved file, and a file of a package may not
    /// import a file of another package.
    ///
    /// No import skips the checks because a module id starts with `\0`. The virtual modules of this build:
    /// - `\0virtual:ferrobase-server-entry/<package>`: the entry of a package, an input of the build; it imports the files
    ///   that the build checked already, and `ferrobase:server` for the data steps.
    /// - `\0rolldown/runtime.js`: Rolldown's runtime helpers (CommonJS interop is a helper of it, not a module); on
    ///   the neutral platform it imports nothing, and Rolldown loads it with no resolve hook.
    /// - `\0@oxc-project+runtime…/helpers/…`: Oxc's transform helpers. Rolldown's own plugin, which runs before this
    ///   one, resolves them and their imports (each one is `./<helper>.js`), so they never reach this hook.
    /// - `\0rolldown/data-url:…`: a `data:` import. This hook runs before Rolldown's data URL plugin and makes each
    ///   `data:` import an external import, which fails after the build: the module never exists.
    ///
    /// So a virtual importer, or an import that resolves to a virtual module, that reaches the hook is unknown and
    /// is refused.
    async fn resolve_id(&self, ctx: &PluginContext, args: &HookResolveIdArgs<'_>) -> HookResolveIdReturn {
        let specifier = args.specifier;
        if args.importer.is_none()
            && let Some(name) = specifier.strip_prefix(ENTRY_PREFIX)
            && self.generated.contains_key(name)
        {
            return Ok(Some(HookResolveIdOutput::from_id(format!("{ENTRY_PREFIX_RESOLVED}{name}"))));
        }
        if specifier == SERVER_MODULE {
            return self.instance_import(args.importer);
        }
        let Some(importer) = args.importer else { return Ok(None) };
        // Before each other rule and before the resolve (G4): the target never loads, so no error of its text comes
        // first, and a client module that is not installed is refused too.
        if let Some(module) = client_module(specifier)
            && !(module == "react-dom" && Self::is_react_dom_file(importer))
        {
            return Err(self.refuse_client(importer, specifier, None, format!("{module} is a client module")));
        }
        // No source names an instance or the runtime module itself: the build gives each package its own instance.
        if specifier.starts_with("ferrobase:") {
            self.seen().externals.push((importer.to_string(), specifier.to_string()));
            return Self::external(specifier);
        }
        if importer.starts_with(ENTRY_PREFIX_RESOLVED) {
            // The imports of the entry are the canonical paths of files that the build has checked already (the entry file
            // and the data steps). Their module may have side effects whatever the `package.json` above it says: the
            // entry imports them for their registrations.
            self.seen().edges.entry(importer.to_string()).or_default().insert(specifier.to_string());
            return Ok(Some(HookResolveIdOutput { side_effects: Some(HookSideEffects::True), ..HookResolveIdOutput::from_id(specifier) }));
        }
        if importer.starts_with('\0') {
            anyhow::bail!("{}", unknown_virtual(importer, specifier));
        }
        if specifier.get(..5).is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:")) {
            self.seen().externals.push((importer.to_string(), specifier.to_string()));
            return Self::external(specifier);
        }
        if is_node_builtin(specifier) {
            self.seen().builtins.push((importer.to_string(), specifier.to_string()));
            return Self::external(specifier);
        }
        if split_query(specifier).0.ends_with(".node") {
            self.seen().addon_imports.insert(importer.to_string());
            return Self::external(specifier);
        }
        let importer_package = self.package_of(importer);
        if let Some(index) = importer_package
            && names_fields_module(&self.owners.packages[index].dir, Path::new(split_query(importer).0), split_query(specifier).0)
        {
            self.seen().fields_imported.insert(index);
        }
        // Before the resolve: an entry of another package never reaches the cross refusal below.
        if let Some(output) = self.entry_step(ctx, importer, importer_package, specifier).await {
            return output;
        }
        let options = PluginContextResolveOptions { import_kind: args.kind, skip_self: true, ..Default::default() };
        let resolved = match ctx.resolve(specifier, Some(importer), Some(options)).await? {
            Ok(resolved) => resolved,
            // A bare name of Node's list that no package of `node_modules` has.
            Err(_) if NODE_BUILTINS.contains(&specifier) => {
                self.seen().builtins.push((importer.to_string(), specifier.to_string()));
                return Self::external(specifier);
            }
            // Rolldown resolves it again and reports it: an error of the server bundle. The paths that would resolve a
            // relative import are watched, so that the file that fixes it builds the module again.
            Err(_) => {
                let resolver = ctx.resolver().clone_default_resolver();
                let roots: Vec<PathBuf> = std::iter::once(self.owners.app.clone())
                    .chain(importer_package.map(|index| self.owners.packages[index].dir.clone()))
                    .collect();
                self.reads.missing_import(Some(importer), specifier, &roots, resolver.options());
                return Ok(None);
            }
        };
        let id = resolved.id.to_string();
        if resolved.external.is_external() {
            // A URL: Rolldown keeps it as an import of the output. The runtime loads no module but its own.
            self.seen().externals.push((importer.to_string(), specifier.to_string()));
            return Self::external(specifier);
        }
        // A module that a `browser` field stubs with `false`: Rolldown makes it empty, and it holds no code to check. It
        // returns before the edge below, so the stub stays in the module graph only through its importer, and a file
        // of the stub's path that changes is no watched file of the build.
        if id.starts_with(EMPTY_MODULE_PREFIX) {
            return Ok(None);
        }
        if id.starts_with('\0') {
            anyhow::bail!("{}", unknown_virtual(&id, specifier));
        }
        let (file, _) = split_query(&id);
        if file.ends_with(".node") {
            self.seen().addon_imports.insert(importer.to_string());
            return Self::external(specifier);
        }
        let (importer_file, _) = split_query(importer);
        let target = Path::new(file).canonicalize().ok();
        // Ruling 2: the real file, so an alias or an `imports` entry cannot hide a client module. A target that cannot be
        // made canonical is refused by the read rule below.
        if let Some(npm) = target.as_deref().and_then(npm_package_of_file)
            && let Some(module) = CLIENT_MODULES.into_iter().find(|module| *module == npm.as_str())
            && !(module == "react-dom" && (is_react_dom_server_form(split_query(specifier).0) || Self::is_react_dom_file(importer)))
        {
            let shown_target = target.as_deref().map(|target| self.owners.name(target));
            return Err(self.refuse_client(importer, specifier, shown_target, format!("{module} is a client module")));
        }
        let target_package = target.as_deref().and_then(|target| self.owners.owner_of(target));
        // The first rule of the packages: a file of one package never imports a file of another (the target is the real
        // file, so a link does not hide it).
        if let (Some(from), Some(to)) = (importer_package, target_package)
            && from != to
        {
            let importer_name = self.owners.name(Path::new(importer_file));
            let import =
                if Path::new(specifier).is_absolute() { path_from(&self.owners.app, Path::new(specifier)) } else { specifier.to_string() };
            let error = BuildError::ServerCrossPackageImport(Box::new(CrossPackageImport {
                importer: importer_name.clone(),
                import,
                package: self.owners.packages[from].name.clone(),
                other: self.owners.packages[to].name.clone(),
            }));
            return Err(self.refuse_with(&importer_name, specifier, error));
        }
        let own_file = match (importer_package, target_package, &target) {
            (Some(from), Some(to), Some(target)) if from == to && in_package_source(&self.owners.packages[from].dir, target) => Some(from),
            _ => None,
        };
        let checked = if let Some(index) = own_file {
            // A file of the package, also when the app links the package from outside the app.
            check_package_file(&self.owners.app, &self.owners.packages[index].dir, Path::new(file))
        } else if is_script(&id) {
            let by_alias = self.tsconfig.as_ref().is_some_and(|t| t.has_alias(specifier));
            check_script(&self.owners.app, Path::new(importer_file), split_query(specifier).0, by_alias, Path::new(file))
        } else {
            check_read(&self.owners.app, Path::new(importer_file), split_query(specifier).0, Path::new(file))
        };
        let canonical = checked.map_err(|refusal| self.refuse(importer, specifier, refusal))?;
        // Ruling 5b: after the cross refusal, on the canonical file that the read rule gives (a target that cannot be
        // made canonical is refused above), so the file that loads is the file that is judged.
        self.check_client_folder(importer, specifier, &canonical)?;
        self.record(importer, specifier, &canonical, id);
        Ok(None)
    }

    async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
        if let Some(name) = args.id.strip_prefix(ENTRY_PREFIX_RESOLVED)
            && let Some(code) = self.generated.get(name)
        {
            return Ok(Some(HookLoadOutput { code: code.clone().into(), ..Default::default() }));
        }
        self.reads.load(args.id);
        Ok(None)
    }

    /// Before Rolldown's data URL plugin, so that a `data:` import reaches this hook (see `resolve_id`).
    fn resolve_id_meta(&self) -> Option<PluginHookMeta> {
        Some(PluginHookMeta { order: Some(PluginOrder::Pre) })
    }

    /// The `?optional` step (ruling 10) on a file of a package or of the shell, before TypeScript is removed: the import becomes the
    /// namespace of the entry or `undefined`, and a type-only import of a package of the map is blanked, which the
    /// option `only_remove_type_imports` would keep as a bare import (ruling 18). The lines stay where they are, so the
    /// map of the module is kept.
    ///
    /// Before it, on the same files, the fingerprint step (`after_hooks`, ruling B of g88) gives each
    /// `hooks.after` call the hash of the source text of its function. It reads the text before TypeScript is removed,
    /// and it adds no line either.
    async fn transform(&self, ctx: SharedTransformPluginContext, args: &HookTransformArgs<'_>) -> HookTransformReturn {
        // The two steps each need a text that a quick search finds: the other modules pay no read of the file system.
        if args.id.starts_with('\0')
            || !(self.imports.wants_optional_step(args.code, Side::Server) || args.code.contains("ferrobase:server"))
        {
            return Ok(None);
        }
        let file = Path::new(split_query(args.id).0);
        let canonical = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());
        // A file of a package, or of the shell (review I1); an npm file gets no step.
        let importer_package = self.owners.owner_of(&canonical);
        if importer_package.is_none() && !self.is_shell_file(&canonical) {
            return Ok(None);
        }
        // The syntax of the server's own parse: `.js` with no JSX.
        let Ok(source_type) = SourceType::from_path(file) else { return Ok(None) };
        let label = self.owners.name(&canonical);
        // The step reads the files of the imports that name a hook: each read is a watch file of this module, so an edit
        // of an imported hook builds this module again, with the new hash.
        let read = |path: &Path| {
            ctx.add_watch_file(&path.to_string_lossy());
            std::fs::read_to_string(path).ok()
        };
        // The label of a file in a hash is the name of its canonical path, as `label` above: a symlink in the path of a
        // module or of an import does not change the hash. The imports still resolve from `file`, as the bundle resolves
        // them.
        let name = |path: &Path| self.owners.name(&path.canonicalize().unwrap_or_else(|_| path.to_path_buf()));
        // The step is synchronous, and an import resolves as the bundle resolves it (this plugin's `resolve_id`, with
        // its refusals), which is async. So the step runs again until it asks for no import that is not resolved yet: a
        // run that asks for one gets no file for it, and its result is not used. Each run resolves one import or more,
        // and the imports of the files of the app are finite.
        let mut resolved: BTreeMap<(PathBuf, String), Option<PathBuf>> = BTreeMap::new();
        let step = loop {
            let (step, asked) = {
                let asked = RefCell::new(Vec::new());
                let resolve = |importer: &Path, specifier: &str| {
                    let key = (importer.to_path_buf(), specifier.to_string());
                    let found = resolved.get(&key).cloned();
                    if found.is_none() {
                        asked.borrow_mut().push(key);
                    }
                    found.flatten()
                };
                let step = crate::after_hooks::fingerprint_after_hooks(source_type, args.code, file, &resolve, &read, &name);
                (step, asked.into_inner())
            };
            if asked.is_empty() {
                break step;
            }
            for (importer, specifier) in asked {
                let found = self.step_import(&ctx, &importer, &specifier).await?;
                resolved.insert((importer, specifier), found);
            }
        };
        let fingerprinted = match step {
            Ok(fingerprinted) => fingerprinted,
            Err(refusal) => {
                let error = BuildError::AfterHookFunction {
                    file: label.clone(),
                    line: refusal.line,
                    column: refusal.column,
                    reason: refusal.reason,
                };
                return Err(self.refuse_with(&label, "hooks.after", error));
            }
        };
        let code = fingerprinted.as_deref().unwrap_or(args.code);
        let changed = |text: String| HookTransformOutput { code: Some(text), map: HookTransformOutputMap::Null, ..Default::default() };
        if !self.imports.wants_optional_step(code, Side::Server) {
            return Ok(fingerprinted.map(changed));
        }
        let judge = ServerJudge { plugin: self, importer: args.id, importer_package };
        match optional::rewrite(source_type, &label, code, &judge) {
            Ok(Some(rewritten)) => {
                self.members.transformed(args.id, rewritten.members);
                Ok((rewritten.code.as_str() != args.code.as_str()).then(|| changed(rewritten.code)))
            }
            Ok(None) => Ok(fingerprinted.map(changed)),
            Err(error) => Err(self.refuse_with(&label, "?optional", error)),
        }
    }

    fn register_hook_usage(&self) -> HookUsage {
        HookUsage::ResolveId | HookUsage::Load | HookUsage::Transform
    }
}

/// The message for a virtual module that the server build does not know (see `ServerModulePlugin::resolve_id`).
fn unknown_virtual(id: &str, specifier: &str) -> String {
    format!(
        "the server bundle reached the virtual module {} (import {specifier}); only files of the app and of node_modules may import",
        id.trim_start_matches('\0')
    )
}

/// A module file as an error and the map name it: relative to the app inside it; from its `node_modules` part for a
/// package, also a package that the app links from elsewhere. Never an absolute path.
fn module_name(app: &Path, file: &Path) -> String {
    let name = display(app, file);
    if name.starts_with("..") { linked_package_label(file).unwrap_or(name) } else { name }
}

/// The canonical schema modules of the app: each `packages/<package>/schema.ts`, and the file that the
/// `./schema` export of `@ferrobase/client` names.
fn schema_files(app: &Path) -> Result<BTreeSet<PathBuf>, BuildError> {
    let mut files: BTreeSet<PathBuf> =
        crate::schema_bundle::package_dirs(app)?.into_iter().filter_map(|(_, dir)| dir.join("schema.ts").canonicalize().ok()).collect();
    let client = node_package_root(app, "@ferrobase/client").map_err(|(path, source)| io("read", path)(source))?;
    if let Some(root) = client {
        let manifest = root.join("package.json");
        let text = std::fs::read_to_string(&manifest).map_err(io("read", &manifest))?;
        let target = ferrobase_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|json| json.get("exports").and_then(|e| e.get("./schema")).and_then(serde_json::Value::as_str).map(String::from));
        files.extend(target.and_then(|target| root.join(target).canonicalize().ok()));
    }
    Ok(files)
}

/// A data step of a migration: `packages/<package>/migrations/NNNN_<name>.data.ts`.
struct DataStepFile {
    /// `<package>/<file stem>`: the key under which the step registers.
    key: String,
    /// The canonical path of the file.
    path: PathBuf,
    /// Whether the step can have a `down` (see `check_step_shape`): it then gets a stored module.
    may_have_down: bool,
}

/// The data steps of the package `owner`, in file order, each read and checked for its shape.
fn data_steps(app: &Path, owner: &Owner) -> Result<Vec<DataStepFile>, BuildError> {
    let mut steps = Vec::new();
    let migrations = owner.dir.join(MIGRATIONS_DIR);
    if !migrations.is_dir() {
        return Ok(steps);
    }
    let mut names: Vec<String> = std::fs::read_dir(&migrations)
        .map_err(io("read", &migrations))?
        .filter_map(|entry| entry.ok().map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .filter(|name| name.ends_with(DATA_STEP_SUFFIX))
        .collect();
    names.sort();
    for name in names {
        let file = migrations.join(&name);
        let shown = format!("packages/{}/{MIGRATIONS_DIR}/{name}", owner.name);
        let stem = name.strip_suffix(DATA_STEP_SUFFIX).unwrap_or(&name);
        // The rule of `PackageMigrations::from_dir`, so that a misnamed step fails the build and not the start.
        if !is_migration_stem(stem) {
            return Err(BuildError::MigrationStepShape {
                file: shown,
                reason: "the name is not NNNN_<name>.data.ts (four digits, then a name of a-z, 0-9 and _)".to_string(),
            });
        }
        let path = check_package_file(app, &owner.dir, &file).map_err(|refusal| BuildError::FileRefused {
            importer: shown.clone(),
            import: shown.clone(),
            path: refusal.path,
            reason: refusal.reason,
        })?;
        let text = std::fs::read_to_string(&path).map_err(io("read", &path))?;
        let may_have_down = check_step_shape(&shown, &text)?;
        steps.push(DataStepFile { key: format!("{}/{stem}", owner.name), path, may_have_down });
    }
    Ok(steps)
}

/// The canonical path of the seed file `relative` of `owner`, read and checked for its shape. `None`: the package has no
/// seed.
fn seed_file(app: &Path, owner: &Owner, relative: Option<&str>) -> Result<Option<String>, BuildError> {
    let Some(relative) = relative else {
        return Ok(None);
    };
    let shown = format!("packages/{}/{relative}", owner.name);
    let path = check_package_file(app, &owner.dir, &owner.dir.join(relative)).map_err(|refusal| BuildError::FileRefused {
        importer: shown.clone(),
        import: shown.clone(),
        path: refusal.path,
        reason: refusal.reason,
    })?;
    let text = std::fs::read_to_string(&path).map_err(io("read", &path))?;
    check_seed_shape(&shown, &text)?;
    Ok(Some(path.to_string_lossy().into_owned()))
}

/// Whether `stem` is `NNNN_<name>`: four digits, `_`, and a name of a-z, 0-9 and `_` (the rule of the migration files).
fn is_migration_stem(stem: &str) -> bool {
    let Some((digits, name)) = stem.split_at_checked(4) else {
        return false;
    };
    let Some(name) = name.strip_prefix('_') else {
        return false;
    };
    digits.bytes().all(|b| b.is_ascii_digit())
        && !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// The text of the entry of a package: its entry file first, so that its registrations come first, then each data step,
/// then the registration of each step with the hidden function of `ferrobase:server`, then the registration of the seed
/// with `__registerSeed`, as a function that imports it. A package with none of them gets an entry with no code.
fn generated_entry(index: Option<&str>, steps: &[DataStepFile], seed: Option<&str>) -> String {
    let quoted = |text: &str| serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string());
    let mut code = String::new();
    if let Some(index) = index {
        // `export *`, not a bare import: the code of the file stays as it was written, also when nothing in it has an effect.
        code.push_str(&format!("export * from {};\n", quoted(index)));
    }
    for (number, step) in steps.iter().enumerate() {
        code.push_str(&format!("import * as step{number} from {};\n", quoted(&step.path.to_string_lossy())));
    }
    if !steps.is_empty() {
        code.push_str(&format!("import {{ __registerMigrationStep }} from {};\n", quoted(SERVER_MODULE)));
    }
    for (number, step) in steps.iter().enumerate() {
        code.push_str(&format!("__registerMigrationStep({}, step{number}.default?.up, step{number}.default?.down);\n", quoted(&step.key)));
    }
    if let Some(seed) = seed {
        // A lazy `import()`, so the seed and what only it imports are a chunk: a runtime that runs no seed does not load
        // them (G125). The server calls the loader during the load of a pool that runs seeds. The `await` makes a seed
        // that does not settle fail that load, and not the later run.
        code.push_str(&format!("import {{ __registerSeed }} from {};\n", quoted(SERVER_MODULE)));
        code.push_str(&format!("await __registerSeed(() => import({}));\n", quoted(seed)));
    }
    if index.is_none() && steps.is_empty() && seed.is_none() {
        code.push_str("export {};\n");
    }
    code
}

/// What the default export of a seed is, as far as the text tells.
enum SeedExport {
    Function,
    /// A value that is certainly no function.
    NotAFunction(&'static str),
    /// Something that the text does not settle (an import, a call of another name): the load checks it.
    Unknown,
}

/// The default export `expression` of a seed, through the type wrappers of TypeScript, the const or the function that an
/// identifier names, and `defineSeed(<function>)`.
fn seed_export_of<'a>(
    expression: &'a Expression<'a>,
    consts: &BTreeMap<&'a str, &'a Expression<'a>>,
    functions: &BTreeSet<&'a str>,
    depth: u8,
) -> SeedExport {
    match expression.get_inner_expression() {
        Expression::FunctionExpression(_) | Expression::ArrowFunctionExpression(_) => SeedExport::Function,
        Expression::ClassExpression(_) => SeedExport::NotAFunction("the default export is a class"),
        value if is_no_function(value) => SeedExport::NotAFunction("the default export is not a function"),
        Expression::Identifier(name) if depth < 8 => {
            if functions.contains(name.name.as_str()) {
                SeedExport::Function
            } else {
                consts.get(name.name.as_str()).map_or(SeedExport::Unknown, |value| seed_export_of(value, consts, functions, depth + 1))
            }
        }
        Expression::CallExpression(call) => match call.callee.get_inner_expression() {
            Expression::Identifier(callee) if callee.name == "defineSeed" => match call.arguments.first() {
                None => SeedExport::NotAFunction("defineSeed has no function"),
                Some(argument) => {
                    argument.as_expression().map_or(SeedExport::Unknown, |value| seed_export_of(value, consts, functions, depth + 1))
                }
            },
            _ => SeedExport::Unknown,
        },
        _ => SeedExport::Unknown,
    }
}

/// The check `seed_shape`: the default export of the seed `name` is a function (a declaration, an arrow, a function
/// expression, or `defineSeed(<function>)`). It reads the text only: a form that it cannot settle passes, and the load of
/// the bundle checks it (`__registerSeed`). A file that does not parse is left to the bundler, which reports the error.
fn check_seed_shape(name: &str, text: &str) -> Result<(), BuildError> {
    use oxc::ast::ast::{BindingPattern, ExportDefaultDeclarationKind, Statement};
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, text, SourceType::ts()).parse();
    if !parsed.diagnostics.is_empty() {
        return Ok(());
    }
    let shape = |reason: &str| BuildError::SeedShape { file: name.to_string(), reason: reason.to_string() };
    let mut consts: BTreeMap<&str, &Expression<'_>> = BTreeMap::new();
    let mut functions: BTreeSet<&str> = BTreeSet::new();
    let mut default = None;
    let mut named_default = false;
    for statement in &parsed.program.body {
        match statement {
            Statement::VariableDeclaration(declaration) => {
                for declarator in &declaration.declarations {
                    if let (BindingPattern::BindingIdentifier(id), Some(init)) = (&declarator.id, &declarator.init) {
                        consts.insert(id.name.as_str(), init);
                    }
                }
            }
            Statement::FunctionDeclaration(function) => {
                if let Some(id) = &function.id {
                    functions.insert(id.name.as_str());
                }
            }
            Statement::ExportDefaultDeclaration(export) => default = Some(&export.declaration),
            // `export { seed as default }`: the text does not settle it.
            Statement::ExportNamedDeclaration(export) => {
                named_default |= export.specifiers.iter().any(|specifier| specifier.exported.name() == "default");
            }
            _ => {}
        }
    }
    let Some(declaration) = default else {
        return if named_default { Ok(()) } else { Err(shape("it has no default export, which must be a function")) };
    };
    let expression = match declaration {
        ExportDefaultDeclarationKind::FunctionDeclaration(_) => return Ok(()),
        ExportDefaultDeclarationKind::ClassDeclaration(_) => return Err(shape("the default export is a class")),
        ExportDefaultDeclarationKind::TSInterfaceDeclaration(_) => return Err(shape("it has no default export")),
        other => match other.as_expression() {
            Some(expression) => expression,
            None => return Ok(()),
        },
    };
    match seed_export_of(expression, &consts, &functions, 0) {
        SeedExport::NotAFunction(reason) => Err(shape(reason)),
        SeedExport::Function | SeedExport::Unknown => Ok(()),
    }
}

/// What the default export of a data step is, as far as the text tells.
enum Export<'a> {
    /// An object with this `up` property (`None`: no `up`, and no spread that could bring one), and whether it names a `down`.
    Object(Option<&'a Expression<'a>>, bool),
    /// A value that is not an object (a literal, a function, a class).
    NotAnObject(&'static str),
    /// Something that the text does not settle (a call, an import, a spread): the load checks it.
    Unknown,
}

/// The default export `expression`, through the type wrappers of TypeScript and the const that an identifier names.
fn export_of<'a>(expression: &'a Expression<'a>, consts: &BTreeMap<&'a str, &'a Expression<'a>>, depth: u8) -> Export<'a> {
    use oxc::ast::ast::{ObjectPropertyKind, PropertyKey};
    match expression.get_inner_expression() {
        Expression::ObjectExpression(object) => {
            let mut up = None;
            let mut down = false;
            for property in &object.properties {
                match property {
                    ObjectPropertyKind::SpreadProperty(_) => return Export::Unknown,
                    ObjectPropertyKind::ObjectProperty(property) => {
                        let named = match &property.key {
                            PropertyKey::StaticIdentifier(name) => Some(name.name.as_str()),
                            PropertyKey::StringLiteral(text) => text.value.as_str(),
                            // A computed key that is no literal can name `down`: unknown means keep the module.
                            _ => {
                                down = true;
                                None
                            }
                        };
                        if named == Some("up") {
                            up = Some(&property.value);
                        }
                        down |= named == Some("down");
                    }
                }
            }
            Export::Object(up, down)
        }
        Expression::Identifier(name) if depth < 8 => match consts.get(name.name.as_str()) {
            Some(value) => export_of(value, consts, depth + 1),
            None => Export::Unknown,
        },
        Expression::StringLiteral(_)
        | Expression::NumericLiteral(_)
        | Expression::BooleanLiteral(_)
        | Expression::NullLiteral(_)
        | Expression::BigIntLiteral(_)
        | Expression::TemplateLiteral(_)
        | Expression::ArrayExpression(_) => Export::NotAnObject("the default export is not an object"),
        Expression::FunctionExpression(_) | Expression::ArrowFunctionExpression(_) | Expression::ClassExpression(_) => {
            Export::NotAnObject("the default export is a function or a class, and a data step is an object with `up`")
        }
        _ => Export::Unknown,
    }
}

/// True for a value that is certainly not a function.
fn is_no_function(value: &Expression<'_>) -> bool {
    matches!(
        value.get_inner_expression(),
        Expression::StringLiteral(_)
            | Expression::NumericLiteral(_)
            | Expression::BooleanLiteral(_)
            | Expression::NullLiteral(_)
            | Expression::BigIntLiteral(_)
            | Expression::TemplateLiteral(_)
            | Expression::ArrayExpression(_)
            | Expression::ObjectExpression(_)
    )
}

/// The check `migration_step_shape`: the default export of the data step `name` is an object with a function `up`. It
/// reads the text only: a form that it cannot settle (an import, a call) passes, and the load of the bundle checks it
/// (`__registerMigrationStep`). A file that does not parse is left to the bundler, which reports the error.
///
/// The answer is whether the step can have a `down`: false only when the text shows an object with no `down`. A form that
/// the text does not settle can have one, and it gets a stored module (the ledger keeps the module only of a step that
/// registers a `down`).
fn check_step_shape(name: &str, text: &str) -> Result<bool, BuildError> {
    use oxc::ast::ast::{BindingPattern, ExportDefaultDeclarationKind, Statement};
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, text, SourceType::ts()).parse();
    if !parsed.diagnostics.is_empty() {
        return Ok(true);
    }
    let shape = |reason: &str| BuildError::MigrationStepShape { file: name.to_string(), reason: reason.to_string() };
    let mut consts: BTreeMap<&str, &Expression<'_>> = BTreeMap::new();
    let mut default = None;
    for statement in &parsed.program.body {
        match statement {
            Statement::VariableDeclaration(declaration) => {
                for declarator in &declaration.declarations {
                    if let (BindingPattern::BindingIdentifier(id), Some(init)) = (&declarator.id, &declarator.init) {
                        consts.insert(id.name.as_str(), init);
                    }
                }
            }
            Statement::ExportDefaultDeclaration(export) => default = Some(&export.declaration),
            _ => {}
        }
    }
    let Some(declaration) = default else {
        return Err(shape("it has no default export, which must be an object with a function `up`"));
    };
    let expression = match declaration {
        ExportDefaultDeclarationKind::FunctionDeclaration(_) | ExportDefaultDeclarationKind::ClassDeclaration(_) => {
            return Err(shape("the default export is a function or a class, and a data step is an object with `up`"));
        }
        ExportDefaultDeclarationKind::TSInterfaceDeclaration(_) => return Err(shape("it has no default export")),
        other => match other.as_expression() {
            Some(expression) => expression,
            None => return Ok(true),
        },
    };
    match export_of(expression, &consts, 0) {
        Export::Object(Some(up), _) if is_no_function(up) => Err(shape("the `up` of the default export is not a function")),
        Export::Object(None, _) => Err(shape("the default export has no function `up`")),
        Export::NotAnObject(reason) => Err(shape(reason)),
        Export::Object(Some(_), down) => Ok(down),
        Export::Unknown => Ok(true),
    }
}

/// The first import chain from an entry to a module for which `found` is true: a walk of the graph in breadth order from
/// the entries (in the order of `roots`), each importer's imports in the order of their names, so the chain is one of the
/// shortest and does not depend on the order in which Rolldown resolved the imports. Each file as an error names it.
fn import_chain(
    owners: &Owners,
    edges: &BTreeMap<String, BTreeSet<String>>,
    roots: &[String],
    found: impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut parent: BTreeMap<&str, &str> = BTreeMap::new();
    let mut queue: VecDeque<&str> = roots.iter().map(String::as_str).collect();
    let mut visited: BTreeSet<&str> = queue.iter().copied().collect();
    while let Some(id) = queue.pop_front() {
        if found(id) {
            let mut chain = vec![id];
            let mut at = id;
            while let Some(up) = parent.get(at) {
                chain.push(up);
                at = up;
            }
            // The entry of a package is no file of the app: a chain starts at the first file that it imports.
            return chain
                .into_iter()
                .rev()
                .filter(|id| !id.starts_with(ENTRY_PREFIX_RESOLVED))
                .map(|id| owners.name(Path::new(split_query(id).0)))
                .collect();
        }
        let mut next: Vec<&str> = edges.get(id).map_or_default(|set| set.iter().map(String::as_str).collect());
        next.sort_by_cached_key(|id| owners.name(Path::new(split_query(id).0)));
        for child in next {
            if visited.insert(child) {
                parent.insert(child, id);
                queue.push_back(child);
            }
        }
    }
    Vec::new()
}

/// The first file that a package reaches (through files that no package owns, since a direct import is refused at the
/// resolve) and that another package owns, as the error of the build. The walk of each input is in breadth order. A step
/// into a file of another package is allowed only along an entry edge (an import of a published entry by npm name), and
/// the walk goes on as that package: a file that a package reaches is judged for the package whose code it runs as.
fn reached_other_package(owners: &Owners, seen: &Seen) -> Option<BuildError> {
    for (index, _) in owners.inputs() {
        let root = owners.root(index);
        let mut queue = VecDeque::from([(root.as_str(), index)]);
        let mut visited = BTreeSet::from([(root.as_str(), index)]);
        while let Some((id, as_package)) = queue.pop_front() {
            let mut next: Vec<&str> = seen.edges.get(id).map_or_default(|set| set.iter().map(String::as_str).collect());
            next.sort_by_cached_key(|id| owners.name(Path::new(split_query(id).0)));
            for child in next {
                let file = Path::new(split_query(child).0);
                let step = match owners.owner_of_id(child) {
                    Some(other) if other != as_package => {
                        if !seen.entry_edges.contains_key(&(id.to_string(), child.to_string())) {
                            return Some(BuildError::ServerCrossPackageImport(Box::new(CrossPackageImport {
                                importer: owners.name(Path::new(split_query(id).0)),
                                import: owners.name(file),
                                package: owners.packages[as_package].name.clone(),
                                other: owners.packages[other].name.clone(),
                            })));
                        }
                        other
                    }
                    _ => as_package,
                };
                if visited.insert((child, step)) {
                    queue.push_back((child, step));
                }
            }
        }
    }
    None
}

/// Spec 14.4.3: the import closure of each entry that a file imports from another package never reaches
/// `ferrobase:server` (a file that imports the instance of its package, or a source that names an instance). Judged for
/// each import, not for the map (ruling 19). The first entry edge in the order of its importer and its import fails.
fn check_pure(owners: &Owners, seen: &Seen) -> Result<(), BuildError> {
    let names_instance: BTreeSet<&str> =
        seen.externals.iter().filter(|(_, import)| import.starts_with(INSTANCE_PREFIX)).map(|(importer, _)| importer.as_str()).collect();
    let impure = |id: &str| seen.instance_importers.contains(id) || names_instance.contains(id);
    let mut edges: Vec<(String, &str, &str)> = seen
        .entry_edges
        .iter()
        .map(|((importer, target), import)| (owners.name(Path::new(split_query(importer).0)), import.as_str(), target.as_str()))
        .collect();
    edges.sort_unstable();
    for (_, import, target) in edges {
        let path = import_chain(owners, &seen.edges, &[target.to_string()], impure);
        if !path.is_empty() {
            return Err(BuildError::PackageImportNotPure { entry: import.to_string(), path });
        }
    }
    Ok(())
}

/// The names of the packages whose entry reaches the module `id`, or, for a file of a package, that package: the package
/// that an error or a warning names for a module.
fn packages_of(owners: &Owners, edges: &BTreeMap<String, BTreeSet<String>>, id: &str) -> String {
    let file = Path::new(split_query(id).0);
    if let Some(index) = owners.owner_of(&file.canonicalize().unwrap_or_else(|_| file.to_path_buf())) {
        return owners.packages[index].name.clone();
    }
    let reached = |index: usize| {
        let root = owners.root(index);
        let mut queue = VecDeque::from([root.as_str()]);
        let mut visited = BTreeSet::from([root.as_str()]);
        while let Some(at) = queue.pop_front() {
            if at == id {
                return true;
            }
            for child in edges.get(at).into_iter().flatten() {
                if visited.insert(child.as_str()) {
                    queue.push_back(child.as_str());
                }
            }
        }
        false
    };
    let names: Vec<&str> = owners.inputs().filter(|(index, _)| reached(*index)).map(|(_, owner)| owner.name.as_str()).collect();
    names.join(", ")
}

/// The error of Rolldown's diagnostics, each with its own code (`unresolved_import`, `missing_export`, ...) and its
/// place relative to the app.
fn bundle_error<D: std::borrow::Borrow<BuildDiagnostic>>(diagnostics: &[D], app: &Path) -> BuildError {
    BuildError::ServerBundle(diagnostics.iter().map(|d| Diagnostic::from_rolldown(d.borrow(), app)).collect())
}

/// Builds the server code of `packages` (in dependency order) of `app`: one entry module for each package, and the
/// chunks that they share. Each import of `ferrobase:server` of a package stays in its module as an import of
/// `ferrobase:server/<package>` (the runtime gives each package its own instance).
///
/// The output is ES modules with code splitting and no minify. TypeScript types are removed (`import type` only: an unused
/// value import stays, so a wrong path in it is an error). Bare imports resolve from `<app>/node_modules` with the
/// conditions `browser`, `default`, and `import` for an import or `require` for a `require()`, and the main fields
/// `module`, `browser` and `main` (the runtime has no Node built-ins, so a package's browser build is the one that can
/// run) and the object form of the `browser` field (a
/// path or a bare module remapped to a path, or stubbed with `false` as an empty module); `process.env.NODE_ENV` is
/// `"production"`.
/// The source maps have no `sourcesContent`, and their sources are relative to the app (`packages/<name>/…` for a file of a
/// package, also a package that the app links from outside it). The function writes no file, and the same app gives the
/// same bytes wherever it is.
///
/// The entry of a package imports its entry file (`ServerPackageInput::entry`), then each data step of its migrations, and
/// registers each step. The check of `server/ferrobase-fields.ts` of each package runs when its code imports the module.
/// `app_argument` is the `--app` text of the command, as the user gave it, for the message of `server_fields_stale`.
///
/// The list that comes with the result has each file that the build read (canonical, sorted; no virtual module; see
/// `schema_bundle::read_files`), and the entry file of a package that has none, also when it does not exist. The list is
/// there also when the build failed: the dev session watches the files of a failed build, so that their fix builds it again.
///
/// # Errors
///
/// - `BuildError::ServerDirRemoved`: the app has the directory `server/`.
/// - `BuildError::ServerBundle`: a name that breaks the grammar of a package name; a Rolldown error, an unresolved import
///   or a missing export (in app code and in `node_modules`); an import by a virtual module that the build does not know.
/// - `BuildError::ServerCrossPackageImport`: the code of a package reaches a file of another package.
/// - `BuildError::ServerImportOutsidePackage`: a file that is no file of a package imports `ferrobase:server`.
/// - `BuildError::FileRefused`: an import that the read rule of `crate::sources` refuses.
/// - `BuildError::ServerImportsSchema`: a module imports a value from a schema module.
/// - `BuildError::ServerFieldsStale`: see above.
/// - `BuildError::ServerNativeAddon`: a package of the bundle has a native addon (the five checks of spec 5.3).
/// - `BuildError::ServerNodeBuiltin`: bundled code imports a Node built-in.
/// - `BuildError::ServerExternalImport`: an output module would import a module that the runtime does not give (a URL, a
///   `data:` URL, a name of `ferrobase:`).
/// - `BuildError::ServerRequire`: a call of `require` stays in the module outside a `try` block.
///
/// The warning `server_optional_require`: a call of `require` stays in the module inside a `try` block.
///
/// Only bundled code counts for the built-in, addon-import and external-import rules: a module that tree-shaking
/// drops does not.
pub async fn build_server_bundle_with_files(
    app: &Path,
    packages: &[ServerPackageInput<'_>],
    app_argument: &str,
) -> (Result<ServerBundle, BuildError>, Vec<PathBuf>) {
    build_server_bundle_with_imports(app, packages, &PackageImports::default(), app_argument).await
}

/// [`build_server_bundle_with_files`] with the map of the installed packages (spec 14.4): a file of a package imports
/// the published modules of a required peer, and its own files, by npm name. The entry that a server file imports from
/// another package must be pure: its import closure never reaches `ferrobase:server`. The packages of the map that are no
/// input own their files too (ruling 13): no entry module is made for them.
///
/// # Errors
///
/// Those of [`build_server_bundle_with_files`], and `package_not_a_peer`, `package_import_optional`,
/// `package_import_unknown`, `package_export_missing`, `unsupported_import` (a query on an entry, the entry of an absent
/// optional peer) and `package_import_not_pure`.
pub async fn build_server_bundle_with_imports(
    app: &Path,
    packages: &[ServerPackageInput<'_>],
    imports: &PackageImports,
    app_argument: &str,
) -> (Result<ServerBundle, BuildError>, Vec<PathBuf>) {
    let span =
        tracing::info_span!("server_module", app = %app.display(), duration_ms = tracing::field::Empty, warnings = tracing::field::Empty);
    let started = std::time::Instant::now();
    let app = match app.canonicalize() {
        Ok(app) => app,
        Err(source) => return (Err(BuildError::AppDir { path: app.to_path_buf(), source }), Vec::new()),
    };
    let reads = Arc::new(Reads::default());
    let mut watched = Vec::new();
    let mut down_keys = Vec::new();
    let mut result = build_in_span(&app, packages, imports, app_argument, &reads, &mut watched, StepBuild::Packages(&mut down_keys))
        .instrument(span.clone())
        .await;
    // The modules come after the whole build has passed, so that an error of the whole build is the one that the caller sees.
    if let Ok(bundle) = &mut result {
        match step_modules(&app, packages, imports, app_argument, &down_keys).instrument(span.clone()).await {
            Ok(modules) => bundle.step_modules = modules,
            Err(error) => result = Err(error),
        }
    }
    span.record("duration_ms", u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    if let Ok(bundle) = &result {
        span.record("warnings", bundle.warnings.len());
    }
    let mut files = crate::schema_bundle::read_files(&app, &reads, &watched);
    // The file that a package would get when it has none: the dev session watches it, so that its creation builds again.
    files.extend(packages.iter().filter(|package| package.entry.is_none()).map(|package| {
        let dir = package.dir.canonicalize().unwrap_or_else(|_| package.dir.to_path_buf());
        dir.join("server/index.ts")
    }));
    if app.join("server").is_dir() {
        files.push(app.join("server"));
    }
    files.sort();
    files.dedup();
    (result, files)
}

/// Whether the package at `dir` has data steps: a file `migrations/*.data.ts`. A package with a data step has server
/// code, also with no entry file.
pub fn has_data_steps(dir: &Path) -> bool {
    std::fs::read_dir(dir.join(MIGRATIONS_DIR))
        .is_ok_and(|entries| entries.filter_map(Result::ok).any(|entry| entry.file_name().to_string_lossy().ends_with(DATA_STEP_SUFFIX)))
}

/// How the server code of a package starts (see [`server_entry`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEntry {
    /// The entry file, relative to the directory of the package.
    File(String),
    /// No entry file: the entry is generated, because the package has data steps or a seed.
    Generated,
}

impl ServerEntry {
    /// The entry file for [`ServerPackageInput::entry`].
    #[must_use]
    pub fn file(&self) -> Option<&str> {
        match self {
            ServerEntry::File(file) => Some(file),
            ServerEntry::Generated => None,
        }
    }
}

/// The one rule that chooses the packages with server code: `declared` (the `server` of the manifest of the package at
/// `dir`), else `server/index.ts` when it is a file; with neither, the package has server code only when it has a data
/// step or a `seed` (relative to `dir`, as the manifest names it). `None`: the package has no server code. Each server build of the app
/// uses this rule.
#[must_use]
pub fn server_entry(dir: &Path, declared: Option<&str>, seed: Option<&str>) -> Option<ServerEntry> {
    if let Some(declared) = declared {
        return Some(ServerEntry::File(declared.to_string()));
    }
    if dir.join("server/index.ts").is_file() {
        return Some(ServerEntry::File("server/index.ts".to_string()));
    }
    // A seed that the manifest names counts also when the file is missing: the build then refuses it (`file_refused`), as it
    // does for a package with an entry file, and the package does not drop out of the build in silence.
    (has_data_steps(dir) || seed.is_some()).then_some(ServerEntry::Generated)
}

/// The server build of the packages that the app holds as directories of `packages/` (no manifest is read, so each entry
/// is the default one of [`server_entry`], and none has a seed: a seed matters only in the server build), in the order of the names. The web build uses it when its caller gives no server
/// build. `fields_modules` gives the text of each package by name; `imports` is the map of the imports between packages
/// that the web build read from its watch (spec 14.4), so that a server file that imports a peer entry resolves.
///
/// # Errors
/// Those of [`build_server_bundle_with_imports`].
pub(crate) async fn build_directory_packages(
    app: &Path,
    fields_modules: &BTreeMap<String, String>,
    imports: &PackageImports,
    app_argument: &str,
) -> (Result<ServerBundle, BuildError>, Vec<PathBuf>) {
    let dirs = match crate::schema_bundle::package_dirs(app) {
        Ok(dirs) => dirs,
        Err(error) => return (Err(error), Vec::new()),
    };
    let held: Vec<(String, PathBuf, ServerEntry)> =
        dirs.into_iter().filter_map(|(name, dir)| server_entry(&dir, None, None).map(|entry| (name, dir, entry))).collect();
    let inputs: Vec<ServerPackageInput<'_>> = held
        .iter()
        .map(|(name, dir, entry)| ServerPackageInput {
            name,
            dir,
            entry: entry.file(),
            version: "",
            fields_module: fields_modules.get(name).map(String::as_str),
            seed: None,
        })
        .collect();
    build_server_bundle_with_imports(app, &inputs, imports, app_argument).await
}

/// The check of `server/ferrobase-fields.ts` of `owner` against the text that it must have (CRLF counts as LF:
/// `crate::text::same_generated_text`). `app_argument` is the `--app` text for the message.
fn check_fields_module(owner: &Owner, expected: &str, app_argument: &str) -> Result<(), BuildError> {
    let path = owner.dir.join(FIELDS_MODULE);
    let file = format!("packages/{}/{FIELDS_MODULE}", owner.name);
    let stale = |reason| BuildError::ServerFieldsStale { reason, app: app_argument.to_string(), file: file.clone() };
    match std::fs::read(&path) {
        Ok(bytes) if crate::text::same_generated_text(&bytes, expected) => Ok(()),
        Ok(_) => Err(stale("differs")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(stale("absent")),
        Err(error) => Err(io("read", &file)(error)),
    }
}

/// The file name of an output chunk: `[A-Za-z0-9_-]+\.js`, as the runtime names a module of the bundle.
fn file_name_ok(file: &str) -> bool {
    file.strip_suffix(".js")
        .is_some_and(|stem| !stem.is_empty() && stem.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'))
}

/// Whether `file` is `server/<file>` with a file name of [`file_name_ok`]: the name of a module of an output.
pub(crate) fn output_file_ok(file: &str) -> bool {
    file.strip_prefix("server/").is_some_and(file_name_ok)
}

fn failed(message: String) -> BuildError {
    BuildError::ServerBundle(vec![Diagnostic::new("server_bundle_failed", message)])
}

/// What one run of `build_in_span` builds.
enum StepBuild<'a> {
    /// The packages of the app. The run adds the key of each data step that can have a `down` to the list.
    Packages(&'a mut Vec<String>),
    /// The stored module of the data step with this key: one entry with this step only, in one output module.
    Step(&'a str),
}

/// The stored module of each data step of `keys` (`<package>/<stem>`): one build of the step alone, with every import
/// inlined except `ferrobase:server/<package>`.
///
/// # Errors
/// A build error of the step; a step whose module is more than one module (`step_module_chunks`).
async fn step_modules(
    app: &Path,
    packages: &[ServerPackageInput<'_>],
    imports: &PackageImports,
    app_argument: &str,
    keys: &[String],
) -> Result<Vec<StepModule>, BuildError> {
    let mut made = Vec::new();
    for key in keys {
        let input = key.split_once('/').and_then(|(package, _)| packages.iter().find(|input| input.name == package));
        let Some(input) = input else {
            return Err(failed(format!("the data step {key} belongs to no package of the build")));
        };
        let mut bundle = build_in_span(
            app,
            std::slice::from_ref(input),
            imports,
            app_argument,
            &Arc::new(Reads::default()),
            &mut Vec::new(),
            StepBuild::Step(key),
        )
        .await?;
        let module = one_module(key, &mut bundle.modules)?;
        made.push(StepModule { key: key.clone(), package: input.name.to_string(), code: module.code });
    }
    Ok(made)
}

/// The one module of the build of the step `key`. A second module (a chunk) would be an import that the stored module
/// cannot resolve, so it is an error.
fn one_module(key: &str, modules: &mut Vec<OutputModule>) -> Result<OutputModule, BuildError> {
    if modules.len() != 1 {
        let files: Vec<&str> = modules.iter().map(|module| module.file.as_str()).collect();
        return Err(BuildError::ServerBundle(vec![Diagnostic::new(
            "step_module_chunks",
            format!("the data step {key} builds to {} modules ({}); a stored step module is one module", files.len(), files.join(", ")),
        )]));
    }
    Ok(modules.remove(0))
}

/// The resolve options of the server bundle.
pub(crate) fn server_resolve_options() -> ResolveOptions {
    ResolveOptions {
        extensions: Some(SERVER_EXTENSIONS.map(String::from).to_vec()),
        // `browser` comes before `main`, and is a condition: the runtime has no Node built-ins, so the entry of a
        // package that has a browser build (`debug` reads `tty` in its Node entry, `nanoid` `node:crypto`) is the
        // one that can run here. The resolver adds `import` for an import and `require` for a `require()`.
        condition_names: Some(["browser", "default"].map(String::from).to_vec()),
        main_fields: Some(["module", "browser", "main"].map(String::from).to_vec()),
        // The object form of the field: a path or a bare module remapped to a path, or stubbed with `false`.
        alias_fields: Some(vec![vec!["browser".to_string()]]),
        ..Default::default()
    }
}

/// The build of `build_server_bundle_with_files` for the canonical `app`. The plugin records what it read in `reads`,
/// and `watched` gets the files that Rolldown watches for the build, also when it fails.
async fn build_in_span(
    app: &Path,
    inputs: &[ServerPackageInput<'_>],
    imports: &PackageImports,
    app_argument: &str,
    reads: &Arc<Reads>,
    watched: &mut Vec<String>,
    mut build: StepBuild<'_>,
) -> Result<ServerBundle, BuildError> {
    if app.join("server").is_dir() {
        return Err(BuildError::ServerDirRemoved);
    }
    let owners = Arc::new(Owners::new(app, inputs, imports)?);
    if inputs.is_empty() {
        return Ok(ServerBundle { packages: Vec::new(), modules: Vec::new(), step_modules: Vec::new(), warnings: Vec::new() });
    }
    // Each package has an entry that imports its entry file, then each data step; its imports are the roots of the import
    // chains.
    let mut generated = BTreeMap::new();
    for (input, owner) in inputs.iter().zip(&owners.packages) {
        if let StepBuild::Step(key) = build {
            // The entry of a stored module holds this one step: no entry file, no seed and no other step.
            let mut steps = data_steps(app, owner)?;
            steps.retain(|step| step.key == key);
            generated.insert(owner.name.clone(), generated_entry(None, &steps, None));
            continue;
        }
        let index = match input.entry {
            Some(relative) => {
                let shown = format!("packages/{}/{relative}", owner.name);
                let canonical = check_package_file(app, &owner.dir, &owner.dir.join(relative)).map_err(|refusal| {
                    BuildError::FileRefused { importer: shown.clone(), import: shown.clone(), path: refusal.path, reason: refusal.reason }
                })?;
                Some(canonical.to_string_lossy().into_owned())
            }
            None => None,
        };
        let steps = data_steps(app, owner)?;
        if let StepBuild::Packages(down_keys) = &mut build {
            down_keys.extend(steps.iter().filter(|step| step.may_have_down).map(|step| step.key.clone()));
        }
        let seed = seed_file(app, owner, input.seed)?;
        generated.insert(owner.name.clone(), generated_entry(index.as_deref(), &steps, seed.as_deref()));
    }
    let roots = owners.roots();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let tsconfig = Tsconfig::load(app)?;
    let tsconfig_option = tsconfig.as_ref().map_or(TsConfig::Auto(false), |t| TsConfig::Manual(t.file().to_path_buf()));
    let plugin = ServerModulePlugin {
        owners: owners.clone(),
        tsconfig,
        schema_files: schema_files(app)?,
        seen: seen.clone(),
        reads: reads.clone(),
        generated,
        imports: imports.clone(),
        members: crate::package_imports::MemberCheck::new(&SERVER_EXTENSIONS),
    };
    let options = BundlerOptions {
        // Only the app's own tsconfig (as in the web build): none above the app, so that the bytes do not depend on
        // the directories around the app. Its `paths` apply to server code, as `tsc` reads them (spec 5.2).
        tsconfig: Some(tsconfig_option),
        input: Some(
            owners
                .inputs()
                .map(|(_, owner)| InputItem { name: Some(owner.name.clone()), import: format!("{ENTRY_PREFIX}{}", owner.name) })
                .collect(),
        ),
        cwd: Some(app.to_path_buf()),
        dir: Some(app.join(OUTPUT_DIR).display().to_string()),
        platform: Some(Platform::Neutral),
        format: Some(OutputFormat::Esm),
        // One entry for each package, and the modules that two packages share in chunks (ruling 7). The name of an entry is
        // its package. A chunk that holds files of one package and that only it reaches (a lazy `import()`) is
        // `<package>_<hash>.js`: the runtime gives it the instance of that package. Any other chunk (a pure module of a
        // package that two packages reach too) is `chunk-<hash>.js`. No package name has a `-` or a `_`, so no chunk is
        // named as an entry, and no shared chunk is named for a package.
        // A stored step module is one module: a dynamic import of the step is inlined, not split into a chunk.
        code_splitting: Some(rolldown::CodeSplittingMode::Bool(!matches!(build, StepBuild::Step(_)))),
        // An entry gets no export that its code does not have. With the default, an entry with no `export` takes the code
        // that it shares with a lazy chunk, and the chunk imports the entry, which no module may import.
        preserve_entry_signatures: Some(rolldown_common::PreserveEntrySignatures::Strict),
        entry_filenames: Some("[name].js".to_string().into()),
        chunk_filenames: Some(chunk_filenames(owners.clone(), seen.clone())),
        minify: Some(RawMinifyOptions::Bool(false)),
        sourcemap: Some(SourceMapType::Hidden),
        sourcemap_exclude_sources: Some(true),
        sourcemap_path_transform: Some(source_path_transform(owners.clone())),
        // No `// <path>` line at the start of each module: Rolldown writes the path relative to the app, which for a
        // package that the app links from outside it depends on where the app is. The map names each source.
        experimental: Some(rolldown_common::ExperimentalOptions {
            attach_debug_info: Some(rolldown_common::AttachDebugInfo::None),
            ..Default::default()
        }),
        define: Some([("process.env.NODE_ENV".to_string(), "\"production\"".to_string())].into_iter().collect()),
        resolve: Some(server_resolve_options()),
        // Keep an unused value import: TypeScript's default drops it before it is resolved, so a wrong path in it
        // would pass the build unseen. Only `import type` is removed, before the schema check sees the import.
        transform: Some(BundlerTransformOptions {
            typescript: Some(rolldown::TypeScriptOptions { only_remove_type_imports: Some(true), ..Default::default() }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut bundler = Bundler::with_plugins(options, vec![Arc::new(Pluginable::new(plugin))]).map_err(BuildError::Bundler)?;
    let result = bundler.generate().await;
    watched.extend(bundler.watch_files().iter().map(|id| id.to_string()));
    let mut seen = std::mem::take(&mut *seen.lock().unwrap_or_else(PoisonError::into_inner));

    // First (G4): the hook refused the import before its target loaded, and each other error may follow from it.
    if let Some(row) = seen.client_import.take() {
        if seen.client_imports_more > 0 {
            tracing::debug!(more = seen.client_imports_more, "the server build refused more imports of client code than it keeps");
        }
        let mut chain = import_chain(&owners, &seen.edges, &roots, |id| id == row.importer_id);
        chain.push(row.target);
        let (importer, import) = row.key;
        return Err(BuildError::ClientCodeImported { importer, import, why: row.why.into_boxed_str(), chain });
    }
    seen.refused.sort_by(|a, b| a.0.cmp(&b.0));
    if let Some((_, error)) = std::mem::take(&mut seen.refused).into_iter().next() {
        return Err(error);
    }
    if let Some(error) = reached_other_package(&owners, &seen) {
        return Err(error);
    }
    check_pure(&owners, &seen)?;
    seen.schema_imports.sort();
    if let Some((importer, import)) = std::mem::take(&mut seen.schema_imports).into_iter().next() {
        return Err(BuildError::ServerImportsSchema { importer, import });
    }
    for (input, (index, owner)) in inputs.iter().zip(owners.packages.iter().enumerate()) {
        if let Some(expected) = input.fields_module
            && seen.fields_imported.contains(&index)
        {
            check_fields_module(owner, expected, app_argument)?;
        }
    }
    let output = result.map_err(|errors| bundle_error(&errors.into_vec(), app))?;
    let chunks: Vec<_> = output
        .assets
        .iter()
        .filter_map(|asset| match asset {
            Output::Chunk(chunk) => Some(chunk),
            Output::Asset(_) => None,
        })
        .collect();
    if let Some(chunk) = chunks.iter().find(|chunk| !file_name_ok(&chunk.filename)) {
        return Err(failed(format!(
            "Rolldown named an output module {:?}, which is no name of a module of the server bundle",
            chunk.filename
        )));
    }
    let entry_file = |owner: &Owner| format!("{}.js", owner.name);
    for (_, owner) in owners.inputs() {
        if !chunks.iter().any(|chunk| chunk.filename == entry_file(owner)) {
            return Err(failed(format!("Rolldown made no entry module for the package {}", owner.name)));
        }
    }
    let is_entry = |file: &str| owners.inputs().any(|(_, owner)| entry_file(owner) == file);
    let chunk_files: BTreeSet<String> = chunks.iter().map(|chunk| chunk.filename.to_string()).filter(|file| !is_entry(file)).collect();
    // The package that each chunk of its own files is named for, checked: only that package reaches each module of the
    // chunk, so the instance of the package that the chunk gets runs no code that another package calls.
    let reach = reach_of(&owners, &seen.edges);
    let mut chunk_owner: BTreeMap<&str, &Owner> = BTreeMap::new();
    for chunk in chunks.iter().filter(|chunk| !is_entry(&chunk.filename)) {
        let Some((index, owner)) = chunk_package(&chunk.filename).and_then(|name| owners.inputs().find(|(_, owner)| owner.name == name))
        else {
            continue;
        };
        let only = BTreeSet::from([index]);
        let reached = chunk.module_ids.iter().filter(|id| !id.starts_with('\0')).find(|id| reach.get(id.as_str()) != Some(&only));
        if let Some(id) = reached {
            let shown = owners.name(Path::new(split_query(id).0));
            return Err(failed(format!(
                "the module {shown} is in the chunk {} of the package {}, and another package reaches it too",
                chunk.filename, owner.name
            )));
        }
        chunk_owner.insert(chunk.filename.as_str(), owner);
    }

    // Only the code in the bundle counts: an import of a module that tree-shaking dropped is no import of the module.
    let bundled: BTreeSet<String> = chunks.iter().flat_map(|chunk| chunk.module_ids.iter().map(ToString::to_string)).collect();
    seen.builtins.retain(|(importer, _)| bundled.contains(importer));
    seen.addon_imports.retain(|importer| bundled.contains(importer));
    seen.externals.retain(|(importer, _)| bundled.contains(importer));
    let warnings = npm_checks(&owners, &roots, &seen, &bundled)?;
    let (fatal, other): (Vec<_>, Vec<_>) = output.warnings.iter().partition(|w| FATAL_WARNINGS.contains(&w.kind().to_string().as_str()));
    if !fatal.is_empty() {
        return Err(bundle_error(&fatal, app));
    }
    check_externals(&owners, &roots, &seen)?;
    let entry_imports: BTreeSet<String> = owners.inputs().map(|(_, owner)| format!("./{}", entry_file(owner))).collect();
    let mut require_warnings = Vec::new();
    let mut made: BTreeMap<String, OutputModule> = BTreeMap::new();
    for chunk in &chunks {
        let own_instance = owners.inputs().map(|(_, owner)| owner).find(|owner| entry_file(owner) == chunk.filename.as_str());
        let mut allowed: BTreeSet<String> = chunk_files.iter().map(|file| format!("./{file}")).collect();
        let instance_owner = own_instance.or_else(|| chunk_owner.get(chunk.filename.as_str()).copied());
        allowed.extend(instance_owner.map(|owner| format!("{INSTANCE_PREFIX}{}", owner.name)));
        let label = instance_owner.map_or_else(
            || owners.inputs().map(|(_, owner)| owner.name.as_str()).collect::<Vec<_>>().join(", "),
            |owner| owner.name.clone(),
        );
        let locate = source_locator(&chunk.code, chunk.map.as_ref());
        let rules = OutputRules { allowed: &allowed, entries: &entry_imports, module: &chunk.filename, label: &label };
        require_warnings.extend(output_imports(&owners, &roots, &seen, &chunk.code, &rules, &locate)?);
        let map = match &chunk.map {
            Some(map) => map.to_json_string(),
            // Rolldown makes no map for a module with no mapped source (an entry with no code of its own).
            None => EMPTY_MAP.to_string(),
        };
        made.insert(chunk.filename.to_string(), OutputModule { file: format!("server/{}", chunk.filename), code: chunk.code.clone(), map });
    }
    let mut modules = Vec::new();
    let mut entries = Vec::new();
    for (input, owner) in inputs.iter().zip(&owners.packages) {
        let file = entry_file(owner);
        if let Some(module) = made.remove(&file) {
            entries.push(ServerBundlePackage { name: owner.name.clone(), entry: module.file.clone(), version: input.version.to_string() });
            modules.push(module);
        }
    }
    // The chunks in the order of their names (`made` is ordered by name).
    modules.extend(made.into_values());
    let mut all: Vec<Diagnostic> = other.iter().map(|w| Diagnostic::from_rolldown(w, app)).collect();
    all.extend(warnings);
    all.extend(require_warnings);
    Ok(ServerBundle { packages: entries, modules, step_modules: Vec::new(), warnings: all })
}

/// A call of `require` that stays in the output: Rolldown writes `__require(…)` for a `require` of CommonJS code that
/// it did not bundle (a computed name, or a name that does not resolve inside a `try` block).
#[derive(Debug)]
struct RequireCall {
    /// The byte offset of the call in the module text.
    offset: u32,
    /// The name, when it is a string literal.
    specifier: Option<String>,
    /// The call is in the `try` block of a `try` statement of the same function: the `catch` gets its error.
    guarded: bool,
}

/// The import specifiers of a module text: of each import and export declaration, and of each `import()`. An
/// `import()` of a value that is not a string literal (or a string with a lone surrogate) is `None`: the build cannot
/// tell what it loads. Also each call of `require` or Rolldown's `__require`.
#[derive(Default)]
struct ImportScan {
    /// Each specifier, with the byte offset of its node.
    specifiers: Vec<(Option<String>, u32)>,
    requires: Vec<RequireCall>,
    /// The number of `try` blocks of the current function around the visited node.
    tries: u32,
    /// The walk of the source files of the guard (ruling 10): a form that the server build erases (`import type`,
    /// `export type … from`, `export type *`) is no import, and an inline type import goes to `inline_type_specifiers`.
    /// The scan of the output leaves it off (the output has no type imports).
    skip_type_only: bool,
    /// With `skip_type_only`: the specifiers of the imports and re-exports whose names are all inline `type`, each with
    /// its form.
    inline_type_specifiers: Vec<(String, InlineForms)>,
}

impl ImportScan {
    /// Visits a function body: a `try` block outside the function does not guard a call that runs later.
    fn in_function(&mut self, visit: impl FnOnce(&mut Self)) {
        let outer = std::mem::take(&mut self.tries);
        visit(self);
        self.tries = outer;
    }
}

impl<'a> Visit<'a> for ImportScan {
    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        if let Expression::Identifier(callee) = &it.callee
            && (callee.name.as_str() == "require" || callee.name.as_str().starts_with("__require"))
        {
            let specifier = match it.arguments.first() {
                Some(Argument::StringLiteral(literal)) => literal.value.as_str().map(String::from),
                _ => None,
            };
            self.requires.push(RequireCall { offset: it.span.start, specifier, guarded: self.tries > 0 });
        }
        walk::walk_call_expression(self, it);
    }

    fn visit_try_statement(&mut self, it: &TryStatement<'a>) {
        self.tries += 1;
        self.visit_block_statement(&it.block);
        self.tries -= 1;
        if let Some(handler) = &it.handler {
            self.visit_catch_clause(handler);
        }
        if let Some(finalizer) = &it.finalizer {
            self.visit_block_statement(finalizer);
        }
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        self.in_function(|scan| walk::walk_function(scan, it, flags));
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        self.in_function(|scan| walk::walk_arrow_function_expression(scan, it));
    }

    fn visit_import_declaration(&mut self, it: &ImportDeclaration<'a>) {
        // Only `import type` is no import: the server build keeps `import { type X } from 's'` as `import 's'`, so that
        // file runs on the server (review I1 of Task 3). A client-only file of that form stays out of the graph by the
        // stops; any other file is server code, with the hint to write `import type`.
        if self.skip_type_only {
            if it.import_kind.is_type() {
                return;
            }
            if crate::package_imports::optional::is_type_only(it)
                && let Some(specifier) = it.source.value.as_str()
            {
                self.inline_type_specifiers.push((specifier.to_string(), InlineForms::IMPORT));
                return;
            }
        }
        self.specifiers.push((it.source.value.as_str().map(String::from), it.span.start));
    }

    fn visit_export_all_declaration(&mut self, it: &ExportAllDeclaration<'a>) {
        if self.skip_type_only && it.export_kind.is_type() {
            return;
        }
        self.specifiers.push((it.source.value.as_str().map(String::from), it.span.start));
    }

    fn visit_export_from_declaration(&mut self, it: &ExportFromDeclaration<'a>) {
        // Only `export type … from` is no import; an `export { type X } from` is followed, as an inline type import.
        if self.skip_type_only {
            if it.export_kind.is_type() {
                return;
            }
            if crate::package_imports::optional::is_type_only_export(it)
                && let Some(specifier) = it.source.value.as_str()
            {
                self.inline_type_specifiers.push((specifier.to_string(), InlineForms::EXPORT));
                return;
            }
        }
        self.specifiers.push((it.source.value.as_str().map(String::from), it.span.start));
    }

    fn visit_import_expression(&mut self, it: &ImportExpression<'a>) {
        let specifier = match &it.source {
            Expression::StringLiteral(literal) => literal.value.as_str().map(String::from),
            _ => None,
        };
        self.specifiers.push((specifier, it.span.start));
        walk::walk_import_expression(self, it);
    }
}

/// An import that Rolldown made external (a URL, a `data:` URL) or that names a module of `ferrobase:` fails with its
/// import chain. It is the first check of the output: no output module is read before it.
fn check_externals(owners: &Owners, roots: &[String], seen: &Seen) -> Result<(), BuildError> {
    let mut externals: Vec<(String, &str, &str)> = seen
        .externals
        .iter()
        .map(|(importer, import)| (owners.name(Path::new(split_query(importer).0)), importer.as_str(), import.as_str()))
        .collect();
    externals.sort_unstable();
    if let Some((_, importer, import)) = externals.first() {
        let chain = import_chain(owners, &seen.edges, roots, |id| id == *importer);
        return Err(BuildError::ServerExternalImport { import: (*import).to_string(), chain });
    }
    Ok(())
}

/// What one output module may import, and the names that its errors use.
struct OutputRules<'a> {
    /// The specifiers that the module may import: the chunks, and the instance of its package.
    allowed: &'a BTreeSet<String>,
    /// `./<package>.js` of each entry module: an import of one is a fault of the build.
    entries: &'a BTreeSet<String>,
    /// The file name of the module in `server/` (`notes.js`, `notes_<hash>.js`).
    module: &'a str,
    /// The package, or the packages, that the module belongs to, for a file that no package owns.
    label: &'a str,
}

/// The rules of one output module (`code`):
/// - The scan of the module text: the specifier of each import and export declaration and each `import()` must be in
///   `allowed`: for the entry of a package its own instance of `ferrobase:server` and the chunks, for a chunk the chunks.
///   No module imports the instance of another package, and no chunk imports an instance.
/// - Each call of `require` or `__require` that stays in the text: the runtime has no `require`, so the call
///   always throws. Outside a `try` block of its function it fails the build (`server_require`); inside one (an
///   optional dependency) it is the warning `server_optional_require`, which this returns.
///
/// The scan does not find a `require` that the code reads in another way (`const r = require; r(x)`, or
/// `globalThis.require`): that also throws at run time, with no build error. `locate` gives the source file of a
/// byte offset of `code`, from the source map. A refused import always has a chain: to its source file, else the
/// output module.
fn output_imports(
    owners: &Owners,
    roots: &[String],
    seen: &Seen,
    code: &str,
    rules: &OutputRules<'_>,
    locate: &dyn Fn(u32) -> Option<String>,
) -> Result<Vec<Diagnostic>, BuildError> {
    let OutputRules { allowed, entries, module, label } = *rules;
    let chain_to = |file: &str| {
        let found = import_chain(owners, &seen.edges, roots, |id| owners.name(Path::new(split_query(id).0)) == file);
        if found.is_empty() { vec![file.to_string()] } else { found }
    };
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, code, SourceType::mjs()).parse();
    if let Some(error) = parsed.diagnostics.first() {
        return Err(failed(format!("the server module that Rolldown made does not parse: {error}")));
    }
    let mut scan = ImportScan::default();
    scan.visit_program(&parsed.program);
    let refused = scan.specifiers.into_iter().find(|(specifier, _)| !specifier.as_ref().is_some_and(|text| allowed.contains(text)));
    if let Some((specifier, offset)) = refused {
        if let Some(entry) = specifier.as_ref().filter(|text| entries.contains(*text)) {
            return Err(failed(format!(
                "Rolldown made the output module server/{module} import the entry module {entry}; no module may import an entry module. This is a fault of the server build: report it with the app"
            )));
        }
        return Err(BuildError::ServerExternalImport {
            import: specifier.unwrap_or_else(|| "import() of a computed value".to_string()),
            chain: locate(offset).map_or_else(|| vec![format!("server/{module}")], |file| chain_to(&file)),
        });
    }
    let mut warnings = Vec::new();
    for call in scan.requires {
        let file = locate(call.offset);
        let import = match &call.specifier {
            Some(name) => format!("require(\"{name}\")"),
            None => "require() of a computed value".to_string(),
        };
        if !call.guarded {
            let chain = file.as_deref().map_or_else(Vec::new, chain_to);
            return Err(BuildError::ServerRequire { call: import, chain });
        }
        let package = file.as_deref().map_or_else(|| label.to_string(), |file| package_of_source(owners, file, label));
        let place = file.as_deref().unwrap_or("the server module");
        let message = format!(
            "the package {package} of the server bundle calls {import} in a try block ({place}). The server runtime has no require, so the call always throws, and the package runs its catch block."
        );
        let warning = Diagnostic::new("server_optional_require", message);
        warnings.push(match file {
            Some(file) => warning.in_file(file),
            None => warning,
        });
    }
    Ok(warnings)
}

/// The package of a source name of the map: the npm package (`node_modules/<name>/…` or `node_modules/@scope/<name>/…`,
/// the last `node_modules` part), the package of the app for a file of `packages/<name>/`, else `fallback`.
fn package_of_source(owners: &Owners, source: &str, fallback: &str) -> String {
    if let Some((_, rest)) = source.rsplit_once("node_modules/") {
        let mut parts = rest.split('/');
        return match (parts.next(), parts.next()) {
            (Some(scope), Some(name)) if scope.starts_with('@') => format!("{scope}/{name}"),
            (Some(name), _) => name.to_string(),
            _ => fallback.to_string(),
        };
    }
    let owner = source.strip_prefix("packages/").and_then(|rest| rest.split('/').next());
    match owner {
        Some(name) if owners.packages.iter().any(|package| package.name == name) => name.to_string(),
        _ => fallback.to_string(),
    }
}

/// The source file of each byte offset of `code`, from its source map; `None` where the map names no source.
fn source_locator<'m>(code: &'m str, map: Option<&'m oxc_sourcemap::SourceMap<'static>>) -> impl Fn(u32) -> Option<String> + 'm {
    let table = map.map(|map| (map, map.generate_lookup_table()));
    move |offset| {
        let (map, table) = table.as_ref()?;
        let before = code.get(..usize::try_from(offset).ok()?)?;
        let line_start = before.rfind('\n').map_or(0, |at| at + 1);
        let line = u32::try_from(before.matches('\n').count()).ok()?;
        let column = u32::try_from(before[line_start..].encode_utf16().count()).ok()?;
        let token = map.lookup_token(table, line, column)?;
        map.get_source(token.get_source_id()?).map(String::from)
    }
}

/// The rules for the npm packages of the bundle (spec 5.3), on the packages of `bundled`: a native addon, then a
/// Node built-in, are errors; the install scripts of a package with no addon are the warnings that this returns.
fn npm_checks(owners: &Owners, roots: &[String], seen: &Seen, bundled: &BTreeSet<String>) -> Result<Vec<Diagnostic>, BuildError> {
    let app = owners.app.as_path();
    let root_of = |id: &str| package_root(app, Path::new(split_query(id).0));
    let roots_of_npm: BTreeSet<PathBuf> = bundled.iter().filter(|id| !id.starts_with('\0')).filter_map(|id| root_of(id)).collect();
    let mut packages = roots_of_npm.iter().map(|root| Package::read(root)).collect::<Result<Vec<_>, _>>()?;
    packages.sort_by_cached_key(|p| (p.name.clone(), p.manifest_name(app)));

    // Code of the app that imports a `.node` file: the addon is the package's own.
    if let Some(importer) = seen.addon_imports.iter().find(|id| root_of(id).is_none()) {
        let chain = import_chain(owners, &seen.edges, roots, |id| id == importer);
        return Err(BuildError::ServerNativeAddon { package: packages_of(owners, &seen.edges, importer), check: "import", chain });
    }
    let mut warnings = Vec::new();
    for package in &packages {
        let imports_addon = seen.addon_imports.iter().any(|id| root_of(id).as_ref() == Some(&package.root));
        if let Some(check) = package.native_addon(imports_addon)? {
            let chain = import_chain(owners, &seen.edges, roots, |id| root_of(id).as_ref() == Some(&package.root));
            return Err(BuildError::ServerNativeAddon { package: package.name.clone(), check, chain });
        }
        warnings.extend(package.install_script_warnings(app));
    }

    let mut builtins: Vec<(String, &str, &str)> = seen
        .builtins
        .iter()
        .map(|(importer, module)| (owners.name(Path::new(split_query(importer).0)), importer.as_str(), module.as_str()))
        .collect();
    builtins.sort_unstable();
    if let Some((_, importer, module)) = builtins.first() {
        let package = root_of(importer).and_then(|root| packages.iter().find(|p| p.root == root)).map(|p| p.name.clone());
        let chain = import_chain(owners, &seen.edges, roots, |id| id == *importer);
        return Err(BuildError::ServerNodeBuiltin { module: (*module).to_string(), package, chain });
    }
    Ok(warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plan wrong-side-imports, rulings 1 and 19 and Q13: the fixed client modules by the text of the import.
    #[test]
    fn the_fixed_client_modules() {
        let refused = [
            ("react-native", "react-native"),
            ("react-native/Libraries/x", "react-native"),
            ("react-native?optional", "react-native"),
            ("one", "one"),
            ("one/router", "one"),
            ("react-dom", "react-dom"),
            ("react-dom/client", "react-dom"),
            ("react-dom/test-utils", "react-dom"),
            ("react-dom/", "react-dom"),
            ("react-dom/server-x", "react-dom"),
            ("react-dom/server.", "react-dom"),
            ("react-dom/serverx", "react-dom"),
            ("ferrobase:packages", PACKAGES_MODULE),
            ("ferrobase:packages/file/x", PACKAGES_MODULE),
        ];
        for (specifier, module) in refused {
            assert_eq!(client_module(specifier), Some(module), "{specifier}");
        }
        let allowed = [
            "react",
            "react/jsx-runtime",
            "react-dom/server",
            "react-dom/server.browser",
            "react-dom/static",
            "react-dom/static.edge",
            "react-dom/server/x",
            "react-native-web",
            "one-thing",
            "@one/x",
            "./one",
            "ferrobase:packagesx",
            "ferrobase:server",
        ];
        for specifier in allowed {
            assert_eq!(client_module(specifier), None, "{specifier}");
        }
    }

    #[test]
    fn the_npm_package_of_a_file() {
        let rows = [
            ("/app/node_modules/react-dom/cjs/x.js", Some("react-dom")),
            ("/app/node_modules/.pnpm/react-dom@19/node_modules/react-dom/index.js", Some("react-dom")),
            ("/app/node_modules/@scope/name/index.js", Some("@scope/name")),
            ("/app/node_modules/mailer/node_modules/react-native/index.js", Some("react-native")),
            ("/app/packages/notes/server/index.ts", None),
            ("/app/node_modules/@scope", None),
        ];
        for (path, npm) in rows {
            assert_eq!(npm_package_of_file(Path::new(path)).as_deref(), npm, "{path}");
        }
        // A part that is not UTF-8 above `node_modules` does not hide the package (fail closed).
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;
            let path = Path::new(std::ffi::OsStr::from_bytes(b"/app/\xff/node_modules/react-native/index.js"));
            assert_eq!(npm_package_of_file(path).as_deref(), Some("react-native"));
            let path = Path::new(std::ffi::OsStr::from_bytes(b"/app/node_modules/\xff/index.js"));
            assert_eq!(npm_package_of_file(path), None);
        }
        assert!(names_client_module("import type { V } from 'react-native'"));
        assert!(names_client_module("export { type V } from \"one/router\""));
        assert!(!names_client_module("const one = react + native"));
    }

    /// The file that the resolver of the server bundle gives for `specifier`, imported from `importer` of the fixture
    /// with `kind`.
    fn server_resolve(importer: &str, specifier: &str, kind: rolldown_common::ImportKind) -> Result<String, String> {
        use oxc_resolver::FileSystem as _;
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-require-condition").canonicalize().unwrap();
        let resolver = rolldown_resolver::Resolver::new(
            rolldown_fs::OsFileSystem::new(false),
            fixture.clone(),
            Platform::Neutral,
            &rolldown_common::TsConfig::Auto(false),
            server_resolve_options(),
        );
        resolver
            .resolve(Some(&fixture.join(importer)), specifier, kind, false)
            .map(|resolved| Path::new(resolved.path.as_str()).strip_prefix(&fixture).unwrap().to_string_lossy().replace('\\', "/"))
            .map_err(|error| error.to_string())
    }

    /// The server bundle resolves a `require()` with the `require` condition and an import with `import` (G79): a
    /// CommonJS file gets the CommonJS file of a dual package and of `@babel/runtime`'s helper, an ES module the ES
    /// module files. A package with only `import` does not resolve from a `require()`.
    #[test]
    fn a_require_takes_the_require_condition_in_the_server_bundle() {
        use rolldown_common::ImportKind::{Import, Require};
        let cjs = "node_modules/fx-lib/lib/commonjs/rows.js";
        let esm = "node_modules/fx-lib/esm/index.mjs";
        let helper = "@babel/runtime/helpers/interopRequireDefault";
        assert_eq!(server_resolve(cjs, "fx-dual", Require).unwrap(), "node_modules/fx-dual/cjs.cjs");
        assert_eq!(server_resolve(cjs, helper, Require).unwrap(), "node_modules/@babel/runtime/helpers/interopRequireDefault.js");
        assert_eq!(server_resolve(esm, "fx-dual", Import).unwrap(), "node_modules/fx-dual/esm.mjs");
        assert_eq!(server_resolve(esm, helper, Import).unwrap(), "node_modules/@babel/runtime/helpers/esm/interopRequireDefault.js");
        assert_eq!(server_resolve(esm, "fx-import-only", Import).unwrap(), "node_modules/fx-import-only/esm.mjs");
        let refused = server_resolve(cjs, "fx-import-only", Require);
        assert!(refused.is_err(), "{refused:?}");
    }

    /// A build of one step that gives no module or a chunk beside the module is refused with `step_module_chunks`.
    #[test]
    fn a_step_build_with_a_chunk_is_refused() {
        let module = |file: &str| OutputModule { file: file.to_string(), code: String::new(), map: String::new() };
        let mut one = vec![module("server/notes.js")];
        assert_eq!(one_module("notes/0002_titles", &mut one).unwrap().file, "server/notes.js");
        for mut modules in [vec![], vec![module("server/notes.js"), module("server/chunk-a.js")]] {
            let Err(BuildError::ServerBundle(diagnostics)) = one_module("notes/0002_titles", &mut modules) else {
                panic!("{} modules must be refused", modules.len())
            };
            assert_eq!(diagnostics[0].code, "step_module_chunks");
            assert!(diagnostics[0].message.contains("notes/0002_titles"), "{}", diagnostics[0].message);
        }
    }

    /// Plan wrong-side-imports, ruling 13: the build of a stored step module (`StepBuild::Step`) refuses a file of a
    /// client-only folder too, with the chain from the step.
    #[tokio::test]
    async fn a_stored_step_module_refuses_a_client_only_file() {
        let temp = ferrobase_testlog::private_tempdir();
        let package = temp.path().join("packages/notes");
        std::fs::create_dir_all(package.join("migrations")).unwrap();
        std::fs::create_dir_all(package.join("client")).unwrap();
        std::fs::write(
            package.join("migrations/0002_x.data.ts"),
            "import { a } from '../client/a'\nexport default { up: () => a, down: () => a }\n",
        )
        .unwrap();
        std::fs::write(package.join("client/a.ts"), "export const a = 1\n").unwrap();
        let app = temp.path().canonicalize().unwrap();
        let notes = crate::package_imports::ImportingPackage {
            name: "notes".into(),
            npm: Some("@t/notes".into()),
            dir: package.canonicalize().unwrap(),
            schema: None,
            exports: crate::package_imports::PackageExports::default(),
            required_peers: Vec::new(),
            optional_peers: Vec::new(),
            peer_sources: BTreeMap::new(),
            client_only: vec!["client".into()],
        };
        let imports = PackageImports::new(vec![notes], BTreeMap::new(), Vec::new()).unwrap();
        let input = ServerPackageInput { name: "notes", dir: &package, entry: None, version: "1.0.0", fields_module: None, seed: None };
        let reads = Arc::new(Reads::default());
        let result = build_in_span(&app, &[input], &imports, "app", &reads, &mut Vec::new(), StepBuild::Step("notes/0002_x")).await;
        let found = match &result {
            Err(BuildError::ClientCodeImported { importer, import, chain, .. }) => {
                Some((importer.as_str(), import.as_str(), chain.clone()))
            }
            _ => None,
        };
        let step = "packages/notes/migrations/0002_x.data.ts";
        assert_eq!(
            found,
            Some((step, "../client/a", vec![step.to_string(), "packages/notes/client/a.ts".to_string()])),
            "{:?}",
            result.as_ref().err()
        );
    }

    /// A server file that cannot be read is an error, not a guard with no server code. The file here is a directory: the
    /// read fails for each user, also for the one that can read everything.
    #[test]
    fn the_guard_does_not_load_when_a_server_file_cannot_be_read() {
        let app = ferrobase_testlog::private_tempdir();
        let server = app.path().join("packages/notes/server");
        std::fs::create_dir_all(&server).unwrap();
        load(app.path(), &ServerEntries::new()).unwrap();
        std::fs::create_dir(server.join("index.ts")).unwrap();
        let loaded = load(app.path(), &ServerEntries::new());
        assert!(matches!(loaded, Err(BuildError::Io { .. })), "{loaded:?}");
    }

    /// The guard of an app with no map and no client packages: the directories of `packages/` only.
    fn load(app: &Path, declared: &ServerEntries) -> Result<ServerCode, BuildError> {
        ServerCode::load(app, declared, &PackageImports::default(), &[])
    }

    /// Final review I1: a package of the map outside `packages/` (here under `node_modules`) has its server code in the
    /// guard: its `server/` directory, and the graph of the entry that its manifest declares.
    #[test]
    fn the_guard_knows_a_package_of_the_map_outside_packages() {
        let app = ferrobase_testlog::private_tempdir();
        let package = app.path().join("node_modules/@t/cal");
        std::fs::create_dir_all(package.join("server")).unwrap();
        std::fs::create_dir_all(package.join("src")).unwrap();
        std::fs::write(package.join("server/x.ts"), "export {}\n").unwrap();
        std::fs::write(package.join("src/main.ts"), "import './helper'\n").unwrap();
        std::fs::write(package.join("src/helper.ts"), "export {}\n").unwrap();
        let dir = package.canonicalize().unwrap();
        let cal = crate::package_imports::ImportingPackage {
            name: "cal".into(),
            npm: Some("@t/cal".into()),
            dir: dir.clone(),
            schema: None,
            exports: crate::package_imports::PackageExports::default(),
            required_peers: Vec::new(),
            optional_peers: Vec::new(),
            peer_sources: BTreeMap::new(),
            client_only: Vec::new(),
        };
        let imports = PackageImports::new(vec![cal], BTreeMap::new(), Vec::new()).unwrap();
        let declared = ServerEntries::from([("cal".to_string(), ServerStart::of(Some("src/main.ts"), None))]);
        let (x, helper) = (dir.join("server/x.ts"), dir.join("src/helper.ts"));
        let blind = load(app.path(), &declared).unwrap();
        assert!(!blind.contains(&x) && !blind.contains(&helper), "no package of the map is given");
        let code = ServerCode::load(app.path(), &declared, &imports, &[]).unwrap();
        assert!(code.contains(&x), "the server directory");
        assert!(code.contains(&helper), "the graph of the declared entry");

        // Fix round 1: the companion of a Rust package (a client package with a `companion`, and its map entry) has no JS
        // server code; its `server/` is client code. The same directory as a JS client package is server code.
        let client = |companion: Option<&str>| ClientPackage {
            name: "cal".into(),
            version: "1.0.0".into(),
            dir: package.clone(),
            companion: companion.map(String::from),
            companion_missing: None,
            routes: None,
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
        let companion = ServerCode::load(app.path(), &ServerEntries::new(), &imports, &[client(Some("@t/cal"))]).unwrap();
        assert!(!companion.contains(&x), "the server/ of a companion");
        let js = ServerCode::load(app.path(), &ServerEntries::new(), &PackageImports::default(), &[client(None)]).unwrap();
        assert!(js.contains(&x), "the server/ of a JS client package");
    }

    /// Plan wrong-side-imports, ruling 10: the walk of the guard does not enter a client-only folder of the map, so a
    /// server file's import of a client file (which the server build refuses) does not make that file server code.
    #[test]
    fn the_guard_does_not_enter_a_client_only_folder() {
        let app = ferrobase_testlog::private_tempdir();
        let package = app.path().join("packages/notes");
        std::fs::create_dir_all(package.join("client")).unwrap();
        std::fs::create_dir_all(package.join("lib")).unwrap();
        std::fs::write(package.join("seed.ts"), "import './client/x'\nimport './lib/y'\nexport default function seed() {}\n").unwrap();
        std::fs::write(package.join("client/x.ts"), "export {}\n").unwrap();
        std::fs::write(package.join("lib/y.ts"), "export {}\n").unwrap();
        let dir = package.canonicalize().unwrap();
        let notes = |client_only: Vec<String>| crate::package_imports::ImportingPackage {
            name: "notes".into(),
            npm: Some("@t/notes".into()),
            dir: dir.clone(),
            schema: None,
            exports: crate::package_imports::PackageExports::default(),
            required_peers: Vec::new(),
            optional_peers: Vec::new(),
            peer_sources: BTreeMap::new(),
            client_only,
        };
        let (x, y) = (dir.join("client/x.ts"), dir.join("lib/y.ts"));
        let plain = PackageImports::new(vec![notes(Vec::new())], BTreeMap::new(), Vec::new()).unwrap();
        let code = ServerCode::load(app.path(), &ServerEntries::new(), &plain, &[]).unwrap();
        assert_eq!((code.contains(&x), code.contains(&y)), (true, true), "no client-only folder");
        let only = PackageImports::new(vec![notes(vec!["client".into()])], BTreeMap::new(), Vec::new()).unwrap();
        let code = ServerCode::load(app.path(), &ServerEntries::new(), &only, &[]).unwrap();
        assert_eq!((code.contains(&x), code.contains(&y)), (false, true), "client.only: ['client']");
    }

    /// Ruling 17 and the security checklist: a client-only folder of a package whose real directory (a link changed
    /// after the load) is outside the package fails the build, never a silent drop.
    #[test]
    fn a_client_only_folder_that_leads_outside_the_package_fails_the_build() {
        let root = ferrobase_testlog::private_tempdir();
        let package = root.path().join("packages/notes");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::create_dir_all(root.path().join("outside")).unwrap();
        std::os::unix::fs::symlink(root.path().join("outside"), package.join("client")).unwrap();
        let dir = package.canonicalize().unwrap();
        let result = client_folders("notes", &dir, &["client".to_string()]);
        let found: Vec<(String, bool)> = result.as_ref().err().map_or_default(|error| {
            error.diagnostics().into_iter().map(|d| (d.code, d.message.contains("leads outside the package"))).collect()
        });
        assert_eq!(found, [("server_bundle_failed".to_string(), true)], "{result:?}");
    }

    /// The entry of a package is the `server` of its compiled manifest, which the caller declares: a file that only the
    /// entry imports is server code, and a `server` that the text of the manifest names elsewhere (a comment) is not read.
    #[test]
    fn the_guard_follows_the_entry_that_the_manifest_declares() {
        let app = ferrobase_testlog::private_tempdir();
        let package = app.path().join("packages/notes");
        std::fs::create_dir_all(package.join("src")).unwrap();
        std::fs::write(package.join("src/main.ts"), "import './helper'\n").unwrap();
        std::fs::write(package.join("src/helper.ts"), "export {}\n").unwrap();
        std::fs::write(package.join("manifest.ts"), "// server: 'src/decoy.ts'\nexport default {}\n").unwrap();
        std::fs::write(package.join("src/decoy.ts"), "export {}\n").unwrap();
        let helper = package.join("src/helper.ts").canonicalize().unwrap();
        let decoy = package.join("src/decoy.ts").canonicalize().unwrap();
        assert!(!load(app.path(), &ServerEntries::new()).unwrap().contains(&helper), "no entry is declared");
        let declared = ServerEntries::from([("notes".to_string(), ServerStart::of(Some("src/main.ts"), None))]);
        let code = load(app.path(), &declared).unwrap();
        assert!(code.contains(&helper));
        assert!(!code.contains(&decoy));
    }

    /// The scan of the output module `server/<module>` of the package `notes`, with the entry `./notes.js`.
    fn scan_module(module: &str, allowed: &[&str], code: &str) -> Result<(), BuildError> {
        let owners = Owners { app: PathBuf::from("/app"), packages: Vec::new(), app_client_only: Vec::new() };
        let allowed: BTreeSet<String> = allowed.iter().map(|specifier| (*specifier).to_string()).collect();
        let entries = BTreeSet::from(["./notes.js".to_string()]);
        let rules = OutputRules { allowed: &allowed, entries: &entries, module, label: "notes" };
        output_imports(&owners, &[], &Seen::default(), code, &rules, &|_| None).map(|_| ())
    }

    fn scan(code: &str) -> Result<(), BuildError> {
        scan_module("notes.js", &["ferrobase:server/notes", "./chunk-a.js"], code)
    }

    #[test]
    fn an_import_of_an_entry_module_is_a_fault_of_the_build() {
        let error = scan_module("notes_abc.js", &["./chunk-a.js"], "import { a } from \"./notes.js\";\n").unwrap_err();
        let BuildError::ServerBundle(diagnostics) = &error else { panic!("{error:?}") };
        assert_eq!(diagnostics[0].code, "server_bundle_failed");
        assert!(diagnostics[0].message.contains("./notes.js") && diagnostics[0].message.contains("server/notes_abc.js"), "{error}");
    }

    /// The scan of the output finds each form of an import, also one that no resolve hook saw.
    #[test]
    fn an_output_module_may_import_only_what_the_runtime_gives_it() {
        scan("import { db } from \"ferrobase:server/notes\";\nexport * from \"./chunk-a.js\";\nexport { x } from \"ferrobase:server/notes\";\nconst m = () => import(\"./chunk-a.js\");\n").unwrap();
        for (code, expected) in [
            ("import \"other\";\n", "other"),
            ("import x from \"ferrobase:server/notes\";\nimport y from \"node:fs\";\n", "node:fs"),
            ("import x from \"ferrobase:server\";\n", "ferrobase:server"),
            ("import x from \"ferrobase:server/crm\";\n", "ferrobase:server/crm"),
            ("import x from \"ferrobase:runtime\";\n", "ferrobase:runtime"),
            ("export * from \"https://cdn.example/a.js\";\n", "https://cdn.example/a.js"),
            ("export { a } from \"./a.js\";\n", "./a.js"),
            ("const m = () => import(\"//cdn.example/b.js\");\n", "//cdn.example/b.js"),
            ("const m = (name) => import(name);\n", "import() of a computed value"),
        ] {
            let error = scan(code).unwrap_err();
            assert!(
                matches!(&error, BuildError::ServerExternalImport { import, chain } if import == expected && chain == &["server/notes.js"]),
                "{code}: {error}"
            );
        }
    }

    /// The chain of a refused import is the source file that the map gives for the offset of that import.
    #[test]
    fn a_refused_import_names_its_source_file_from_the_map() {
        let owners = Owners { app: PathBuf::from("/app"), packages: Vec::new(), app_client_only: Vec::new() };
        let code = "import \"./chunk-a.js\";\nimport \"other\";\n";
        let (allowed, entries) = (BTreeSet::from(["./chunk-a.js".to_string()]), BTreeSet::new());
        let rules = OutputRules { allowed: &allowed, entries: &entries, module: "notes.js", label: "notes" };
        let at = code.find("import \"other\"").and_then(|at| u32::try_from(at).ok()).unwrap();
        let locate = |offset: u32| (offset == at).then(|| "packages/notes/server/index.ts".to_string());
        let error = output_imports(&owners, &[], &Seen::default(), code, &rules, &locate).unwrap_err();
        assert!(
            matches!(&error, BuildError::ServerExternalImport { chain, .. } if chain == &["packages/notes/server/index.ts"]),
            "{error}"
        );
    }

    /// A chunk may import no instance: its allowed set has the chunks only.
    #[test]
    fn a_chunk_may_import_no_instance() {
        let run = |code: &str| scan_module("notes_abc.js", &["./chunk-a.js"], code);
        run("import \"./chunk-a.js\";\n").unwrap();
        let error = run("import \"ferrobase:server/notes\";\n").unwrap_err();
        assert!(matches!(&error, BuildError::ServerExternalImport { import, .. } if import == "ferrobase:server/notes"), "{error}");
    }
}
