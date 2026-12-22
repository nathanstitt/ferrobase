//! The manifest of a package: `packages/<directory>/manifest.ts`, bundled, evaluated in the pure context and validated.
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use anyhow::Context;
use ferrobase_build::BuildError;
use ferrobase_packages::manifest::{CompiledManifest, ManifestError, compile_js};

/// The longest text of an evaluation error that a message repeats.
const MAX_MESSAGE_CHARS: usize = 120;

/// The longest package name that an error of [`load_manifest_dir`] repeats: an npm name has up to 214 bytes; a
/// directory name is cut at 40 characters, as before.
const MAX_PACKAGE_CHARS: usize = 214;

/// Bundles, evaluates and validates `packages/<directory>/manifest.ts`. `read` gets each file that the bundle read. A
/// missing file is `manifest_missing`; an evaluation that throws or is not pure is `manifest_eval`; a refused import is
/// `manifest_import`; a file that is a link to a file outside the package is `manifest_path`; a bundle that does not build
/// (a syntax error, an import that is not found) is `manifest_bundle_failed`; a directory name that is not one path part
/// of the form of a package name is `manifest_name`, checked before any path is joined; else the errors of `compile_js`.
/// Each error names the file relative to the app.
///
/// The evaluation runs in the pure context of `ferrobase_js::evaluate_pure`: no clock, no random source, no I/O, a memory
/// limit and the load time limit.
///
/// # Errors
/// The `ManifestError` (in the chain of the `anyhow::Error`), with the codes above.
pub async fn load_manifest(app: &Path, directory: &str, read: &mut BTreeSet<PathBuf>) -> anyhow::Result<CompiledManifest> {
    let file = format!("packages/{directory}/manifest.ts");
    let package_dir = app.join("packages").join(directory);
    let error = |code: &'static str, message: String| {
        anyhow::Error::new(ManifestError {
            code,
            package: directory.to_string(),
            file: file.clone(),
            field: String::new(),
            message: clip(&message),
        })
    };
    // Nothing of `directory` is joined to a path before it is one normal path part of the form of a package name.
    if !ferrobase_build::is_package_directory(directory) {
        let shown: String = directory.chars().take(40).flat_map(char::escape_debug).collect();
        return Err(anyhow::Error::new(ManifestError {
            code: "manifest_name",
            package: shown.clone(),
            file: format!("packages/{shown}/manifest.ts"),
            field: String::new(),
            message: "the directory of a package must match ^[a-z][a-z0-9]{0,31}$".to_string(),
        }));
    }
    // `is_file` follows a link; a directory or a missing file is no manifest.
    if !package_dir.join("manifest.ts").is_file() {
        return Err(error("manifest_missing", "the package has no manifest.ts".into()));
    }
    let (bundle, files) = ferrobase_build::build_manifest_bundle_with_files(app, directory).await;
    read.extend(files);
    let bundle = match bundle {
        Ok(bundle) => bundle,
        Err(BuildError::ManifestImport { file: importer, import }) => {
            return Err(error(
                "manifest_import",
                format!("{importer} imports \"{import}\"; a manifest can import only @ferrobase/client/manifest and files of its package"),
            ));
        }
        Err(BuildError::PackageFileOutside { package, file: inside }) => {
            // The message is the fixed one of the build error; the field is the path in the package.
            let message = BuildError::PackageFileOutside { package, file: inside.clone() }.to_string();
            return Err(anyhow::Error::new(ManifestError {
                code: "manifest_path",
                package: directory.to_string(),
                file: file.clone(),
                field: clip(&inside),
                message: clip(&message),
            }));
        }
        Err(BuildError::ManifestBundle { reasons, .. }) => return Err(error("manifest_bundle_failed", reasons.join("; "))),
        Err(other) => return Err(anyhow::Error::new(other_build_error(directory, &file, &other))),
    };
    // QuickJS blocks for up to the load limit; keep it off the async worker threads.
    let evaluated = ferrobase_log::spawn_blocking(move || ferrobase_js::evaluate_pure(&bundle, ferrobase_js::LOAD_LIMIT))
        .await
        .context("the manifest evaluation thread panicked")?;
    // `evaluate_pure` words its messages for schemas.
    let json =
        evaluated.map_err(|failure| error("manifest_eval", failure.to_string().replace("a schema must be", "a manifest must be")))?;
    Ok(compile_js(&package_dir, directory, &json)?)
}

