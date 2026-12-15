//! The bundle of one package's `manifest.ts`: one script whose value is the default export of the file, for the pure
//! context of `ferrobase_js::evaluate_pure`.
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use rolldown::{
    Bundler, BundlerOptions, BundlerTransformOptions, InputItem, OutputFormat, Platform, ResolveOptions,
    plugin::{
        __inner::Pluginable, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn,
        HookUsage, Plugin, PluginContext, PluginContextResolveOptions, SharedLoadPluginContext,
    },
};
use tracing::Instrument;

use crate::error::{BuildError, io};
use crate::schema_bundle::{EXTENSIONS, Reads, is_relative, read_files, relative};
use crate::web::describe;

const ENTRY: &str = "virtual:ferrobase-manifest";
const ENTRY_RESOLVED: &str = "\0virtual:ferrobase-manifest";
/// The one package import that a manifest may use.
const BUILDER: &str = "@ferrobase/client/manifest";

/// A text as a JSON string literal, so that a path enters the code of the entry as data.
fn json_string(text: &str, file: &str) -> Result<String, BuildError> {
    serde_json::to_string(text).map_err(|error| BuildError::ManifestBundle { file: file.to_string(), reasons: vec![error.to_string()] })
}

/// The entry: its default export, the manifest, is the value of the script.
fn entry_code(file: &Path, name: &str) -> Result<String, BuildError> {
    Ok(format!("import manifest from {}\nexport default manifest\n", json_string(&file.display().to_string(), name)?))
}

#[derive(Debug)]
struct ManifestPlugin {
    app: PathBuf,
    /// The canonical package directory; a file in it may import only files in it and the builder.
    package: PathBuf,
    /// `manifest.ts`.
    file: PathBuf,
    entry_code: String,
    /// The directory of the resolved builder; the builder's own relative imports stay in it.
    builder_dir: Mutex<Option<PathBuf>>,
    /// The imports that were refused, as (file relative to the app, import text).
    refused: Arc<Mutex<Vec<(String, String)>>>,
    /// What the bundle read (`read_files`).
    reads: Arc<Reads>,
}

impl ManifestPlugin {
    fn refuse(&self, importer: &str, specifier: &str) -> anyhow::Error {
        let file = relative(&self.app, Path::new(importer));
        let line = format!("{file} imports \"{specifier}\"");
        self.refused.lock().unwrap_or_else(PoisonError::into_inner).push((file, specifier.to_string()));
        anyhow::anyhow!(line)
    }

    /// The directory that the imports of `importer` must stay in: the package, or the builder's directory.
    fn root_of(&self, importer: &Path) -> Option<PathBuf> {
        if importer.starts_with(&self.package) {
            return Some(self.package.clone());
        }
        let builder_dir = self.builder_dir.lock().unwrap_or_else(PoisonError::into_inner).clone();
        builder_dir.filter(|dir| importer.starts_with(dir))
    }
}

