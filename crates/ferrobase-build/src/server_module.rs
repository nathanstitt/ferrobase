//! The server module of an app (spec 5.1 to 5.3): `<app>/server/index.ts` bundled by Rolldown into one ES module
//! and its source map, in memory. The import of `ferrobase:server` stays in the module: the runtime supplies it.
use std::{
    borrow::Cow,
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
    Bundler, BundlerOptions, BundlerTransformOptions, InputItem, OutputFormat, Platform, RawMinifyOptions, ResolveOptions, SourceMapType,
    plugin::{
        __inner::Pluginable, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn,
        HookUsage, Plugin, PluginContext, PluginContextResolveOptions, PluginHookMeta, PluginOrder, SharedLoadPluginContext,
    },
};
use rolldown_common::{Output, ResolvedExternal, TsConfig};
use rolldown_error::BuildDiagnostic;
use tracing::Instrument;

use crate::{
    diagnostic::Diagnostic,
    error::{BuildError, io},
    resolve::Tsconfig,
    schema_bundle::Reads,
    server_npm::{NODE_BUILTINS, Package, is_node_builtin, package_root},
    sources::{Refusal, check_app_read, check_read, check_script, display, linked_package_label, node_package_root, path_from},
    web::{SERVER_MODULE, is_script, map_path_transform, split_query},
};

/// The server bundle of an app: one ES module and its source map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerModule {
    /// The module text. It keeps `import … from "ferrobase:server"`.
    pub code: String,
    /// The source map (version 3, no `sourcesContent`); paths are relative to the app.
    pub map: String,
    /// `server_install_script` and other warnings.
    pub warnings: Vec<Diagnostic>,
}

/// The module of the field references that `ferrobase types` writes (spec 6.10), relative to the app.
pub(crate) const FIELDS_MODULE: &str = "server/ferrobase-fields.ts";

/// What the server module build checks besides the app's files.
#[derive(Debug, Clone, Copy, Default)]
pub struct ServerModuleInputs<'a> {
    /// The text that `server/ferrobase-fields.ts` must have: the text that `ferrobase types` writes for the schemas of
    /// the app. When server code imports the module and the file is absent or has another text, the build fails with
    /// `server_fields_stale`. `None`: no check (a test of the build alone, which has no schemas).
    pub fields_module: Option<&'a str>,
    /// The `--app` text of the command as the user gave it, for the message of `server_fields_stale` (the build itself
    /// works on the canonical path, which is not what the user typed).
    pub app_argument: &'a str,
}

/// The server code of an app, by canonical path, for the guard of the web and native builds: each file under the
/// canonical `<app>/server/` (spec 5.1). The path is the real directory, wherever it is, so a file is server code by
/// this directory, not by where its import points.
#[derive(Debug, Clone, Default)]
pub(crate) struct ServerCode {
    /// The canonical `<app>/server/`; `None` when the app has none.
    root: Option<PathBuf>,
}

impl ServerCode {
    pub(crate) fn load(app: &Path) -> Self {
        let dir = app.join("server");
        Self { root: if dir.is_dir() { dir.canonicalize().ok() } else { None } }
    }

    /// Whether `canonical` (a canonical path) is a file under `<app>/server/`. The canonical path has the case on disk,
    /// so an import with other letter case is judged by the real file.
    pub(crate) fn contains(&self, canonical: &Path) -> bool {
        self.root.as_ref().is_some_and(|root| canonical.starts_with(root))
    }
}

/// The entry of an app with no `server/index.ts`: an empty module.
const EMPTY_ENTRY: &str = "virtual:ferrobase-server-empty";
const EMPTY_ENTRY_RESOLVED: &str = "\0virtual:ferrobase-server-empty";
/// The entry of an app with data steps of migrations: it imports `server/index.ts` (when it exists), then each data step
/// file in package and file order, and registers each step with the hidden function of `ferrobase:server`.
const GENERATED_ENTRY: &str = "virtual:ferrobase-server-entry";
const GENERATED_ENTRY_RESOLVED: &str = "\0virtual:ferrobase-server-entry";
/// The end of the name of a data step file, and the directory of the migrations of a package.
const DATA_STEP_SUFFIX: &str = ".data.ts";
const MIGRATIONS_DIR: &str = "migrations";
/// The source map of the module of the empty entry: version 3, with no source.
const EMPTY_MAP: &str = r#"{"version":3,"sources":[],"names":[],"mappings":""}"#;

