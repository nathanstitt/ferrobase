//! The bundle of the server code: every package's `server.ts` in one script for the hook runtime.
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
};

use rolldown::{
    Bundler, BundlerOptions, BundlerTransformOptions, InputItem, OutputFormat, Platform, ResolveOptions,
    plugin::{
        __inner::Pluginable, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn,
        HookUsage, Plugin, PluginContext, SharedLoadPluginContext,
    },
};

use tracing::Instrument;

use crate::{
    diagnostic::Diagnostic,
    error::{BuildError, io},
};

const ENTRY: &str = "virtual:ferrobase-hooks";
const ENTRY_RESOLVED: &str = "\0virtual:ferrobase-hooks";
const SERVER_MODULE: &str = "ferrobase:server";
const SERVER_MODULE_RESOLVED: &str = "\0ferrobase:server";
const SERVER_MODULE_CODE: &str = "export const defineHooks = (hooks) => hooks\n";

/// The directories of `<app>/packages`, in name order, as `(package name, directory)`. A link to a directory counts as
/// a package. This is the one list of packages: the server bundle, the guard of the web and native builds, and the
/// server module's schema check use it.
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

/// The server code of an app, by canonical path, for the guard of the web and native builds. Each path here is the
/// real directory, wherever it is, so a file is server code by these directories, not by where its import points.
#[derive(Debug, Clone, Default)]
pub(crate) struct ServerCode {
    /// The canonical `<app>/server/` (spec 5.1); `None` when the app has none. Each file under it is server code.
    root: Option<PathBuf>,
    /// The canonical directory of each package of the app: a file in one of them with the stem `server` is the
    /// server code of the old hook path. This rule goes with that path (plan decision D3).
    package_roots: std::collections::BTreeSet<PathBuf>,
}

impl ServerCode {
    pub(crate) fn load(app: &Path) -> Result<Self, BuildError> {
        let dir = app.join("server");
        let root = if dir.is_dir() { dir.canonicalize().ok() } else { None };
        let package_roots = package_dirs(app)?.into_iter().filter_map(|(_, dir)| dir.canonicalize().ok()).collect();
        Ok(Self { root, package_roots })
    }

    /// Whether `canonical` (a canonical path) is server code: a file under `<app>/server/`, or a package's file with
    /// the stem `server` (ASCII case-blind), whatever the extension. The canonical path has the case on disk, so an
    /// import with other letter case is judged by the real file.
    pub(crate) fn contains(&self, canonical: &Path) -> bool {
        self.root.as_ref().is_some_and(|root| canonical.starts_with(root))
            || (canonical.parent().is_some_and(|parent| self.package_roots.contains(parent))
                && canonical.file_stem().is_some_and(|stem| stem.to_string_lossy().eq_ignore_ascii_case("server")))
    }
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

#[derive(Debug)]
struct ServerPlugin {
    entry_code: String,
}

impl Plugin for ServerPlugin {
    fn name(&self) -> Cow<'static, str> {
        "ferrobase:server-bundle".into()
    }

    async fn resolve_id(&self, _ctx: &PluginContext, args: &HookResolveIdArgs<'_>) -> HookResolveIdReturn {
        let resolved = match args.specifier {
            ENTRY => ENTRY_RESOLVED,
            SERVER_MODULE => SERVER_MODULE_RESOLVED,
            _ => return Ok(None),
        };
        Ok(Some(HookResolveIdOutput::from_id(resolved)))
    }

    async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
        let code = match args.id {
            ENTRY_RESOLVED => self.entry_code.clone(),
            SERVER_MODULE_RESOLVED => SERVER_MODULE_CODE.to_string(),
            _ => return Ok(None),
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
    let span =
        tracing::info_span!("server_bundle", app = %app.display(), duration_ms = tracing::field::Empty, warnings = tracing::field::Empty);
    let started = std::time::Instant::now();
    let result = build_server_bundle_in_span(app, &span).instrument(span.clone()).await;
    span.record("duration_ms", u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    result
}

async fn build_server_bundle_in_span(app: &Path, span: &tracing::Span) -> Result<String, BuildError> {
    let app = app.canonicalize().map_err(|source| BuildError::AppDir { path: app.to_path_buf(), source })?;
    let app = app.as_path();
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
            extensions: Some([".ts", ".tsx", ".mjs", ".js", ".json"].map(String::from).to_vec()),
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
    let plugin = Pluginable::new(ServerPlugin { entry_code: entry_code(&files) });
    let mut bundler = Bundler::with_plugins(options, vec![std::sync::Arc::new(plugin)]).map_err(BuildError::Bundler)?;
    let output = bundler.write().await.map_err(|errors| server_bundle_error(&errors.into_vec(), app))?;
    span.record("warnings", output.warnings.len());
    let fatal: Vec<_> =
        output.warnings.iter().filter(|w| matches!(w.kind().to_string().as_str(), "UNRESOLVED_IMPORT" | "MISSING_EXPORT")).collect();
    if !fatal.is_empty() {
        return Err(server_bundle_error(&fatal, app));
    }
    let file = out.path().join("hooks.js");
    std::fs::read_to_string(&file).map_err(io("read", file))
}
