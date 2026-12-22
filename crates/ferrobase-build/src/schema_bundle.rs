//! The bundle of one package's `schema.ts`: one script whose value is the compiled schema, for the
//! pure context of `ferrobase_js::evaluate_pure`.
use std::{
    borrow::Cow,
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use rolldown::{
    Bundler,
    plugin::{
        __inner::Pluginable, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn,
        HookUsage, Plugin, PluginContext, PluginContextResolveOptions, SharedLoadPluginContext,
    },
};
use rolldown_error::BuildDiagnostic;
use tracing::Instrument;

use crate::error::{BuildError, io};
use crate::package_files::{
    Refusal, bundler_options, canonical_in_package, directory_refusal, first_outside, is_package_directory, resolve_in_root,
};
use crate::web::describe;

const ENTRY: &str = "virtual:ferrobase-schema";
const ENTRY_RESOLVED: &str = "\0virtual:ferrobase-schema";
/// The one package import that a schema may use.
const BUILDER: &str = "@ferrobase/client/schema";
const ONLY: &str = "a schema may import only the schema builder (@ferrobase/client/schema) and files of its own package";

/// The directories of `<app>/packages`, in name order, as `(package name, directory)`. A link to a directory counts as
/// a package. This is the one list of packages: the server module's check of the schema modules uses it.
pub(crate) fn package_dirs(app: &Path) -> Result<Vec<(String, PathBuf)>, BuildError> {
    let dir = app.join("packages");
    let mut found = Vec::new();
    if !dir.is_dir() {
        return Ok(found);
    }
    for entry in std::fs::read_dir(&dir).map_err(io("read", &dir))? {
        let path = entry.map_err(io("read", &dir))?.path();
        if path.is_dir() {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            found.push((name, path));
        }
    }
    found.sort();
    Ok(found)
}

/// A path relative to the app, with `/`, as errors name files.
pub(crate) fn relative(app: &Path, file: &Path) -> String {
    file.strip_prefix(app).unwrap_or(file).to_string_lossy().replace('\\', "/")
}

fn json_string(text: &str) -> String {
    serde_json::to_string(text).expect("a string always serializes")
}

/// The file of the app that declares the extra fields of `users`.
pub const USERS_FILE: &str = "users.ts";

/// The check of the default export of a package's `schema.ts`, and its message.
const SCHEMA_CHECK: (&str, &str) = ("isSchema", "the default export must be the result of defineSchema(...) from @ferrobase/client/schema");

/// The check of the default export of `users.ts`, and its message.
const USERS_CHECK: (&str, &str) =
    ("isUsersExtension", "the default export must be the result of extendUsers(...) from @ferrobase/client/schema");

/// The entry: it checks with the builder's function `check` that the default export of `file` is what the builder made,
/// else it throws `<name>: <what>`; its own default export, the compiled schema, is the value of the script. Paths enter
/// the code as JSON string literals.
fn entry_code(file: &Path, name: &str, check: &str, what: &str) -> String {
    let message = json_string(&format!("{name}: {what}"));
    format!(
        "import schema from {}\nimport {{ {check} }} from {}\nif (!{check}(schema)) {{\n    throw new Error({message})\n}}\nexport default schema.compiled\n",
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
    /// The paths in the package of the files that are links to a file outside it.
    outside: Arc<Mutex<Vec<String>>>,
    /// What the bundle read (`read_files`).
    reads: Arc<Reads>,
}

/// The extensions of the resolve options of a schema bundle.
pub(crate) const EXTENSIONS: [&str; 4] = [".ts", ".mjs", ".js", ".json"];

/// What the plugin of a bundle records for [`read_files`].
#[derive(Debug, Default)]
pub(crate) struct Reads {
    /// The id of each module that the `load` hook saw.
    loaded: Mutex<BTreeSet<String>>,
    /// The paths that a relative import for which the resolver found no file would have read.
    missing: Mutex<BTreeSet<PathBuf>>,
}

impl Reads {
    /// The `load` hook saw the module `id`.
    pub(crate) fn load(&self, id: &str) {
        self.loaded.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(id.to_string());
    }

    /// The resolver found no file for the relative import `specifier` of `importer`: each path that would have
    /// resolved it, by the resolver's own `options` (the bundle's: [`PluginContext::resolver`]), so that a Create of
    /// one of them builds the bundle again:
    /// - the path, and the path with each of `extensions`;
    /// - for a path whose extension has `extension_alias` entries (Rolldown's defaults: `.js` is also `.ts` and
    ///   `.tsx`), the path with each alias in place of its extension;
    /// - as a directory: its `package.json`, each file that a `main_fields` entry of that file names (with each
    ///   extension, and as a directory: each `main_files` name in it with each extension), and each `main_files` name
    ///   with each extension.
    ///
    /// Nothing for a specifier that is not relative (a package, an alias of a tsconfig): the dev session builds again
    /// for each Create under `packages/` while the last load failed.
    ///
    /// [`PluginContext::resolver`]: rolldown::plugin::PluginContext::resolver
    pub(crate) fn missing_import(&self, importer: Option<&str>, specifier: &str, options: &oxc_resolver::ResolveOptions) {
        let specifier = specifier.split(['?', '#']).next().unwrap_or(specifier);
        let relative = specifier.starts_with("./") || specifier.starts_with("../") || specifier == "." || specifier == "..";
        let Some(dir) = importer.map(Path::new).filter(|importer| relative && importer.is_absolute()).and_then(Path::parent) else {
            return;
        };
        let base = crate::sources::normalize(&dir.join(specifier));
        let with = |path: &Path, ext: &str| {
            let mut text = path.as_os_str().to_owned();
            text.push(ext);
            PathBuf::from(text)
        };
        let with_each_extension = |path: &Path| -> Vec<PathBuf> {
            std::iter::once(path.to_path_buf()).chain(options.extensions.iter().map(|ext| with(path, ext))).collect()
        };
        let mut paths = with_each_extension(&base);
        if let Some(name) = base.file_name().map(|name| name.to_string_lossy().into_owned()) {
            for (extension, aliases) in &options.extension_alias {
                if let Some(stem) = name.strip_suffix(extension.as_str()) {
                    paths.extend(aliases.iter().map(|alias| base.with_file_name(format!("{stem}{alias}"))));
                }
            }
        }
        let manifest = base.join("package.json");
        if let Ok(text) = std::fs::read_to_string(&manifest)
            && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
        {
            for field in &options.main_fields {
                if let Some(main) = value.get(field).and_then(serde_json::Value::as_str) {
                    let main = crate::sources::normalize(&base.join(main));
                    paths.extend(with_each_extension(&main));
                    // A `main` that names a directory: the resolver reads its index file.
                    for main_file in &options.main_files {
                        paths.extend(with_each_extension(&main.join(main_file)).into_iter().skip(1));
                    }
                }
            }
        }
        paths.push(manifest);
        for main_file in &options.main_files {
            paths.extend(with_each_extension(&base.join(main_file)).into_iter().skip(1));
        }
        self.missing.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend(paths);
    }
}

/// The files that a bundle read, canonical, sorted, each once; also when the bundle failed (a fix of a file that a
/// failed bundle read must build it again):
/// - the module ids that the `load` hook saw (`Reads::load`). Every module that a bundle loads is in it, also one that
///   the bundle then leaves out because nothing of it is used: a change of it can give it a side effect;
/// - the files that Rolldown watches for the bundle (`watched`, `Bundler::watch_files`): each module read from disk,
///   and the tsconfig that governs it (its `paths` resolve imports), with the files of its `extends` chain;
/// - for each of those files, the nearest `package.json` of its directories, up to the app root (its `imports` map
///   resolves `#name` imports);
/// - the paths of `Reads::missing_import`, which are no files (yet).
///
/// A virtual module (`\0…`) is no file; an id with a query (`a.txt?raw`) names the file before the query.
pub(crate) fn read_files(app: &Path, reads: &Reads, watched: &[String]) -> Vec<PathBuf> {
    let loaded = reads.loaded.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut files: BTreeSet<PathBuf> = loaded.iter().chain(watched).filter_map(|id| file_of_id(id)).collect();
    drop(loaded);
    let scopes: Vec<PathBuf> = files.iter().filter_map(|file| nearest_package_json(app, file)).collect();
    files.extend(scopes);
    let tsconfigs: Vec<PathBuf> = files.iter().filter(|file| is_tsconfig(file)).cloned().collect();
    for tsconfig in tsconfigs {
        extends_chain(&tsconfig, &mut files);
    }
    files.extend(reads.missing.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().cloned());
    files.into_iter().collect()
}

/// Whether `file` is a tsconfig (`tsconfig*.json`).
fn is_tsconfig(file: &Path) -> bool {
    file.file_name().is_some_and(|name| {
        let name = name.to_string_lossy();
        name.starts_with("tsconfig") && name.ends_with(".json")
    })
}

/// Adds to `files` each file of the `extends` chain of `tsconfig` (a path, or a list of paths, relative to the file
/// that names it, with or without `.json`). A base by a package name is under `node_modules`, which the dev session
/// does not watch; a file that cannot be read or parsed ends its part of the chain (the bundle reports it).
fn extends_chain(tsconfig: &Path, files: &mut BTreeSet<PathBuf>) {
    let mut next = vec![tsconfig.to_path_buf()];
    while let Some(file) = next.pop() {
        let Ok(mut text) = std::fs::read_to_string(&file) else { continue };
        if json_strip_comments::strip(&mut text).is_err() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        let bases: Vec<&str> = match value.get("extends") {
            Some(serde_json::Value::String(base)) => vec![base.as_str()],
            Some(serde_json::Value::Array(bases)) => bases.iter().filter_map(serde_json::Value::as_str).collect(),
            _ => Vec::new(),
        };
        let Some(dir) = file.parent() else { continue };
        for base in bases.into_iter().filter(|base| base.starts_with('.') || Path::new(base).is_absolute()) {
            let path = dir.join(base);
            let mut with_json = path.as_os_str().to_owned();
            with_json.push(".json");
            let found =
                [path, PathBuf::from(with_json)].into_iter().find_map(|path| path.canonicalize().ok().filter(|path| path.is_file()));
            if let Some(found) = found
                && files.insert(found.clone())
            {
                next.push(found);
            }
        }
    }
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

pub(crate) fn is_relative(specifier: &str) -> bool {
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
        let Some(root) = self.root_of(Path::new(&importer)) else {
            return Err(self.refuse(&importer, args.specifier, ONLY));
        };
        match resolve_in_root(ctx, args, &importer, &root, &self.reads).await? {
            Ok(resolved) => Ok(resolved),
            Err(Refusal::Import { importer, import }) => Err(self.refuse(&importer, &import, ONLY)),
            Err(Refusal::Outside { file }) => {
                self.outside.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(file.clone());
                Err(anyhow::anyhow!("{file} is a link to a file outside the package"))
            }
        }
    }

    async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
        if args.id != ENTRY_RESOLVED {
            self.reads.load(args.id);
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
fn explain(diagnostic: &BuildDiagnostic, app: &Path, check: &str) -> String {
    let line = describe(diagnostic, app);
    if diagnostic.kind().to_string() != "MISSING_EXPORT" || diagnostic.id().as_deref() != Some(ENTRY_RESOLVED) {
        return line;
    }
    if line.contains(&format!("\"{check}\"")) {
        return format!("{BUILDER} has no {check} export: the @ferrobase/client package is older than this server");
    }
    let builder = if check == USERS_CHECK.0 { "extendUsers" } else { "defineSchema" };
    format!("the file has no default export: write `export default {builder}({{ ... }})`")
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
    if !is_package_directory(package) {
        let (file, reasons) = directory_refusal(package, "schema.ts");
        return (Err(BuildError::SchemaBundle { file, reasons }), Vec::new());
    }
    // A package directory that is a link counts by its target: the check of the imports compares real paths.
    let linked = app.join("packages").join(package);
    let package_dir = linked.canonicalize().unwrap_or(linked);
    let file = package_dir.join("schema.ts");
    // The builder is looked up from the app, never from the package: a `node_modules` of the package has no effect.
    build_file(&app, package, &package_dir, &file, &app.join("schema.ts"), SCHEMA_CHECK).await
}

/// One script from `<app>/users.ts`, for `ferrobase_js::evaluate_pure`, and each file that the bundle read (as
/// [`build_schema_bundle_with_files`]). The value of the script is the `compiled` property of the file's default
/// export, which must be a result of `extendUsers`; when it is not, the script throws an error that names the file.
///
/// The app directory is the package directory of the bundle: `users.ts` may import `@ferrobase/client/schema` and files
/// under the app directory, the rule of a package's `schema.ts`.
///
/// # Errors
///
/// As [`build_schema_bundle`].
pub async fn build_users_bundle_with_files(app: &Path) -> (Result<String, BuildError>, Vec<PathBuf>) {
    let span = tracing::info_span!("users_bundle", duration_ms = tracing::field::Empty, size = tracing::field::Empty);
    let started = std::time::Instant::now();
    let (result, files) = async {
        let app = match app.canonicalize() {
            Ok(app) => app,
            Err(source) => return (Err(BuildError::AppDir { path: app.to_path_buf(), source }), Vec::new()),
        };
        build_file(&app, "app", &app, &app.join(USERS_FILE), &app.join("schema.ts"), USERS_CHECK).await
    }
    .instrument(span.clone())
    .await;
    span.record("duration_ms", u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    if let Ok(bundle) = &result {
        span.record("size", bundle.len());
    }
    (result, files)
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
    let label = dir.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    build_file(&root, &label, &dir, &file, &root.join("schema.ts"), SCHEMA_CHECK)
        .instrument(tracing::info_span!("schema_bundle_at"))
        .await
        .0
}

/// The bundle of `file`, which may import files of `package_dir` (canonical; `label` is the name of the package in
/// errors), and the files that it read (also when it failed); the builder is resolved from `resolve_from`. `check` is
/// the builder's function that the entry calls on the default export, and the message when it is false.
async fn build_file(
    app: &Path,
    label: &str,
    package_dir: &Path,
    file: &Path,
    resolve_from: &Path,
    check: (&str, &str),
) -> (Result<String, BuildError>, Vec<PathBuf>) {
    let reads = Arc::new(Reads::default());
    let mut watched = Vec::new();
    let builder = Builder { resolve_from, check };
    let result = bundle_file(app, label, package_dir, file, builder, &reads, &mut watched).await;
    (result, read_files(app, &reads, &watched))
}

/// How the entry of a bundle finds and checks the builder.
#[derive(Clone, Copy)]
struct Builder<'a> {
    /// The file that the builder is resolved from.
    resolve_from: &'a Path,
    /// The builder's function that the entry calls on the default export, and the message when it is false.
    check: (&'a str, &'a str),
}

/// The bundle of `build_file`. The plugin records what it read in `reads`, and `watched` gets the files that Rolldown
/// watches for the bundle, also when it fails.
async fn bundle_file(
    app: &Path,
    label: &str,
    package_dir: &Path,
    linked_file: &Path,
    builder: Builder<'_>,
    reads: &Arc<Reads>,
    watched: &mut Vec<String>,
) -> Result<String, BuildError> {
    let app = app.to_path_buf();
    let package_dir = package_dir.to_path_buf();
    let name = relative(&app, linked_file);
    let failure = |reasons: Vec<String>| BuildError::SchemaBundle { file: name.clone(), reasons };
    if !linked_file.is_file() {
        return Err(failure(vec!["the file does not exist".into()]));
    }
    // The file that is read is the one that its links lead to, and it lies in the package.
    let file_name = linked_file.file_name().map_or_else(|| "schema.ts".to_string(), |name| name.to_string_lossy().into_owned());
    let file = canonical_in_package(linked_file, &package_dir, label, &file_name)?;
    let out = out_dir()?;
    let options = bundler_options(&app, out.path(), "schema", ENTRY);
    let refused = Arc::new(Mutex::new(Vec::new()));
    let outside = Arc::new(Mutex::new(Vec::<String>::new()));
    let (check, what) = builder.check;
    let plugin = SchemaPlugin {
        app: app.clone(),
        entry_code: entry_code(&file, &name, check, what),
        package: package_dir,
        file,
        resolve_from: builder.resolve_from.to_path_buf(),
        builder_dir: Mutex::new(None),
        refused: refused.clone(),
        outside: outside.clone(),
        reads: reads.clone(),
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
            if let Some(file) = first_outside(&outside) {
                return Err(BuildError::PackageFileOutside { package: label.to_string(), file });
            }
            return Err(failure(errors.into_vec().iter().map(|d| explain(d, &app, check)).collect()));
        }
    };
    let fatal: Vec<String> = output
        .warnings
        .iter()
        .filter(|w| matches!(w.kind().to_string().as_str(), "UNRESOLVED_IMPORT" | "MISSING_EXPORT"))
        .map(|w| explain(w, &app, check))
        .collect();
    if !fatal.is_empty() {
        return Err(failure(fatal));
    }
    let script = out.path().join("schema.js");
    std::fs::read_to_string(&script).map_err(io("read", script))
}

/// The output directory of one bundle (mode 0700); it is removed at its drop.
fn out_dir() -> Result<tempfile::TempDir, BuildError> {
    crate::private_temp::private_tempdir("ferrobase-schema-").map_err(io("create", std::env::temp_dir()))
}

#[cfg(test)]
mod tests {
    use crate::private_temp::mode_of;

    #[test]
    fn the_output_directory_of_a_bundle_is_private() {
        let out = super::out_dir().unwrap();
        assert_eq!(mode_of(out.path()), 0o700);
    }
}