/// The directory that Rolldown names the output in, relative to the app. `generate` writes no file, so it never
/// exists; the map's sources are made relative to the app from it (`crate::web::map_path_transform`).
const OUTPUT_DIR: &str = ".ferrobase-server";

/// The Rolldown warnings that are errors of the server bundle, in app code and in `node_modules` alike.
const FATAL_WARNINGS: [&str; 2] = ["UNRESOLVED_IMPORT", "MISSING_EXPORT"];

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
    /// The imports that Rolldown itself makes external (a URL): `(importer id, import as written)`.
    externals: Vec<(String, String)>,
    /// A module imports `server/ferrobase-fields.ts` (a value import: `import type` is removed before the resolve).
    fields_imported: bool,
}

#[derive(Debug)]
struct ServerModulePlugin {
    app: PathBuf,
    /// The app's own tsconfig, for the read rule of a `paths` alias.
    tsconfig: Option<Tsconfig>,
    /// The canonical schema modules: `packages/<package>/schema.ts` and the file of `@ferrobase/client/schema`.
    schema_files: BTreeSet<PathBuf>,
    seen: Arc<Mutex<Seen>>,
    /// What the bundle read (`schema_bundle::read_files`), for the watch of the dev session.
    reads: Arc<Reads>,
    /// The text of the generated entry, when the app has data steps.
    generated: Option<String>,
}

/// The names that a relative import of the field module can end in: the file with no extension, or with the extension
/// of the source or of its output (`tsc` maps `.js` to `.ts`).
const FIELDS_IMPORT_NAMES: [&str; 3] = ["ferrobase-fields", "ferrobase-fields.ts", "ferrobase-fields.js"];

/// True when the relative import `specifier` of the file `importer` names `<app>/server/ferrobase-fields.ts`, also when
/// the file does not exist. The path is joined as text, with `.` and `..` removed, so a missing file is found too.
fn names_fields_module(app: &Path, importer: &Path, specifier: &str) -> bool {
    if !(specifier.starts_with("./") || specifier.starts_with("../")) {
        return false;
    }
    let Some(dir) = importer.parent() else { return false };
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
    let server = app.join("server");
    path.parent() == Some(server.as_path()) && path.file_name().is_some_and(|name| FIELDS_IMPORT_NAMES.iter().any(|n| name == *n))
}

impl ServerModulePlugin {
    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn external(id: &str) -> HookResolveIdReturn {
        Ok(Some(HookResolveIdOutput { id: id.into(), external: Some(ResolvedExternal::Bool(true)), ..Default::default() }))
    }

    fn refuse(&self, importer: &str, specifier: &str, refusal: Refusal) -> anyhow::Error {
        let import = if Path::new(specifier).is_absolute() { path_from(&self.app, Path::new(specifier)) } else { specifier.to_string() };
        let importer = module_name(&self.app, Path::new(importer));
        let key = format!("{importer}\0{specifier}");
        let error = BuildError::FileRefused { importer, import, path: refusal.path, reason: refusal.reason };
        let message = error.to_string();
        self.seen().refused.push((key, error));
        anyhow::anyhow!(message)
    }
}