/// Bundles, evaluates and validates the `manifest.ts` of the package directory `package_dir`, which can be outside the app
/// (a local operator package, ruling 4 of plan 4c). The name of the package is the `name` of the manifest, not the name of
/// the directory; `@ferrobase/client/manifest` is resolved through the `node_modules` of `app`.
///
/// # Errors
/// `manifest_missing` when the directory has no `manifest.ts`; `manifest_bundle_failed` when it does not build;
/// `manifest_eval` when it throws; `manifest_name` when its `name` is not a package name; the errors of `compile_js`.
pub async fn load_manifest_at(app: &Path, package_dir: &Path) -> anyhow::Result<CompiledManifest> {
    let file = format!("{}/manifest.ts", package_dir.display());
    load_labeled(app, package_dir, &file, None).await
}

/// As [`load_manifest_at`], for a package directory that the caller names with `package` (the name that the errors
/// give, for example the npm name `@acme/crm`) and `label` (the file that the errors name, for example
/// `node_modules/@acme/crm/manifest.ts`): an npm package of the base set or of the module tree (plan 4g). The name
/// check of `compile_js` uses the manifest's own name.
///
/// # Errors
/// As [`load_manifest_at`]; each `ManifestError` names `package` and `label`.
pub async fn load_manifest_dir(app: &Path, dir: &Path, package: &str, label: &str) -> anyhow::Result<CompiledManifest> {
    load_labeled(app, dir, label, Some(package)).await
}

/// The load of [`load_manifest_at`] and [`load_manifest_dir`]: `file` is the file that the errors of the load name, and
/// `package` the package that they name (`None`: the name of the directory). With a `package`, the errors of
/// `compile_js` name both too (else they keep their `packages/<name>/manifest.ts` and the manifest's name).
async fn load_labeled(app: &Path, package_dir: &Path, file: &str, package: Option<&str>) -> anyhow::Result<CompiledManifest> {
    let (label, limit) = match package {
        Some(package) => (package.to_string(), MAX_PACKAGE_CHARS),
        None => (package_dir.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(), 40),
    };
    let label: String = label.chars().take(limit).flat_map(char::escape_debug).collect();
    let file = file.to_string();
    let error = |code: &'static str, message: String| {
        anyhow::Error::new(ManifestError {
            code,
            package: label.clone(),
            file: file.clone(),
            field: String::new(),
            message: clip(&message),
        })
    };
    if !package_dir.join("manifest.ts").is_file() {
        return Err(error("manifest_missing", "the package has no manifest.ts".into()));
    }
    let bundle = ferrobase_build::build_manifest_bundle_in(app, &label, package_dir)
        .await
        .map_err(|failure| error("manifest_bundle_failed", failure.to_string()))?;
    let evaluated = ferrobase_log::spawn_blocking(move || ferrobase_js::evaluate_pure(&bundle, ferrobase_js::LOAD_LIMIT))
        .await
        .context("the manifest evaluation thread panicked")?;
    let json =
        evaluated.map_err(|failure| error("manifest_eval", failure.to_string().replace("a schema must be", "a manifest must be")))?;
    let name = serde_json::from_str::<serde_json::Value>(&json)
        .ok()
        .and_then(|value| value.get("name").and_then(serde_json::Value::as_str).map(str::to_string))
        .filter(|name| ferrobase_build::is_package_directory(name))
        .ok_or_else(|| error("manifest_name", "the manifest has no name of the form ^[a-z][a-z0-9]{0,31}$".into()))?;
    compile_js(package_dir, &name, &json).map_err(|mut failure| {
        if package.is_some() {
            failure.file.clone_from(&file);
            failure.package.clone_from(&label);
        }
        anyhow::Error::new(failure)
    })
}

/// A build error that has no code of its own (the app directory, a file operation, the bundler options): the manifest did
/// not build.
fn other_build_error(directory: &str, file: &str, error: &BuildError) -> ManifestError {
    let cause = std::error::Error::source(error).map(|source| format!(": {source}")).unwrap_or_default();
    ManifestError {
        code: "manifest_bundle_failed",
        package: directory.to_string(),
        file: file.to_string(),
        field: String::new(),
        message: clip(&format!("{error}{cause}")),
    }
}

