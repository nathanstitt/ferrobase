//! The bundle of a package's `manifest.ts`: what it may import, and its value in the pure context of `ferrobase-js`.
use std::path::{Path, PathBuf};
use std::time::Duration;

use ferrobase_build::{BuildError, build_manifest_bundle_with_files};
use ferrobase_js::evaluate_pure;

const LIMIT: Duration = Duration::from_secs(5);

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// An app in a private temporary directory whose `node_modules/@ferrobase/client` links to the client of the repository.
fn app() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    std::fs::create_dir_all(dir.path().join("node_modules/@ferrobase")).unwrap();
    std::os::unix::fs::symlink(repo().join("client"), dir.path().join("node_modules/@ferrobase/client")).unwrap();
    dir
}

fn write(app: &Path, relative: &str, text: &str) {
    let file = app.join(relative);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

const DEFINE: &str = "import { defineManifest } from '@ferrobase/client/manifest'\n";
const PARTS: &str = "export const description = 'Customers.'\n";

/// An app with the package `crm` whose `manifest.ts` is `source`, and its `parts.ts`.
fn app_with_manifest(source: &str) -> tempfile::TempDir {
    let app = app();
    write(app.path(), "packages/crm/manifest.ts", source);
    write(app.path(), "packages/crm/parts.ts", PARTS);
    app
}

fn manifest(import: &str) -> String {
    format!(
        "{DEFINE}{import}\nexport default defineManifest({{ name: 'crm', version: '1.0.0', description: 'x', peerVersions: {{ ferrobase: '*' }} }})\n"
    )
}

#[tokio::test]
async fn a_manifest_with_a_file_of_its_package_bundles_and_evaluates_to_its_json() {
    let app = app_with_manifest(&format!(
        "{DEFINE}import {{ description }} from './parts'\nexport default defineManifest({{ name: 'crm', version: '1.0.0', description, peerVersions: {{ ferrobase: '>=0.1' }} }})\n"
    ));
    let (bundle, files) = build_manifest_bundle_with_files(app.path(), "crm").await;
    let bundle = bundle.unwrap();
    assert!(!bundle.contains("import "), "the bundle must have no import left");
    assert_eq!(
        evaluate_pure(&bundle, LIMIT).unwrap(),
        r#"{"name":"crm","version":"1.0.0","description":"Customers.","peerVersions":{"ferrobase":">=0.1"}}"#
    );
    let canonical = app.path().canonicalize().unwrap();
    assert!(files.contains(&canonical.join("packages/crm/manifest.ts")), "{files:#?}");
    assert!(files.contains(&canonical.join("packages/crm/parts.ts")), "{files:#?}");
}

#[tokio::test]
async fn a_file_of_another_package_is_refused_and_the_same_import_of_its_own_package_passes() {
    let app = app_with_manifest(&manifest("import '../crm/parts'"));
    assert!(build_manifest_bundle_with_files(app.path(), "crm").await.0.is_ok());

    let app = app_with_manifest(&manifest("import '../notes/manifest.ts'"));
    write(app.path(), "packages/notes/manifest.ts", &manifest(""));
    let (result, files) = build_manifest_bundle_with_files(app.path(), "crm").await;
    match result.unwrap_err() {
        BuildError::ManifestImport { file, import } => {
            assert_eq!((file.as_str(), import.as_str()), ("packages/crm/manifest.ts", "../notes/manifest.ts"));
        }
        other => panic!("{other:#}"),
    }
    assert!(!files.is_empty());
}

#[tokio::test]
async fn a_package_that_is_not_the_builder_is_refused_with_the_importer_named() {
    let app = app_with_manifest(&manifest("import 'lodash'"));
    write(app.path(), "node_modules/lodash/index.js", "export default 1\n");
    write(app.path(), "node_modules/lodash/package.json", "{\"name\":\"lodash\",\"main\":\"index.js\"}\n");
    let error = build_manifest_bundle_with_files(app.path(), "crm").await.0.unwrap_err();
    assert!(
        matches!(&error, BuildError::ManifestImport { file, import } if file == "packages/crm/manifest.ts" && import == "lodash"),
        "{error:#}"
    );
    assert!(error.to_string().starts_with("manifest_import: packages/crm/manifest.ts imports \"lodash\""), "{error}");

    // The same package, not installed.
    let app = app_with_manifest(&manifest("import 'left-pad'"));
    let error = build_manifest_bundle_with_files(app.path(), "crm").await.0.unwrap_err();
    assert!(matches!(&error, BuildError::ManifestImport { import, .. } if import == "left-pad"), "{error:#}");
}

#[tokio::test]
async fn a_node_module_a_dynamic_import_and_a_link_out_of_the_package_are_refused() {
    let app = app_with_manifest(&manifest("import 'node:fs'"));
    let error = build_manifest_bundle_with_files(app.path(), "crm").await.0.unwrap_err();
    assert!(matches!(&error, BuildError::ManifestImport { import, .. } if import == "node:fs"), "{error:#}");

    let app = app_with_manifest(&manifest("const later = () => import('./parts')\nlater()"));
    let error = build_manifest_bundle_with_files(app.path(), "crm").await.0.unwrap_err();
    assert!(matches!(&error, BuildError::ManifestImport { import, .. } if import == "./parts"), "{error:#}");

    let app = app_with_manifest(&manifest("import './out'"));
    write(app.path(), "secret.ts", "export const x = 1\n");
    std::os::unix::fs::symlink(app.path().join("secret.ts"), app.path().join("packages/crm/out.ts")).unwrap();
    let error = build_manifest_bundle_with_files(app.path(), "crm").await.0.unwrap_err();
    assert!(matches!(&error, BuildError::ManifestImport { import, .. } if import == "./out"), "{error:#}");
}

#[tokio::test]
async fn a_syntax_error_and_a_missing_file_are_named_with_the_manifest_file() {
    let app = app_with_manifest(&format!("{DEFINE}export default defineManifest({{ \n"));
    let (result, files) = build_manifest_bundle_with_files(app.path(), "crm").await;
    let error = result.unwrap_err();
    assert!(matches!(&error, BuildError::ManifestBundle { file, .. } if file == "packages/crm/manifest.ts"), "{error:#}");
    assert!(!files.is_empty());

    let app = app_with_manifest(&manifest("import './nothing'"));
    let error = build_manifest_bundle_with_files(app.path(), "crm").await.0.unwrap_err();
    assert!(matches!(&error, BuildError::ManifestBundle { reasons, .. } if reasons.iter().any(|r| r.contains("nothing"))), "{error:#}");

    let empty = self::app();
    let error = build_manifest_bundle_with_files(empty.path(), "crm").await.0.unwrap_err();
    assert!(error.to_string().contains("packages/crm/manifest.ts") && error.to_string().contains("does not exist"), "{error:#}");
}