impl Plugin for ServerModulePlugin {
    fn name(&self) -> Cow<'static, str> {
        "ferrobase:server-module".into()
    }

    /// `ferrobase:server` and the Node built-ins are external; each other import resolves as Rolldown resolves it,
    /// and the plugin records it: the graph for the import chains, a `.node` file, a schema module. The read rule
    /// of `crate::sources` applies to each resolved file.
    ///
    /// No import skips the checks because a module id starts with `\0`. The virtual modules of this build:
    /// - `\0virtual:ferrobase-server-empty`: this plugin's empty entry; it imports nothing.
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
        if specifier == EMPTY_ENTRY {
            return Ok(Some(HookResolveIdOutput::from_id(EMPTY_ENTRY_RESOLVED)));
        }
        if specifier == GENERATED_ENTRY {
            return Ok(Some(HookResolveIdOutput::from_id(GENERATED_ENTRY_RESOLVED)));
        }
        if specifier == SERVER_MODULE {
            return Self::external(SERVER_MODULE);
        }
        let Some(importer) = args.importer else { return Ok(None) };
        if importer == GENERATED_ENTRY_RESOLVED {
            // The imports of the generated entry are the canonical paths of files that the build has checked already
            // (`check_app_read`): `server/index.ts` and the data steps.
            self.seen().edges.entry(importer.to_string()).or_default().insert(specifier.to_string());
            return Ok(Some(HookResolveIdOutput::from_id(specifier)));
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
        if names_fields_module(&self.app, Path::new(split_query(importer).0), split_query(specifier).0) {
            self.seen().fields_imported = true;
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
                self.reads.missing_import(Some(importer), specifier, resolver.options());
                return Ok(None);
            }
        };
        let id = resolved.id.to_string();
        if resolved.external.is_external() {
            // A URL: Rolldown keeps it as an import of the output. The runtime loads no module but `ferrobase:server`.
            self.seen().externals.push((importer.to_string(), specifier.to_string()));
            return Self::external(specifier);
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
        let checked = if is_script(&id) {
            let by_alias = self.tsconfig.as_ref().is_some_and(|t| t.has_alias(specifier));
            check_script(&self.app, Path::new(importer_file), split_query(specifier).0, by_alias, Path::new(file))
        } else {
            check_read(&self.app, Path::new(importer_file), split_query(specifier).0, Path::new(file))
        };
        let canonical = checked.map_err(|refusal| self.refuse(importer, specifier, refusal))?;
        let mut seen = self.seen();
        // By a tsconfig alias too: the resolved file is the module.
        if canonical == self.app.join(FIELDS_MODULE) {
            seen.fields_imported = true;
        }
        if self.schema_files.contains(&canonical) {
            seen.schema_imports.push((module_name(&self.app, Path::new(importer_file)), specifier.to_string()));
        }
        seen.edges.entry(importer.to_string()).or_default().insert(id);
        Ok(None)
    }

    async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
        if args.id == GENERATED_ENTRY_RESOLVED
            && let Some(code) = &self.generated
        {
            return Ok(Some(HookLoadOutput { code: code.clone().into(), ..Default::default() }));
        }
        if args.id != EMPTY_ENTRY_RESOLVED {
            self.reads.load(args.id);
            return Ok(None);
        }
        Ok(Some(HookLoadOutput { code: "export {}\n".into(), ..Default::default() }))
    }

    /// Before Rolldown's data URL plugin, so that a `data:` import reaches this hook (see `resolve_id`).
    fn resolve_id_meta(&self) -> Option<PluginHookMeta> {
        Some(PluginHookMeta { order: Some(PluginOrder::Pre) })
    }

    fn register_hook_usage(&self) -> HookUsage {
        HookUsage::ResolveId | HookUsage::Load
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
        let target = serde_json::from_str::<serde_json::Value>(&text)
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
}

/// The data steps of the app, in package and file order, each read and checked for its shape.
fn data_steps(app: &Path) -> Result<Vec<DataStepFile>, BuildError> {
    let mut steps = Vec::new();
    for (package, dir) in crate::schema_bundle::package_dirs(app)? {
        let migrations = dir.join(MIGRATIONS_DIR);
        if !migrations.is_dir() {
            continue;
        }
        let mut names: Vec<String> = std::fs::read_dir(&migrations)
            .map_err(io("read", &migrations))?
            .filter_map(|entry| entry.ok().map(|entry| entry.file_name().to_string_lossy().into_owned()))
            .filter(|name| name.ends_with(DATA_STEP_SUFFIX))
            .collect();
        names.sort();
        for name in names {
            let file = migrations.join(&name);
            let shown = display(app, &file);
            let stem = name.strip_suffix(DATA_STEP_SUFFIX).unwrap_or(&name);
            // The rule of `PackageMigrations::from_dir`, so that a misnamed step fails the build and not the start.
            if !is_migration_stem(stem) {
                return Err(BuildError::MigrationStepShape {
                    file: shown,
                    reason: "the name is not NNNN_<name>.data.ts (four digits, then a name of a-z, 0-9 and _)".to_string(),
                });
            }
            let path = check_app_read(app, &file).map_err(|refusal| BuildError::FileRefused {
                importer: shown.clone(),
                import: shown.clone(),
                path: refusal.path,
                reason: refusal.reason,
            })?;
            let text = std::fs::read_to_string(&path).map_err(io("read", &path))?;
            check_step_shape(&shown, &text)?;
            steps.push(DataStepFile { key: format!("{package}/{stem}"), path });
        }
    }
    Ok(steps)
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

/// The text of the generated entry: `server/index.ts` first, so that its registrations come first, then each data step,
/// then the registration of each step with the hidden function of `ferrobase:server`.
fn generated_entry(index: Option<&str>, steps: &[DataStepFile]) -> String {
    let quoted = |text: &str| serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string());
    let mut code = String::new();
    if let Some(index) = index {
        code.push_str(&format!("import {};\n", quoted(index)));
    }
    for (number, step) in steps.iter().enumerate() {
        code.push_str(&format!("import * as step{number} from {};\n", quoted(&step.path.to_string_lossy())));
    }
    code.push_str(&format!("import {{ __registerMigrationStep }} from {};\n", quoted(SERVER_MODULE)));
    for (number, step) in steps.iter().enumerate() {
        code.push_str(&format!("__registerMigrationStep({}, step{number}.default?.up, step{number}.default?.down);\n", quoted(&step.key)));
    }
    code
}

