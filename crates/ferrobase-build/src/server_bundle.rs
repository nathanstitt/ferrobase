//! The bundle of the server code: every package's `server.ts` in one script for the hook runtime.
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
    sync::Arc,
};

use rolldown::{
    Bundler, BundlerOptions, BundlerTransformOptions, InputItem, OutputFormat, Platform, ResolveOptions,
    plugin::{
        __inner::Pluginable, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn,
        HookUsage, Plugin, PluginContext, PluginContextResolveOptions, SharedLoadPluginContext,
    },
};

use tracing::Instrument;

use crate::{
    diagnostic::Diagnostic,
    error::{BuildError, io},
    schema_bundle::Reads,
};

const ENTRY: &str = "virtual:ferrobase-hooks";
const ENTRY_RESOLVED: &str = "\0virtual:ferrobase-hooks";
const SERVER_MODULE: &str = "ferrobase:server";
const SERVER_MODULE_RESOLVED: &str = "\0ferrobase:server";
const SERVER_MODULE_CODE: &str = "export const defineHooks = (hooks) => hooks\n";

/// The directories of `<app>/packages`, in name order, as `(package name, directory)`. A link to a directory counts as
/// a package. This is the one list of packages: the server bundle and the web build's guard both use it.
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

/// The canonical directory of each package of the app. A package that is a link has its real directory here,
/// wherever it is: a file is server code by this set, not by where its path points.
pub(crate) fn package_roots(app: &Path) -> Result<std::collections::BTreeSet<PathBuf>, BuildError> {
    Ok(package_dirs(app)?.into_iter().filter_map(|(_, dir)| dir.canonicalize().ok()).collect())
}

/// Whether `canonical` (a canonical path) is a package's server code: its directory is a package root and its
/// stem is `server` (ASCII case-blind), whatever the extension.
pub(crate) fn is_server_code(roots: &std::collections::BTreeSet<PathBuf>, canonical: &Path) -> bool {
    canonical.parent().is_some_and(|parent| roots.contains(parent))
        && canonical.file_stem().is_some_and(|stem| stem.to_string_lossy().eq_ignore_ascii_case("server"))
}

/// The `<app>/packages/*/server.ts` files, in package-name order, as `(package name, file)`.
/// A package directory without a `server.ts` is skipped.
fn server_files(app: &Path) -> Result<Vec<(String, PathBuf)>, BuildError> {
    Ok(package_dirs(app)?.into_iter().map(|(name, dir)| (name, dir.join("server.ts"))).filter(|(_, file)| file.is_file()).collect())
}

/// The entry module: it imports every package's hooks and merges them into `__ferrobaseHooks`, keyed
/// by the collection's address `<package>/<collection>`: a package writes its hooks under the short
/// name, and the package is the directory that the file came from. So two packages can each have
/// hooks for a collection of the same short name. Names and paths enter the code as JSON string literals.
fn json_string(text: &str) -> String {
    serde_json::to_string(text).expect("a string always serializes")
}

fn entry_code(files: &[(String, PathBuf)]) -> String {
    let mut imports = String::new();
    let mut sources = String::new();
    for (index, (name, file)) in files.iter().enumerate() {
        let path = json_string(&file.display().to_string());
        imports.push_str(&format!("import hooks{index} from {path}\n"));
        sources.push_str(&format!("    [{}, hooks{index}],\n", json_string(name)));
    }
    format!("{imports}const sources = [\n{sources}]\n{ENTRY_CHECKS}")
}

