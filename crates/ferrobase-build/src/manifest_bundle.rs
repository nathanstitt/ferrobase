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
        HookUsage, Plugin, PluginContext, SharedLoadPluginContext,
    },
};
use tracing::Instrument;

use crate::error::{BuildError, io};
use crate::package_files::{Refusal, is_package_directory, resolve_in_root};
use crate::schema_bundle::{EXTENSIONS, Reads, read_files, relative};
use crate::web::describe;

const ENTRY: &str = "virtual:ferrobase-manifest";
const ENTRY_RESOLVED: &str = "\0virtual:ferrobase-manifest";
/// The one package import that a manifest may use.
const BUILDER: &str = "@ferrobase/client/manifest";
const BUILDER_RESOLVED: &str = "\0ferrobase:client-manifest";
/// `@ferrobase/client/manifest`, which ferrobase itself supplies (`client/src/manifest.ts` has its types). A test of this
/// crate checks that the function is the one of that file.
const BUILDER_CODE: &str = "export function defineManifest(manifest) {\n    return manifest\n}\n";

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
    /// The imports that were refused, as (file relative to the app, import text).
    refused: Arc<Mutex<Vec<(String, String)>>>,
    /// The paths in the package of the files that are links to a file outside it.
    outside: Arc<Mutex<Vec<String>>>,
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
        // The builder is part of ferrobase: no file of the app or of `node_modules` takes its place.
        if args.specifier == BUILDER {
            return Ok(Some(HookResolveIdOutput::from_id(BUILDER_RESOLVED)));
        }
        if !Path::new(&importer).starts_with(&self.package) {
            return Err(self.refuse(&importer, args.specifier));
        }
        match resolve_in_root(ctx, args, &importer, &self.package, &self.reads).await? {
            Ok(resolved) => Ok(resolved),
            Err(Refusal::Import { importer, import }) => Err(self.refuse(&importer, &import)),
            Err(Refusal::Outside { file }) => {
                self.outside.lock().unwrap_or_else(PoisonError::into_inner).push(file.clone());
                Err(anyhow::anyhow!("{file} is a link to a file outside the package"))
            }
        }
    }

    async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
        match args.id {
            ENTRY_RESOLVED => Ok(Some(HookLoadOutput { code: self.entry_code.clone().into(), ..Default::default() })),
            BUILDER_RESOLVED => Ok(Some(HookLoadOutput { code: BUILDER_CODE.into(), ..Default::default() })),
            id => {
                self.reads.load(id);
                Ok(None)
            }
        }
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
    if !is_package_directory(directory) {
        let shown: String = directory.chars().take(40).flat_map(char::escape_debug).collect();
        let reasons = vec!["the package directory name must match ^[a-z][a-z0-9]{0,31}$".to_string()];
        return (Err(BuildError::ManifestBundle { file: format!("packages/{shown}/manifest.ts"), reasons }), Vec::new());
    }
    // A package directory that is a link counts by its target: the check of the imports compares real paths.
    let linked = app.join("packages").join(directory);
    let package = linked.canonicalize().unwrap_or(linked);
    let file = package.join("manifest.ts");
    let reads = Arc::new(Reads::default());
    let mut watched = Vec::new();
    let result = bundle_file(&app, directory, &package, &file, &reads, &mut watched).await;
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
async fn bundle_file(
    app: &Path,
    directory: &str,
    package: &Path,
    linked_file: &Path,
    reads: &Arc<Reads>,
    watched: &mut Vec<String>,
) -> Result<String, BuildError> {
    let name = relative(app, linked_file);
    let failure = |reasons: Vec<String>| BuildError::ManifestBundle { file: name.clone(), reasons };
    if !linked_file.is_file() {
        return Err(failure(vec!["the file does not exist".into()]));
    }
    // The file that is read is the one that its links lead to, and it lies in the package.
    let file = linked_file.canonicalize().map_err(io("read", linked_file))?;
    if !file.starts_with(package) {
        return Err(BuildError::PackageFileOutside { package: directory.to_string(), file: "manifest.ts".to_string() });
    }
    let file = file.as_path();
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
    let outside = Arc::new(Mutex::new(Vec::<String>::new()));
    let plugin = ManifestPlugin {
        app: app.to_path_buf(),
        entry_code: entry_code(file, &name)?,
        package: package.to_path_buf(),
        file: file.to_path_buf(),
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
            // Rolldown resolves in parallel: the first refusal in name order is the one that is reported.
            let mut refused = std::mem::take(&mut *refused.lock().unwrap_or_else(PoisonError::into_inner));
            refused.sort();
            if let Some((file, import)) = refused.into_iter().next() {
                return Err(BuildError::ManifestImport { file, import });
            }
            let mut outside = std::mem::take(&mut *outside.lock().unwrap_or_else(PoisonError::into_inner));
            outside.sort();
            if let Some(file) = outside.into_iter().next() {
                return Err(BuildError::PackageFileOutside { package: directory.to_string(), file });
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