/// What the default export of a data step is, as far as the text tells.
enum Export<'a> {
    /// An object with this `up` property (`None`: no `up`, and no spread that could bring one).
    Object(Option<&'a Expression<'a>>),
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
            for property in &object.properties {
                match property {
                    ObjectPropertyKind::SpreadProperty(_) => return Export::Unknown,
                    ObjectPropertyKind::ObjectProperty(property) => {
                        let named = match &property.key {
                            PropertyKey::StaticIdentifier(name) => Some(name.name.as_str()),
                            PropertyKey::StringLiteral(text) => text.value.as_str(),
                            _ => None,
                        };
                        if named == Some("up") {
                            up = Some(&property.value);
                        }
                    }
                }
            }
            Export::Object(up)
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
fn check_step_shape(name: &str, text: &str) -> Result<(), BuildError> {
    use oxc::ast::ast::{BindingPattern, ExportDefaultDeclarationKind, Statement};
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, text, SourceType::ts()).parse();
    if !parsed.diagnostics.is_empty() {
        return Ok(());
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
            None => return Ok(()),
        },
    };
    match export_of(expression, &consts, 0) {
        Export::Object(Some(up)) if is_no_function(up) => Err(shape("the `up` of the default export is not a function")),
        Export::Object(None) => Err(shape("the default export has no function `up`")),
        Export::NotAnObject(reason) => Err(shape(reason)),
        Export::Object(Some(_)) | Export::Unknown => Ok(()),
    }
}

/// The first import chain from the entry to a module for which `found` is true: a walk of the graph in breadth
/// order, each importer's imports in the order of their names, so the chain is one of the shortest and does not
/// depend on the order in which Rolldown resolved the imports. Each file as an error names it.
fn import_chain(app: &Path, edges: &BTreeMap<String, BTreeSet<String>>, entry: &str, found: impl Fn(&str) -> bool) -> Vec<String> {
    let mut parent: BTreeMap<&str, &str> = BTreeMap::new();
    let mut queue = VecDeque::from([entry]);
    let mut visited = BTreeSet::from([entry]);
    while let Some(id) = queue.pop_front() {
        if found(id) {
            let mut chain = vec![id];
            let mut at = id;
            while let Some(up) = parent.get(at) {
                chain.push(up);
                at = up;
            }
            // The generated entry is no file of the app: a chain starts at the first file that it imports.
            return chain
                .into_iter()
                .rev()
                .filter(|id| *id != GENERATED_ENTRY_RESOLVED)
                .map(|id| module_name(app, Path::new(id)))
                .collect();
        }
        let mut next: Vec<&str> = edges.get(id).map(|set| set.iter().map(String::as_str).collect()).unwrap_or_default();
        next.sort_by_cached_key(|id| module_name(app, Path::new(id)));
        for child in next {
            if visited.insert(child) {
                parent.insert(child, id);
                queue.push_back(child);
            }
        }
    }
    Vec::new()
}

/// The error of Rolldown's diagnostics, each with its own code (`unresolved_import`, `missing_export`, ...) and its
/// place relative to the app.
fn bundle_error<D: std::borrow::Borrow<BuildDiagnostic>>(diagnostics: &[D], app: &Path) -> BuildError {
    BuildError::ServerBundle(diagnostics.iter().map(|d| Diagnostic::from_rolldown(d.borrow(), app)).collect())
}

