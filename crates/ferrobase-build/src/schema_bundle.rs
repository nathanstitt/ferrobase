//! The bundle of one package's `schema.ts`: one script whose value is the compiled schema, for the
//! pure context of `ferrobase_js::evaluate_pure`.
use std::{
    borrow::Cow,
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use rolldown::{
    Bundler, BundlerOptions, BundlerTransformOptions, InputItem, OutputFormat, Platform, ResolveOptions,
    plugin::{
        __inner::Pluginable, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn,
        HookUsage, Plugin, PluginContext, PluginContextResolveOptions, SharedLoadPluginContext,
    },
};
use rolldown_error::BuildDiagnostic;
use tracing::Instrument;

use crate::error::{BuildError, io};
use crate::web::describe;

const ENTRY: &str = "virtual:ferrobase-schema";
const ENTRY_RESOLVED: &str = "\0virtual:ferrobase-schema";
/// The one package import that a schema may use.
const BUILDER: &str = "@ferrobase/client/schema";
const ONLY: &str = "a schema may import only the schema builder (@ferrobase/client/schema) and files of its own package";

/// A path relative to the app, with `/`, as errors name files.
fn relative(app: &Path, file: &Path) -> String {
    file.strip_prefix(app).unwrap_or(file).to_string_lossy().replace('\\', "/")
}

fn json_string(text: &str) -> String {
    serde_json::to_string(text).expect("a string always serializes")
}

/// The entry: it checks that the default export of `schema.ts` was made by `defineSchema`, and its
/// own default export, the compiled schema, is the value of the script. Paths enter the code as JSON
/// string literals.
fn entry_code(file: &Path, name: &str) -> String {
    let message = json_string(&format!("{name}: the default export must be the result of defineSchema(...) from {BUILDER}"));
    format!(
        "import schema from {}\nimport {{ isSchema }} from {}\nif (!isSchema(schema)) {{\n    throw new Error({message})\n}}\nexport default schema.compiled\n",
        json_string(&file.display().to_string()),
        json_string(BUILDER),
    )
}

#[derive(Debug)]
struct SchemaPlugin {
    app: PathBuf,
    /// The package directory; a file in it may import only files in it and the builder.
    package: PathBuf,
    /// `schema.ts`.
    file: PathBuf,
    /// The file that the builder is resolved from, through the `node_modules` of its directories:
    /// `schema.ts` itself, or a file in another directory for a schema outside an app.
    resolve_from: PathBuf,
    entry_code: String,
    /// The directory of the resolved builder; the builder's own relative imports stay in it.
    builder_dir: Mutex<Option<PathBuf>>,
    /// The imports that were refused, one line each: reported instead of Rolldown's plugin errors.
    refused: Arc<Mutex<Vec<String>>>,
    /// The id of each module that the bundle loaded (`read_files`).
    loaded: Arc<Mutex<BTreeSet<String>>>,
}

/// The files that a bundle read, canonical, sorted, each once; also when the bundle failed (a fix of a file that a
/// failed bundle read must build it again):
/// - the module ids that the `load` hook saw (`loaded`). Every module that a bundle loads is in it, also one that the
///   bundle then leaves out because nothing of it is used: a change of it can give it a side effect;
/// - the files that Rolldown watches for the bundle (`watched`, `Bundler::watch_files`): each module read from disk,
///   and the tsconfig that governs it (its `paths` resolve imports);
/// - for each of those files, the nearest `package.json` of its directories, up to the app root (its `imports` map
///   resolves `#name` imports).
///
/// A virtual module (`\0…`) is no file; an id with a query (`a.txt?raw`) names the file before the query.
pub(crate) fn read_files(app: &Path, loaded: &Mutex<BTreeSet<String>>, watched: &[String]) -> Vec<PathBuf> {
    let loaded = loaded.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut files: BTreeSet<PathBuf> = loaded.iter().chain(watched).filter_map(|id| file_of_id(id)).collect();
    let scopes: Vec<PathBuf> = files.iter().filter_map(|file| nearest_package_json(app, file)).collect();
    files.extend(scopes);
    files.into_iter().collect()
}

/// The file of a module id, canonical, when it is one.
fn file_of_id(id: &str) -> Option<PathBuf> {
    if id.starts_with('\0') || !Path::new(id).is_absolute() {
        return None;
    }
    let file = |text: &str| Path::new(text).canonicalize().ok().filter(|path| path.is_file());
    file(id).or_else(|| id.split_once('?').and_then(|(before, _)| file(before)))
}

/// The `package.json` of the nearest directory of `file` that has one; the search stops at the app root.
fn nearest_package_json(app: &Path, file: &Path) -> Option<PathBuf> {
    for dir in file.ancestors().skip(1) {
        let manifest = dir.join("package.json");
        if manifest.is_file() {
            return manifest.canonicalize().ok();
        }
        if dir == app {
            return None;
        }
    }
    None
}

impl SchemaPlugin {
    fn refuse(&self, importer: &str, specifier: &str, why: &str) -> anyhow::Error {
        let line = format!("{} imports {}: {why}", relative(&self.app, Path::new(importer)), json_string(specifier));
        self.refused.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(line.clone());
        anyhow::anyhow!(line)
    }

    /// The directory that the imports of `importer` must stay in: the package, or the builder's directory.
    fn root_of(&self, importer: &Path) -> Option<PathBuf> {
        if importer.starts_with(&self.package) {
            return Some(self.package.clone());
        }
        let builder_dir = self.builder_dir.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        builder_dir.filter(|dir| importer.starts_with(dir))
    }
}

fn is_relative(specifier: &str) -> bool {
    specifier.starts_with("./") || specifier.starts_with("../") || specifier == "." || specifier == ".."
}

impl Plugin for SchemaPlugin {
    fn name(&self) -> Cow<'static, str> {
        "ferrobase:schema-bundle".into()
    }

    async fn resolve_id(&self, ctx: &PluginContext, args: &HookResolveIdArgs<'_>) -> HookResolveIdReturn {
        if args.specifier == ENTRY {
            return Ok(Some(HookResolveIdOutput::from_id(ENTRY_RESOLVED)));
        }
        let importer = match args.importer {
            None | Some(ENTRY_RESOLVED) => self.file.display().to_string(),
            Some(importer) => importer.to_string(),
        };
        // The entry's own import of `schema.ts`, by its absolute path.
        if args.importer == Some(ENTRY_RESOLVED) && Path::new(args.specifier) == self.file {
            return Ok(None);
        }
        if args.kind.is_dynamic() {
            return Err(self.refuse(&importer, args.specifier, &format!("a schema cannot use import(); {ONLY}")));
        }
        let options = PluginContextResolveOptions { import_kind: args.kind, skip_self: true, ..Default::default() };
        if args.specifier == BUILDER {
            let file = self.resolve_from.display().to_string();
            let resolved = ctx.resolve(args.specifier, Some(&file), Some(options)).await?.map_err(|e| {
                self.refuse(&file, BUILDER, &format!("it cannot be found ({e}); add @ferrobase/client to the app's dependencies"))
            })?;
            let builder_dir = Path::new(resolved.id.as_str()).parent().map(Path::to_path_buf);
            *self.builder_dir.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = builder_dir;
            return Ok(Some(HookResolveIdOutput::from_id(resolved.id.as_str())));
        }
        if !is_relative(args.specifier) {
            return Err(self.refuse(&importer, args.specifier, ONLY));
        }
        let Some(root) = self.root_of(Path::new(&importer)) else {
            return Err(self.refuse(&importer, args.specifier, ONLY));
        };
        // A path that does not resolve is left to Rolldown, which reports it as an unresolved import.
        let Ok(resolved) = ctx.resolve(args.specifier, Some(&importer), Some(options)).await? else {
            return Ok(None);
        };
        if !Path::new(resolved.id.as_str()).starts_with(&root) {
            return Err(self.refuse(&importer, args.specifier, ONLY));
        }
        Ok(Some(HookResolveIdOutput::from_id(resolved.id.as_str())))
    }

    async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
        if args.id != ENTRY_RESOLVED {
            self.loaded.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(args.id.to_string());
            return Ok(None);
        }
        Ok(Some(HookLoadOutput { code: self.entry_code.clone().into(), ..Default::default() }))
    }

    fn register_hook_usage(&self) -> HookUsage {
        HookUsage::ResolveId | HookUsage::Load
    }
}