/// The first `MAX_MESSAGE_CHARS` characters of `text`, with `...` when it is longer.
fn clip(text: &str) -> String {
    match text.char_indices().nth(MAX_MESSAGE_CHARS) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use ferrobase_packages::manifest::ManifestError;

    use super::*;

    /// An app in a private temporary directory whose `node_modules/@ferrobase/client` links to the client of the repository.
    fn app() -> tempfile::TempDir {
        let dir = ferrobase_testlog::private_tempdir();
        std::fs::set_permissions(dir.path(), std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        let client = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../client").canonicalize().unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules/@ferrobase")).unwrap();
        std::os::unix::fs::symlink(client, dir.path().join("node_modules/@ferrobase/client")).unwrap();
        dir
    }

    fn write(app: &Path, relative: &str, text: &str) {
        let file = app.join(relative);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    /// The manifest error in the chain of `error`.
    fn manifest_error(error: &anyhow::Error) -> &ManifestError {
        error.chain().find_map(|cause| cause.downcast_ref::<ManifestError>()).unwrap_or_else(|| panic!("no ManifestError in {error:#}"))
    }

    async fn load(app: &Path) -> (anyhow::Result<CompiledManifest>, BTreeSet<PathBuf>) {
        let mut read = BTreeSet::new();
        let result = load_manifest(app, "crm", &mut read).await;
        (result, read)
    }

    fn manifest_with(description: &str) -> String {
        format!(
            "import {{ defineManifest }} from '@ferrobase/client/manifest'\nexport default defineManifest({{ name: 'crm', version: '1.0.0', description: {description}, peerVersions: {{ ferrobase: '*' }} }})\n"
        )
    }

    /// The manifest of spec 5.1.
    const SPEC_MANIFEST: &str = "import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'crm',
    version: '1.4.0',
    description: 'Contacts and deals for the org',
    peerVersions: { ferrobase: '>=0.9 <0.11', mail: '^1.2', calendar: '^2' },
    optionalPeers: ['calendar'],
    schema: 'schema.ts',
    server: 'server/index.ts',
    seed: 'seed.ts',
    config: { syncDays: { type: 'int', default: 30, description: 'Days of mail to link to deals' } },
    secrets: { apiKey: { description: 'Key of the enrichment service' } },
    capabilities: { fetch: ['api.example.com'], sql: true },
    client: {
        routes: 'routes',
        nav: { label: 'CRM', icon: 'users', order: 20 },
        settings: [{ id: 'general', label: 'General', component: 'settings/general' }],
        help: 'help',
    },
    nativeModules: [],
})
";

    #[tokio::test]
    async fn the_manifest_of_the_spec_loads_with_its_files() {
        let app = app();
        write(app.path(), "packages/crm/manifest.ts", SPEC_MANIFEST);
        for file in ["schema.ts", "server/index.ts", "seed.ts", "routes/index.tsx", "help/start.md", "migrations/.keep"] {
            write(app.path(), &format!("packages/crm/{file}"), "\n");
        }
        let (result, read) = load(app.path()).await;
        let compiled = result.unwrap();
        assert_eq!(compiled.name, "crm");
        assert_eq!(compiled.version, "1.4.0");
        assert_eq!(compiled.optional_peers, ["calendar"]);
        assert_eq!(compiled.server.as_deref(), Some("server/index.ts"));
        assert!(read.contains(&app.path().canonicalize().unwrap().join("packages/crm/manifest.ts")), "{read:#?}");
    }

    #[tokio::test]
    async fn a_manifest_with_peer_sources_loads() {
        let app = app();
        let with_sources = SPEC_MANIFEST.replace(
            "optionalPeers: ['calendar'],",
            "optionalPeers: ['calendar'],\n    peerSources: { calendar: '@acme/ferrobase-calendar' },",
        );
        assert_ne!(with_sources, SPEC_MANIFEST);
        write(app.path(), "packages/crm/manifest.ts", &with_sources);
        for file in ["schema.ts", "server/index.ts", "seed.ts", "routes/index.tsx", "help/start.md", "migrations/.keep"] {
            write(app.path(), &format!("packages/crm/{file}"), "\n");
        }
        let (result, _read) = load(app.path()).await;
        let compiled = result.unwrap();
        assert_eq!(compiled.peer_sources.get("calendar").map(String::as_str), Some("@acme/ferrobase-calendar"));
    }

    #[tokio::test]
    async fn a_manifest_that_reads_the_clock_is_manifest_eval_and_the_same_manifest_without_it_loads() {
        let app = app();
        write(app.path(), "packages/crm/manifest.ts", &manifest_with("'Customers.'"));
        assert_eq!(load(app.path()).await.0.unwrap().description, "Customers.");

        write(app.path(), "packages/crm/manifest.ts", &manifest_with("String(Date.now())"));
        let (result, read) = load(app.path()).await;
        let error = result.unwrap_err();
        let found = manifest_error(&error);
        assert_eq!((found.code, found.package.as_str(), found.file.as_str()), ("manifest_eval", "crm", "packages/crm/manifest.ts"));
        assert!(found.message.contains("must be pure"), "{found:?}");
        assert!(!found.message.contains("schema"), "{found:?}");
        assert!(!read.is_empty());
    }

    #[tokio::test]
    async fn a_manifest_that_throws_is_manifest_eval_with_the_thrown_text() {
        let app = app();
        write(app.path(), "packages/crm/manifest.ts", "throw new Error('no manifest today')\nexport default {}\n");
        let error = load(app.path()).await.0.unwrap_err();
        let found = manifest_error(&error);
        assert_eq!(found.code, "manifest_eval");
        assert!(found.message.contains("no manifest today"), "{found:?}");
    }

    #[tokio::test]
    async fn a_missing_manifest_is_manifest_missing_also_when_manifest_ts_is_a_directory() {
        let app = app();
        std::fs::create_dir_all(app.path().join("packages/crm")).unwrap();
        let error = load(app.path()).await.0.unwrap_err();
        let found = manifest_error(&error);
        assert_eq!((found.code, found.file.as_str()), ("manifest_missing", "packages/crm/manifest.ts"));

        std::fs::create_dir_all(app.path().join("packages/crm/manifest.ts")).unwrap();
        let error = load(app.path()).await.0.unwrap_err();
        assert_eq!(manifest_error(&error).code, "manifest_missing");
    }

    #[tokio::test]
    async fn an_import_of_another_package_is_manifest_import_and_a_value_that_is_wrong_is_the_error_of_compile_js() {
        let app = app();
        write(app.path(), "packages/notes/manifest.ts", &manifest_with("'x'"));
        write(
            app.path(),
            "packages/crm/manifest.ts",
            &format!("import other from '../notes/manifest.ts'\n{}", manifest_with("other.description")),
        );
        let error = load(app.path()).await.0.unwrap_err();
        let found = manifest_error(&error);
        assert_eq!((found.code, found.file.as_str()), ("manifest_import", "packages/crm/manifest.ts"));
        assert!(found.message.contains("../notes/manifest.ts"), "{found:?}");

        write(app.path(), "packages/crm/manifest.ts", &manifest_with("''"));
        let error = load(app.path()).await.0.unwrap_err();
        assert_eq!(manifest_error(&error).code, "manifest_description");
    }

    #[tokio::test]
    async fn a_syntax_error_is_manifest_bundle_failed_and_names_the_manifest_file() {
        let app = app();
        write(app.path(), "packages/crm/manifest.ts", "export default {\n");
        let error = load(app.path()).await.0.unwrap_err();
        let found = manifest_error(&error);
        assert_eq!(
            (found.code, found.package.as_str(), found.file.as_str()),
            ("manifest_bundle_failed", "crm", "packages/crm/manifest.ts")
        );
        assert!(!found.message.is_empty());
    }

    #[tokio::test]
    async fn a_link_out_of_the_package_is_manifest_path_with_the_package_relative_file() {
        let app = app();
        write(app.path(), "elsewhere/real.ts", &manifest_with("'x'"));
        std::fs::create_dir_all(app.path().join("packages/crm")).unwrap();
        std::os::unix::fs::symlink(app.path().join("elsewhere/real.ts"), app.path().join("packages/crm/manifest.ts")).unwrap();
        let (result, _read) = load(app.path()).await;
        let error = result.unwrap_err();
        let found = manifest_error(&error);
        assert_eq!((found.code, found.field.as_str()), ("manifest_path", "manifest.ts"));
        assert!(found.message.contains("packages/crm/manifest.ts is a link to a file outside the package"), "{found:?}");
    }

    #[tokio::test]
    async fn a_directory_that_is_not_a_package_name_is_manifest_name_before_any_path_is_joined() {
        let app = app();
        write(app.path(), "manifest.ts", &manifest_with("'x'"));
        for directory in ["..", ".", "", "a/b", "../crm", "Crm"] {
            let mut read = BTreeSet::new();
            let error = load_manifest(app.path(), directory, &mut read).await.unwrap_err();
            assert_eq!(manifest_error(&error).code, "manifest_name", "{directory:?}");
            assert!(read.is_empty(), "{directory:?}: {read:?}");
        }
    }

    /// A build error with no code of its own is a `manifest_bundle_failed` of the package, with the cause in its message.
    #[test]
    fn the_other_build_errors_have_a_code() {
        let gone = std::io::Error::new(std::io::ErrorKind::NotFound, "gone");
        let io = BuildError::Io { action: "create", path: PathBuf::from("/tmp/x"), source: gone };
        let app_dir = BuildError::AppDir { path: PathBuf::from("/nowhere"), source: std::io::Error::other("unreadable") };
        for (error, shown) in [(io, "cannot create /tmp/x"), (app_dir, "cannot read the app directory /nowhere")] {
            let found = other_build_error("crm", "packages/crm/manifest.ts", &error);
            assert_eq!(
                (found.code, found.package.as_str(), found.file.as_str()),
                ("manifest_bundle_failed", "crm", "packages/crm/manifest.ts")
            );
            assert!(found.message.contains(shown), "{found:?}");
        }
    }
}