/// Bundles `<app>/server/index.ts`. An app with no such file gives the bundle of an empty entry.
///
/// The module is one ES module with no code splitting and no minify; the import of `ferrobase:server` stays in it.
/// TypeScript types are removed (`import type` only: an unused value import stays, so a wrong path in it is an
/// error). Bare imports resolve from `<app>/node_modules` with the conditions `import` and `default` and the main
/// fields `module` and `main`; `process.env.NODE_ENV` is `"production"`. The source map has no `sourcesContent`,
/// and its sources are relative to the app. The function writes no file, and the same app gives the same bytes
/// wherever it is.
///
/// # Errors
///
/// - `BuildError::AppDir`: the app directory cannot be read.
/// - `BuildError::FileRefused`: an import that the read rule of `crate::sources` refuses.
/// - `BuildError::ServerImportsSchema`: a module imports a value from a schema module.
/// - `BuildError::ServerBundle`: a Rolldown error, an unresolved import or a missing export (in app code and in
///   `node_modules`).
/// - `BuildError::ServerNativeAddon`: a package of the bundle has a native addon (the five checks of spec 5.3).
/// - `BuildError::ServerNodeBuiltin`: bundled code imports a Node built-in.
/// - `BuildError::ServerExternalImport`: the module would import a module other than `ferrobase:server` (a URL), or
///   code imports a `data:` URL.
/// - `BuildError::ServerRequire`: a call of `require` stays in the module outside a `try` block.
/// - `BuildError::ServerBundle`: also an import by a virtual module that the build does not know.
///
/// The warning `server_optional_require`: a call of `require` stays in the module inside a `try` block.
///
/// Only bundled code counts for the built-in, addon-import and external-import rules: a module that tree-shaking
/// drops does not.
///
/// This form does not check `server/ferrobase-fields.ts`: see [`build_server_module_with`].
pub async fn build_server_module(app: &Path) -> Result<ServerModule, BuildError> {
    build_server_module_with(app, ServerModuleInputs::default()).await
}

/// As [`build_server_module`], with the checks of `inputs`.
///
/// # Errors
///
/// Those of [`build_server_module`], and `BuildError::ServerFieldsStale` when `inputs.fields_module` is set, a module
/// imports `server/ferrobase-fields.ts` (by a relative path, also of a file that does not exist, or by a tsconfig
/// alias), and the file is absent or is not the text (each CRLF of the file counts as LF). A module that only names the file in an `import
/// type` does not import it. This check comes before the errors of Rolldown, so an absent module is this error and
/// not an unresolved import.
pub async fn build_server_module_with(app: &Path, inputs: ServerModuleInputs<'_>) -> Result<ServerModule, BuildError> {
    build_server_module_with_files(app, inputs).await.0
}