/// One line for a diagnostic. A missing export of the entry is a missing default export of
/// `schema.ts`, or a builder without `isSchema`; the entry is not a file, so its own name would not help.
fn explain(diagnostic: &BuildDiagnostic, app: &Path) -> String {
    let line = describe(diagnostic, app);
    if diagnostic.kind().to_string() != "MISSING_EXPORT" || diagnostic.id().as_deref() != Some(ENTRY_RESOLVED) {
        return line;
    }
    if line.contains("\"isSchema\"") {
        return format!("{BUILDER} has no isSchema export: the @ferrobase/client package is older than this server");
    }
    "the file has no default export: write `export default defineSchema({ ... })`".into()
}

/// One script from `<app>/packages/<package>/schema.ts`, for `ferrobase_js::evaluate_pure`. The value
/// of the script is the `compiled` property of the file's default export, which must be a result of
/// `defineSchema`; when it is not, the script throws an error that names the file.
///
/// The bundle resolves only `@ferrobase/client/schema` (through the app's `node_modules`) and
/// relative imports that stay in the package directory. Any other import, `import()` included, is
/// an error, so that the schema stays small, pure and fast to evaluate.
///
/// # Errors
///
/// A missing app directory or `schema.ts`, a syntax error, an import that is not allowed or not
/// found, or a missing export (`BuildError::SchemaBundle`, which names the file relative to the app).
pub async fn build_schema_bundle(app: &Path, package: &str) -> Result<String, BuildError> {
    build_schema_bundle_with_files(app, package).await.0
}