/// The load-time checks of the entry. Every hook that is not recognised is an error, because a
/// dropped hook lets a write through that the app developer meant to reject. The table has no
/// prototype, so a key such as `notes/constructor` is an ordinary key.
const ENTRY_CHECKS: &str = r"
// The prototype check matters: Object.keys ignores inherited keys, so an object that inherits its hooks would load with none.
const isPlainObject = (value) => {
    if (typeof value !== 'object' || value === null || Array.isArray(value)) return false
    const proto = Object.getPrototypeOf(value)
    return proto === Object.prototype || proto === null
}
const describe = (value) => (typeof value === 'string' ? JSON.stringify(value) : typeof value === 'function' ? 'a function' : Array.isArray(value) ? 'an array' : String(value))
const table = Object.create(null)
for (const [pkg, hooks] of sources) {
    if (!isPlainObject(hooks)) {
        throw new Error('Package ' + pkg + ': server.ts must export default defineHooks({...}), got ' + describe(hooks))
    }
    for (const collection of Object.keys(hooks)) {
        if (!/^[a-z][a-z0-9_]*$/.test(collection)) {
            throw new Error('Package ' + pkg + ': ' + JSON.stringify(collection) + ' is not a valid collection name')
        }
        const collectionHooks = hooks[collection]
        if (!isPlainObject(collectionHooks)) {
            throw new Error('Package ' + pkg + ': hooks for collection ' + collection + ' must be an object, got ' + describe(collectionHooks))
        }
        for (const key of Object.keys(collectionHooks)) {
            if (key !== 'beforeCreate' && key !== 'beforeUpdate') {
                throw new Error('Package ' + pkg + ': collection ' + collection + ' has an unknown hook ' + JSON.stringify(key) + ' (use beforeCreate or beforeUpdate)')
            }
            if (typeof collectionHooks[key] !== 'function') {
                throw new Error('Package ' + pkg + ': collection ' + collection + ' hook ' + key + ' must be a function, got ' + describe(collectionHooks[key]))
            }
        }
        table[pkg + '/' + collection] = collectionHooks
    }
}
globalThis.__ferrobaseHooks = table
";

/// The extensions of the resolve options of the server bundle.
const EXTENSIONS: [&str; 5] = [".ts", ".tsx", ".mjs", ".js", ".json"];

#[derive(Debug)]
struct ServerPlugin {
    entry_code: String,
    /// What the bundle read (`schema_bundle::read_files`).
    reads: Arc<Reads>,
}

impl Plugin for ServerPlugin {
    fn name(&self) -> Cow<'static, str> {
        "ferrobase:server-bundle".into()
    }

    async fn resolve_id(&self, ctx: &PluginContext, args: &HookResolveIdArgs<'_>) -> HookResolveIdReturn {
        let resolved = match args.specifier {
            ENTRY => ENTRY_RESOLVED,
            SERVER_MODULE => SERVER_MODULE_RESOLVED,
            specifier => {
                // A relative import that the resolver cannot resolve: the paths that would resolve it are watched.
                // Rolldown then resolves the import itself and reports it.
                if specifier.starts_with('.') {
                    let options = PluginContextResolveOptions { import_kind: args.kind, skip_self: true, ..Default::default() };
                    if ctx.resolve(specifier, args.importer, Some(options)).await?.is_err() {
                        let resolver = ctx.resolver().clone_default_resolver();
                        self.reads.missing_import(args.importer, specifier, resolver.options());
                    }
                }
                return Ok(None);
            }
        };
        Ok(Some(HookResolveIdOutput::from_id(resolved)))
    }

    async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
        let code = match args.id {
            ENTRY_RESOLVED => self.entry_code.clone(),
            SERVER_MODULE_RESOLVED => SERVER_MODULE_CODE.to_string(),
            _ => {
                self.reads.load(args.id);
                return Ok(None);
            }
        };
        Ok(Some(HookLoadOutput { code: code.into(), ..Default::default() }))
    }

    fn register_hook_usage(&self) -> HookUsage {
        HookUsage::ResolveId | HookUsage::Load
    }
}

/// The error for Rolldown's diagnostics: each has its message with the app as the working directory, and
/// its file (relative to the app), line and column when Rolldown gives them. The code of each is
/// `server_bundle_failed`.
fn server_bundle_error<D: std::borrow::Borrow<rolldown_error::BuildDiagnostic>>(diagnostics: &[D], app: &Path) -> BuildError {
    BuildError::ServerBundle(
        diagnostics
            .iter()
            .map(|d| {
                let mut found = Diagnostic::from_rolldown(d.borrow(), app);
                found.code = "server_bundle_failed".to_string();
                found
            })
            .collect(),
    )
}