/// As [`build_server_module_with`], and each file that the build read (canonical, sorted; no virtual module; see
/// `schema_bundle::read_files`), with `server/index.ts` also when it does not exist. The list is there also when the
/// build failed: the dev session watches the files of a failed build, so that their fix builds it again.
pub async fn build_server_module_with_files(
    app: &Path,
    inputs: ServerModuleInputs<'_>,
) -> (Result<ServerModule, BuildError>, Vec<PathBuf>) {
    let span =
        tracing::info_span!("server_module", app = %app.display(), duration_ms = tracing::field::Empty, warnings = tracing::field::Empty);
    let started = std::time::Instant::now();
    let app = match app.canonicalize() {
        Ok(app) => app,
        Err(source) => return (Err(BuildError::AppDir { path: app.to_path_buf(), source }), Vec::new()),
    };
    let reads = Arc::new(Reads::default());
    let mut watched = Vec::new();
    let result = build_in_span(&app, inputs, &reads, &mut watched).instrument(span.clone()).await;
    span.record("duration_ms", u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    if let Ok(module) = &result {
        span.record("warnings", module.warnings.len());
    }
    let mut files = crate::schema_bundle::read_files(&app, &reads, &watched);
    let index = app.join("server/index.ts");
    if !files.contains(&index) {
        files.push(index);
        files.sort();
    }
    (result, files)
}

/// The check of `server/ferrobase-fields.ts` against the text that it must have (CRLF counts as LF:
/// `crate::text::same_generated_text`). `app_argument` is the `--app` text for the message.
fn check_fields_module(app: &Path, expected: &str, app_argument: &str) -> Result<(), BuildError> {
    let path = app.join(FIELDS_MODULE);
    let stale = |reason| BuildError::ServerFieldsStale { reason, app: app_argument.to_string() };
    match std::fs::read(&path) {
        Ok(bytes) if crate::text::same_generated_text(&bytes, expected) => Ok(()),
        Ok(_) => Err(stale("differs")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(stale("absent")),
        Err(error) => Err(io("read", FIELDS_MODULE)(error)),
    }
}

/// The build of `build_server_module_with_files` for the canonical `app`. The plugin records what it read in `reads`,
/// and `watched` gets the files that Rolldown watches for the build, also when it fails.
async fn build_in_span(
    app: &Path,
    inputs: ServerModuleInputs<'_>,
    reads: &Arc<Reads>,
    watched: &mut Vec<String>,
) -> Result<ServerModule, BuildError> {
    let index = app.join("server/index.ts");
    let index_entry = if index.is_file() {
        let canonical = check_app_read(app, &index).map_err(|refusal| BuildError::FileRefused {
            importer: "server/index.ts".into(),
            import: "server/index.ts".into(),
            path: refusal.path,
            reason: refusal.reason,
        })?;
        Some(canonical.to_string_lossy().into_owned())
    } else {
        None
    };
    let steps = data_steps(app)?;
    // With data steps the entry is generated; its imports are the roots of the import chains.
    let generated = (!steps.is_empty()).then(|| generated_entry(index_entry.as_deref(), &steps));
    let entry = match (&generated, index_entry) {
        (Some(_), _) => GENERATED_ENTRY.to_string(),
        (None, Some(index)) => index,
        (None, None) => EMPTY_ENTRY.to_string(),
    };
    let root = if generated.is_some() { GENERATED_ENTRY_RESOLVED.to_string() } else { entry.clone() };
    let seen = Arc::new(Mutex::new(Seen::default()));
    let tsconfig = Tsconfig::load(app)?;
    let tsconfig_option = tsconfig.as_ref().map_or(TsConfig::Auto(false), |t| TsConfig::Manual(t.file().to_path_buf()));
    let plugin = ServerModulePlugin {
        app: app.to_path_buf(),
        tsconfig,
        schema_files: schema_files(app)?,
        seen: seen.clone(),
        reads: reads.clone(),
        generated,
    };
    let options = BundlerOptions {
        // Only the app's own tsconfig (as in the web build): none above the app, so that the bytes do not depend on
        // the directories around the app. Its `paths` apply to server code, as `tsc` reads them (spec 5.2).
        tsconfig: Some(tsconfig_option),
        input: Some(vec![InputItem { name: Some("index".into()), import: entry.clone() }]),
        cwd: Some(app.to_path_buf()),
        dir: Some(app.join(OUTPUT_DIR).display().to_string()),
        platform: Some(Platform::Neutral),
        format: Some(OutputFormat::Esm),
        code_splitting: Some(rolldown::CodeSplittingMode::Bool(false)),
        minify: Some(RawMinifyOptions::Bool(false)),
        sourcemap: Some(SourceMapType::Hidden),
        sourcemap_exclude_sources: Some(true),
        sourcemap_path_transform: Some(map_path_transform(app)),
        // No `// <path>` line at the start of each module: Rolldown writes the path relative to the app, which for a
        // package that the app links from outside it depends on where the app is. The map names each source.
        experimental: Some(rolldown_common::ExperimentalOptions {
            attach_debug_info: Some(rolldown_common::AttachDebugInfo::None),
            ..Default::default()
        }),
        define: Some([("process.env.NODE_ENV".to_string(), "\"production\"".to_string())].into_iter().collect()),
        resolve: Some(ResolveOptions {
            extensions: Some([".ts", ".tsx", ".mjs", ".js", ".json"].map(String::from).to_vec()),
            condition_names: Some(["import", "default"].map(String::from).to_vec()),
            main_fields: Some(["module", "main"].map(String::from).to_vec()),
            ..Default::default()
        }),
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

    seen.refused.sort_by(|a, b| a.0.cmp(&b.0));
    if let Some((_, error)) = std::mem::take(&mut seen.refused).into_iter().next() {
        return Err(error);
    }
    seen.schema_imports.sort();
    if let Some((importer, import)) = std::mem::take(&mut seen.schema_imports).into_iter().next() {
        return Err(BuildError::ServerImportsSchema { importer, import });
    }
    if let Some(expected) = inputs.fields_module
        && seen.fields_imported
    {
        check_fields_module(app, expected, inputs.app_argument)?;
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
    let [chunk] = chunks.as_slice() else {
        return Err(BuildError::ServerBundle(vec![Diagnostic::new(
            "server_bundle_failed",
            format!("the server bundle must be one module; Rolldown made {} chunks", chunks.len()),
        )]));
    };

    // Only the code in the bundle counts: an import of a module that tree-shaking dropped is no import of the module.
    let bundled: BTreeSet<String> = chunk.module_ids.iter().map(ToString::to_string).collect();
    seen.builtins.retain(|(importer, _)| bundled.contains(importer));
    seen.addon_imports.retain(|importer| bundled.contains(importer));
    seen.externals.retain(|(importer, _)| bundled.contains(importer));
    let warnings = npm_checks(app, &root, &seen, &bundled)?;
    let (fatal, other): (Vec<_>, Vec<_>) = output.warnings.iter().partition(|w| FATAL_WARNINGS.contains(&w.kind().to_string().as_str()));
    if !fatal.is_empty() {
        return Err(bundle_error(&fatal, app));
    }
    let require_warnings = output_imports(app, &root, &seen, &chunk.code, &source_locator(&chunk.code, chunk.map.as_ref()))?;
    let map = match &chunk.map {
        Some(map) => map.to_json_string(),
        // Rolldown makes no map for a module with no mapped source; the empty entry still gets its map (spec 5.4).
        None if entry == EMPTY_ENTRY => EMPTY_MAP.to_string(),
        None => {
            return Err(BuildError::ServerBundle(vec![Diagnostic::new(
                "server_bundle_failed",
                "Rolldown made no source map for the server bundle",
            )]));
        }
    };
    let mut all: Vec<Diagnostic> = other.iter().map(|w| Diagnostic::from_rolldown(w, app)).collect();
    all.extend(warnings);
    all.extend(require_warnings);
    Ok(ServerModule { code: chunk.code.clone(), map, warnings: all })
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
    specifiers: Vec<Option<String>>,
    requires: Vec<RequireCall>,
    /// The number of `try` blocks of the current function around the visited node.
    tries: u32,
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
        self.specifiers.push(it.source.value.as_str().map(String::from));
    }

    fn visit_export_all_declaration(&mut self, it: &ExportAllDeclaration<'a>) {
        self.specifiers.push(it.source.value.as_str().map(String::from));
    }

    fn visit_export_from_declaration(&mut self, it: &ExportFromDeclaration<'a>) {
        self.specifiers.push(it.source.value.as_str().map(String::from));
    }

    fn visit_import_expression(&mut self, it: &ImportExpression<'a>) {
        let specifier = match &it.source {
            Expression::StringLiteral(literal) => literal.value.as_str().map(String::from),
            _ => None,
        };
        self.specifiers.push(specifier);
        walk::walk_import_expression(self, it);
    }
}

/// The rules of the output module:
/// - An import that Rolldown made external (a URL, a `data:` URL) fails with its import chain.
/// - The scan of the module text: the specifier of each import and export declaration and each `import()` must be
///   `ferrobase:server`, the one module that the runtime gives.
/// - Each call of `require` or `__require` that stays in the text: the runtime has no `require`, so the call
///   always throws. Outside a `try` block of its function it fails the build (`server_require`); inside one (an
///   optional dependency) it is the warning `server_optional_require`, which this returns.
///
/// The scan does not find a `require` that the code reads in another way (`const r = require; r(x)`, or
/// `globalThis.require`): that also throws at run time, with no build error. `locate` gives the source file of a
/// byte offset of `code`, from the source map.
fn output_imports(
    app: &Path,
    entry: &str,
    seen: &Seen,
    code: &str,
    locate: &dyn Fn(u32) -> Option<String>,
) -> Result<Vec<Diagnostic>, BuildError> {
    let mut externals: Vec<(String, &str, &str)> = seen
        .externals
        .iter()
        .map(|(importer, import)| (module_name(app, Path::new(importer)), importer.as_str(), import.as_str()))
        .collect();
    externals.sort_unstable();
    if let Some((_, importer, import)) = externals.first() {
        let chain = import_chain(app, &seen.edges, entry, |id| id == *importer);
        return Err(BuildError::ServerExternalImport { import: (*import).to_string(), chain });
    }
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, code, SourceType::mjs()).parse();
    if let Some(error) = parsed.diagnostics.first() {
        return Err(BuildError::ServerBundle(vec![Diagnostic::new(
            "server_bundle_failed",
            format!("the server module that Rolldown made does not parse: {error}"),
        )]));
    }
    let mut scan = ImportScan::default();
    scan.visit_program(&parsed.program);
    if let Some(specifier) = scan.specifiers.into_iter().find(|specifier| specifier.as_deref() != Some(SERVER_MODULE)) {
        return Err(BuildError::ServerExternalImport {
            import: specifier.unwrap_or_else(|| "import() of a computed value".to_string()),
            chain: Vec::new(),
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
            let chain = match &file {
                Some(file) => {
                    let found = import_chain(app, &seen.edges, entry, |id| module_name(app, Path::new(id)) == *file);
                    if found.is_empty() { vec![file.clone()] } else { found }
                }
                None => Vec::new(),
            };
            return Err(BuildError::ServerRequire { call: import, chain });
        }
        let package = file.as_deref().map_or_else(|| "app".to_string(), package_of_source);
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

/// The npm package of a source name of the map (`node_modules/<name>/…` or `node_modules/@scope/<name>/…`, the last
/// `node_modules` part); `app` for a file of the app.
fn package_of_source(source: &str) -> String {
    let Some((_, rest)) = source.rsplit_once("node_modules/") else { return "app".to_string() };
    let mut parts = rest.split('/');
    match (parts.next(), parts.next()) {
        (Some(scope), Some(name)) if scope.starts_with('@') => format!("{scope}/{name}"),
        (Some(name), _) => name.to_string(),
        _ => "app".to_string(),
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
fn npm_checks(app: &Path, entry: &str, seen: &Seen, bundled: &BTreeSet<String>) -> Result<Vec<Diagnostic>, BuildError> {
    let root_of = |id: &str| package_root(app, Path::new(split_query(id).0));
    let roots: BTreeSet<PathBuf> = bundled.iter().filter(|id| !id.starts_with('\0')).filter_map(|id| root_of(id)).collect();
    let mut packages = roots.iter().map(|root| Package::read(root)).collect::<Result<Vec<_>, _>>()?;
    packages.sort_by_cached_key(|p| (p.name.clone(), p.manifest_name(app)));

    // App code that imports a `.node` file: the addon is the app's own.
    if let Some(importer) = seen.addon_imports.iter().find(|id| root_of(id).is_none()) {
        let chain = import_chain(app, &seen.edges, entry, |id| id == importer);
        return Err(BuildError::ServerNativeAddon { package: "app".into(), check: "import", chain });
    }
    let mut warnings = Vec::new();
    for package in &packages {
        let imports_addon = seen.addon_imports.iter().any(|id| root_of(id).as_ref() == Some(&package.root));
        if let Some(check) = package.native_addon(imports_addon)? {
            let chain = import_chain(app, &seen.edges, entry, |id| root_of(id).as_ref() == Some(&package.root));
            return Err(BuildError::ServerNativeAddon { package: package.name.clone(), check, chain });
        }
        warnings.extend(package.install_script_warnings(app));
    }

    let mut builtins: Vec<(String, &str, &str)> = seen
        .builtins
        .iter()
        .map(|(importer, module)| (module_name(app, Path::new(importer)), importer.as_str(), module.as_str()))
        .collect();
    builtins.sort_unstable();
    if let Some((_, importer, module)) = builtins.first() {
        let package = root_of(importer).and_then(|root| packages.iter().find(|p| p.root == root)).map(|p| p.name.clone());
        let chain = import_chain(app, &seen.edges, entry, |id| id == *importer);
        return Err(BuildError::ServerNodeBuiltin { module: (*module).to_string(), package, chain });
    }
    Ok(warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(code: &str) -> Result<(), BuildError> {
        output_imports(Path::new("/app"), "/app/server/index.ts", &Seen::default(), code, &|_| None).map(|_| ())
    }

    /// The scan of the output finds each form of an import, also one that no resolve hook saw.
    #[test]
    fn the_output_may_import_only_ferrobase_server() {
        scan("import { db } from \"ferrobase:server\";\nexport * from \"ferrobase:server\";\nexport { x } from \"ferrobase:server\";\nconst m = () => import(\"ferrobase:server\");\n").unwrap();
        for (code, expected) in [
            ("import \"other\";\n", "other"),
            ("import x from \"ferrobase:server\";\nimport y from \"node:fs\";\n", "node:fs"),
            ("export * from \"https://cdn.example/a.js\";\n", "https://cdn.example/a.js"),
            ("export { a } from \"./a.js\";\n", "./a.js"),
            ("const m = () => import(\"//cdn.example/b.js\");\n", "//cdn.example/b.js"),
            ("const m = (name) => import(name);\n", "import() of a computed value"),
        ] {
            let error = scan(code).unwrap_err();
            assert!(
                matches!(&error, BuildError::ServerExternalImport { import, chain } if import == expected && chain.is_empty()),
                "{code}: {error}"
            );
        }
    }
}