/// As [`build_schema_bundle`], and each file that the bundle read (canonical, sorted; no virtual module; see
/// `read_files`): the package's files and the builder's. The list is there also when the bundle failed: the dev
/// session watches the files of a failed bundle, so that their fix builds it again.
pub async fn build_schema_bundle_with_files(app: &Path, package: &str) -> (Result<String, BuildError>, Vec<PathBuf>) {
    let span = tracing::info_span!("schema_bundle", package, duration_ms = tracing::field::Empty, size = tracing::field::Empty);
    let started = std::time::Instant::now();
    let (result, files) = build_in_span(app, package).instrument(span.clone()).await;
    span.record("duration_ms", u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    if let Ok(bundle) = &result {
        span.record("size", bundle.len());
    }
    (result, files)
}

async fn build_in_span(app: &Path, package: &str) -> (Result<String, BuildError>, Vec<PathBuf>) {
    let app = match app.canonicalize() {
        Ok(app) => app,
        Err(source) => return (Err(BuildError::AppDir { path: app.to_path_buf(), source }), Vec::new()),
    };
    let package_dir = app.join("packages").join(package);
    let file = package_dir.join("schema.ts");
    build_file(&app, &package_dir, &file, &file).await
}

/// One script from the schema file `file`, which is outside an app: `@ferrobase/client/schema` is
/// resolved through the `node_modules` of `resolve_root` and its parents, and the file may import
/// files of its own directory. Errors name the file relative to `resolve_root`. The rest is as
/// [`build_schema_bundle`]; Ferrobase uses it for the core schema, which is in its own source tree.
///
/// # Errors
///
/// As [`build_schema_bundle`].
pub async fn build_schema_bundle_at(file: &Path, resolve_root: &Path) -> Result<String, BuildError> {
    let root = resolve_root.canonicalize().map_err(|source| BuildError::AppDir { path: resolve_root.to_path_buf(), source })?;
    let file = file.canonicalize().map_err(io("read", file.to_path_buf()))?;
    let dir = file.parent().map(Path::to_path_buf).unwrap_or_default();
    build_file(&root, &dir, &file, &root.join("schema.ts")).instrument(tracing::info_span!("schema_bundle_at")).await.0
}

/// The bundle of `file`, which may import files of `package_dir`, and the files that it read (also when it failed);
/// the builder is resolved from `resolve_from`.
async fn build_file(app: &Path, package_dir: &Path, file: &Path, resolve_from: &Path) -> (Result<String, BuildError>, Vec<PathBuf>) {
    let loaded = Arc::new(Mutex::new(BTreeSet::new()));
    let mut watched = Vec::new();
    let result = bundle_file(app, package_dir, file, resolve_from, &loaded, &mut watched).await;
    (result, read_files(app, &loaded, &watched))
}

/// The bundle of `build_file`. The `load` hook puts each module id into `loaded`, and `watched` gets the files that
/// Rolldown watches for the bundle, also when it fails.
async fn bundle_file(
    app: &Path,
    package_dir: &Path,
    file: &Path,
    resolve_from: &Path,
    loaded: &Arc<Mutex<BTreeSet<String>>>,
    watched: &mut Vec<String>,
) -> Result<String, BuildError> {
    let app = app.to_path_buf();
    let package_dir = package_dir.to_path_buf();
    let file = file.to_path_buf();
    let name = relative(&app, &file);
    let failure = |reasons: Vec<String>| BuildError::SchemaBundle { file: name.clone(), reasons };
    if !file.is_file() {
        return Err(failure(vec!["the file does not exist".into()]));
    }
    let out = tempfile::tempdir().map_err(io("create", std::env::temp_dir()))?;
    let options = BundlerOptions {
        input: Some(vec![InputItem { name: Some("schema".into()), import: ENTRY.into() }]),
        cwd: Some(app.clone()),
        dir: Some(out.path().display().to_string()),
        platform: Some(Platform::Neutral),
        format: Some(OutputFormat::Iife),
        code_splitting: Some(rolldown::CodeSplittingMode::Bool(false)),
        resolve: Some(ResolveOptions {
            extensions: Some([".ts", ".mjs", ".js", ".json"].map(String::from).to_vec()),
            condition_names: Some(["import", "default"].map(String::from).to_vec()),
            main_fields: Some(["module", "main"].map(String::from).to_vec()),
            ..Default::default()
        }),
        // As for the server bundle: keep an unused value import, so that a wrong path in it fails.
        transform: Some(BundlerTransformOptions {
            typescript: Some(rolldown::TypeScriptOptions { only_remove_type_imports: Some(true), ..Default::default() }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let refused = Arc::new(Mutex::new(Vec::new()));
    let plugin = SchemaPlugin {
        app: app.clone(),
        entry_code: entry_code(&file, &name),
        package: package_dir,
        file,
        resolve_from: resolve_from.to_path_buf(),
        builder_dir: Mutex::new(None),
        refused: refused.clone(),
        loaded: loaded.clone(),
    };
    let mut bundler = Bundler::with_plugins(options, vec![Arc::new(Pluginable::new(plugin))]).map_err(BuildError::Bundler)?;
    let written = bundler.write().await;
    watched.extend(bundler.watch_files().iter().map(|id| id.to_string()));
    let output = match written {
        Ok(output) => output,
        Err(errors) => {
            let refused = std::mem::take(&mut *refused.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
            if !refused.is_empty() {
                return Err(failure(refused));
            }
            return Err(failure(errors.into_vec().iter().map(|d| explain(d, &app)).collect()));
        }
    };
    let fatal: Vec<String> = output
        .warnings
        .iter()
        .filter(|w| matches!(w.kind().to_string().as_str(), "UNRESOLVED_IMPORT" | "MISSING_EXPORT"))
        .map(|w| explain(w, &app))
        .collect();
    if !fatal.is_empty() {
        return Err(failure(fatal));
    }
    let script = out.path().join("schema.js");
    std::fs::read_to_string(&script).map_err(io("read", script))
}