/// One script from every `<app>/packages/*/server.ts`, for the hook runtime. It sets
/// `globalThis.__ferrobaseHooks`, keyed by the address `<package>/<collection>`. Imports are bundled, TypeScript is transformed by Rolldown.
/// Unlike the web build, nothing is shimmed: a missing export or an unresolved import is an
/// error that names the import.
///
/// # Errors
///
/// A missing app directory, a file that cannot be read, or a Rolldown error or warning about an
/// import (`BuildError::ServerBundle`, with the import named).
pub async fn build_server_bundle(app: &Path) -> Result<String, BuildError> {
    build_server_bundle_with_files(app).await.0
}

/// As [`build_server_bundle`], and each file that the bundle read (canonical, sorted; no virtual module; see
/// `schema_bundle::read_files`). The list is there also when the bundle failed: the dev session watches the files of
/// a failed bundle, so that their fix builds it again.
pub async fn build_server_bundle_with_files(app: &Path) -> (Result<String, BuildError>, Vec<PathBuf>) {
    let span =
        tracing::info_span!("server_bundle", app = %app.display(), duration_ms = tracing::field::Empty, warnings = tracing::field::Empty);
    let started = std::time::Instant::now();
    let app = match app.canonicalize() {
        Ok(app) => app,
        Err(source) => return (Err(BuildError::AppDir { path: app.to_path_buf(), source }), Vec::new()),
    };
    let reads = Arc::new(Reads::default());
    let mut watched = Vec::new();
    let result = build_server_bundle_in_span(&app, &span, &reads, &mut watched).instrument(span.clone()).await;
    span.record("duration_ms", u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    (result, crate::schema_bundle::read_files(&app, &reads, &watched))
}

/// The bundle of `build_server_bundle_with_files` for the canonical `app`. The plugin records what it read in
/// `reads`, and `watched` gets the files that Rolldown watches for the bundle, also when it fails.
async fn build_server_bundle_in_span(
    app: &Path,
    span: &tracing::Span,
    reads: &Arc<Reads>,
    watched: &mut Vec<String>,
) -> Result<String, BuildError> {
    let files = server_files(app)?;
    let out = tempfile::tempdir().map_err(io("create", std::env::temp_dir()))?;
    let options = BundlerOptions {
        input: Some(vec![InputItem { name: Some("hooks".into()), import: ENTRY.into() }]),
        cwd: Some(app.to_path_buf()),
        dir: Some(out.path().display().to_string()),
        platform: Some(Platform::Neutral),
        format: Some(OutputFormat::Iife),
        code_splitting: Some(rolldown::CodeSplittingMode::Bool(false)),
        resolve: Some(ResolveOptions {
            extensions: Some(EXTENSIONS.map(String::from).to_vec()),
            condition_names: Some(["import", "default"].map(String::from).to_vec()),
            main_fields: Some(["module", "main"].map(String::from).to_vec()),
            ..Default::default()
        }),
        // Keep an unused value import: TypeScript's default drops it before it is resolved, so a
        // wrong path in it would pass the build unseen. Only `import type` is removed.
        transform: Some(BundlerTransformOptions {
            typescript: Some(rolldown::TypeScriptOptions { only_remove_type_imports: Some(true), ..Default::default() }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let plugin = Pluginable::new(ServerPlugin { entry_code: entry_code(&files), reads: reads.clone() });
    let mut bundler = Bundler::with_plugins(options, vec![std::sync::Arc::new(plugin)]).map_err(BuildError::Bundler)?;
    let written = bundler.write().await;
    watched.extend(bundler.watch_files().iter().map(|id| id.to_string()));
    let output = written.map_err(|errors| server_bundle_error(&errors.into_vec(), app))?;
    span.record("warnings", output.warnings.len());
    let fatal: Vec<_> =
        output.warnings.iter().filter(|w| matches!(w.kind().to_string().as_str(), "UNRESOLVED_IMPORT" | "MISSING_EXPORT")).collect();
    if !fatal.is_empty() {
        return Err(server_bundle_error(&fatal, app));
    }
    let file = out.path().join("hooks.js");
    std::fs::read_to_string(&file).map_err(io("read", file))
}