impl Plugin for ManifestPlugin {
    fn name(&self) -> Cow<'static, str> {
        "ferrobase:manifest-bundle".into()
    }

    async fn resolve_id(&self, ctx: &PluginContext, args: &HookResolveIdArgs<'_>) -> HookResolveIdReturn {
        if args.specifier == ENTRY {
            return Ok(Some(HookResolveIdOutput::from_id(ENTRY_RESOLVED)));
        }
        let importer = match args.importer {
            None | Some(ENTRY_RESOLVED) => self.file.display().to_string(),
            Some(importer) => importer.to_string(),
        };
        // The entry's own import of `manifest.ts`, by its absolute path.
        if args.importer == Some(ENTRY_RESOLVED) && Path::new(args.specifier) == self.file {
            return Ok(None);
        }
        if args.kind.is_dynamic() {
            return Err(self.refuse(&importer, args.specifier));
        }
        let options = PluginContextResolveOptions { import_kind: args.kind, skip_self: true, ..Default::default() };
        if args.specifier == BUILDER {
            let file = self.file.display().to_string();
            let resolved = ctx.resolve(args.specifier, Some(&file), Some(options)).await?.map_err(|_| self.refuse(&file, BUILDER))?;
            let builder_dir = Path::new(resolved.id.as_str()).parent().map(Path::to_path_buf);
            *self.builder_dir.lock().unwrap_or_else(PoisonError::into_inner) = builder_dir;
            return Ok(Some(HookResolveIdOutput::from_id(resolved.id.as_str())));
        }
        let Some(root) = self.root_of(Path::new(&importer)) else {
            return Err(self.refuse(&importer, args.specifier));
        };
        let Ok(resolved) = ctx.resolve(args.specifier, Some(&importer), Some(options)).await? else {
            if !is_relative(args.specifier) {
                return Err(self.refuse(&importer, args.specifier));
            }
            // A relative path that does not resolve is left to Rolldown, which reports it as an unresolved import.
            let resolver = ctx.resolver().clone_default_resolver();
            self.reads.missing_import(Some(&importer), args.specifier, resolver.options());
            return Ok(None);
        };
        if !Path::new(resolved.id.as_str()).starts_with(&root) {
            return Err(self.refuse(&importer, args.specifier));
        }
        Ok(Some(HookResolveIdOutput::from_id(resolved.id.as_str())))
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

/// Bundles `packages/<directory>/manifest.ts` of `app` for the pure evaluation: the entry is
/// `import manifest from "<file>"; export default manifest`. The file can import only `@ferrobase/client/manifest` and
/// files under `packages/<directory>/` (ruling 9 of plan 4a-1). Also gives each file that the build read (canonical,
/// sorted), also when it fails: the dev session watches them, so that their fix builds the bundle again.
///
/// # Errors
/// `BuildError::ManifestImport` for another import (the importer is named relative to the app);
/// `BuildError::ManifestBundle` for a missing file, a syntax error, or an import that is not found.
pub async fn build_manifest_bundle_with_files(app: &Path, directory: &str) -> (Result<String, BuildError>, Vec<PathBuf>) {
    let span =
        tracing::info_span!("manifest_bundle", package = directory, duration_ms = tracing::field::Empty, size = tracing::field::Empty);
    let started = std::time::Instant::now();
    let (result, files) = build_in_span(app, directory).instrument(span.clone()).await;
    span.record("duration_ms", u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    if let Ok(bundle) = &result {
        span.record("size", bundle.len());
    }
    (result, files)
}

async fn build_in_span(app: &Path, directory: &str) -> (Result<String, BuildError>, Vec<PathBuf>) {
    let app = match app.canonicalize() {
        Ok(app) => app,
        Err(source) => return (Err(BuildError::AppDir { path: app.to_path_buf(), source }), Vec::new()),
    };
    // A package directory that is a link counts by its target: the check of the imports compares real paths.
    let linked = app.join("packages").join(directory);
    let package = linked.canonicalize().unwrap_or(linked);
    let file = package.join("manifest.ts");
    let reads = Arc::new(Reads::default());
    let mut watched = Vec::new();
    let result = bundle_file(&app, &package, &file, &reads, &mut watched).await;
    (result, read_files(&app, &reads, &watched))
}

/// One line for a diagnostic. A missing export of the entry is a missing default export of `manifest.ts`; the entry is
/// not a file, so its own name would not help.
fn explain(diagnostic: &rolldown_error::BuildDiagnostic, app: &Path) -> String {
    let line = describe(diagnostic, app);
    if diagnostic.kind().to_string() == "MISSING_EXPORT" && diagnostic.id().as_deref() == Some(ENTRY_RESOLVED) {
        return "the file has no default export: write `export default defineManifest({ ... })`".into();
    }
    line
}

/// The bundle of `build_in_span`. The plugin records what it read in `reads`, and `watched` gets the files that Rolldown
/// watches for the bundle, also when it fails.
async fn bundle_file(app: &Path, package: &Path, file: &Path, reads: &Arc<Reads>, watched: &mut Vec<String>) -> Result<String, BuildError> {
    let name = relative(app, file);
    let failure = |reasons: Vec<String>| BuildError::ManifestBundle { file: name.clone(), reasons };
    if !file.is_file() {
        return Err(failure(vec!["the file does not exist".into()]));
    }
    let out = tempfile::tempdir().map_err(io("create", std::env::temp_dir()))?;
    let options = BundlerOptions {
        input: Some(vec![InputItem { name: Some("manifest".into()), import: ENTRY.into() }]),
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
        // As for the schema bundle: keep an unused value import, so that a wrong path in it fails.
        transform: Some(BundlerTransformOptions {
            typescript: Some(rolldown::TypeScriptOptions { only_remove_type_imports: Some(true), ..Default::default() }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let refused = Arc::new(Mutex::new(Vec::new()));
    let plugin = ManifestPlugin {
        app: app.to_path_buf(),
        entry_code: entry_code(file, &name)?,
        package: package.to_path_buf(),
        file: file.to_path_buf(),
        builder_dir: Mutex::new(None),
        refused: refused.clone(),
        reads: reads.clone(),
    };
    let mut bundler = Bundler::with_plugins(options, vec![Arc::new(Pluginable::new(plugin))]).map_err(BuildError::Bundler)?;
    let written = bundler.write().await;
    watched.extend(bundler.watch_files().iter().map(|id| id.to_string()));
    let output = match written {
        Ok(output) => output,
        Err(errors) => {
            // Rolldown resolves in parallel: the first refusal in name order is the one that is reported.
            let mut refused = std::mem::take(&mut *refused.lock().unwrap_or_else(PoisonError::into_inner));
            refused.sort();
            if let Some((file, import)) = refused.into_iter().next() {
                return Err(BuildError::ManifestImport { file, import });
            }
            return Err(failure(errors.into_vec().iter().map(|d| explain(d, app)).collect()));
        }
    };
    let fatal: Vec<String> = output
        .warnings
        .iter()
        .filter(|w| matches!(w.kind().to_string().as_str(), "UNRESOLVED_IMPORT" | "MISSING_EXPORT"))
        .map(|w| explain(w, app))
        .collect();
    if !fatal.is_empty() {
        return Err(failure(fatal));
    }
    let script = out.path().join("manifest.js");
    std::fs::read_to_string(&script).map_err(io("read", script))
}
