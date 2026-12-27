//! The base set of an app (plan 4a-1, Task 6): `App::load` reads `packages/*/manifest.ts`, checks the set and gives the
//! packages in dependency order.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. Test apps are `tempdir`s with mode 0700; the test waits
//! on the ready line of the server.
use crate::common;

use std::{os::unix::fs::PermissionsExt as _, path::Path};

use common::manifest::write_manifest;
use ferrobase::app::{App, PackageLoadFailed};
use ferrobase::core_package::ManagerRoles;
use ferrobase_packages::manifest::ManifestError;

/// The Rust packages of this binary: `fbtest` (the test binary has the feature).
fn rust() -> ferrobase_packages::rust_package::RustPackages {
    ferrobase::rust_packages::compiled_in().unwrap()
}

async fn names_of(app: &Path) -> Vec<String> {
    let app = App::load(app, &ManagerRoles::NONE, rust()).await.unwrap();
    app.packages.iter().map(|package| package.name.to_string()).collect()
}

async fn error_of(app: &Path) -> String {
    match App::load(app, &ManagerRoles::NONE, rust()).await {
        Ok(app) => panic!("the app loaded with {} packages", app.packages.len()),
        Err(error) => format!("{error:#}"),
    }
}

#[tokio::test]
async fn an_app_with_two_packages_loads_in_dependency_order() {
    let app = ferrobase_testlog::private_tempdir();
    write_manifest(app.path(), "notes", &[]);
    write_manifest(app.path(), "crm", &[("notes", "^1.0")]);
    assert_eq!(names_of(app.path()).await, ["notes", "crm"]);

    let renamed = ferrobase_testlog::private_tempdir();
    write_manifest(renamed.path(), "notes", &[]);
    write_manifest(renamed.path(), "acrm", &[("notes", "^1.0")]);
    assert_eq!(names_of(renamed.path()).await, ["notes", "acrm"]);
}

#[tokio::test]
async fn a_directory_with_no_manifest_stops() {
    let app = ferrobase_testlog::private_tempdir();
    std::fs::create_dir_all(app.path().join("packages/notes")).unwrap();
    std::fs::write(app.path().join("packages/notes/schema.ts"), "export default {}\n").unwrap();
    let message = error_of(app.path()).await;
    assert!(message.contains("manifest_missing") && message.contains("packages/notes"), "{message}");

    // The twin: the same directory with a manifest (and no schema, which needs the build tools of an installed app).
    std::fs::remove_file(app.path().join("packages/notes/schema.ts")).unwrap();
    write_manifest(app.path(), "notes", &[]);
    assert_eq!(names_of(app.path()).await, ["notes"]);
}

#[tokio::test]
async fn a_directory_that_is_not_a_package_name_is_manifest_name() {
    let app = ferrobase_testlog::private_tempdir();
    std::fs::create_dir_all(app.path().join("packages/my_notes")).unwrap();
    let message = error_of(app.path()).await;
    assert!(message.contains("manifest_name") && message.contains("my_notes"), "{message}");

    let reserved = ferrobase_testlog::private_tempdir();
    std::fs::create_dir_all(reserved.path().join("packages/app")).unwrap();
    let message = error_of(reserved.path()).await;
    assert!(message.contains("manifest_name") && message.contains("packages/app"), "{message}");
}

#[tokio::test]
async fn a_file_in_packages_is_ignored() {
    let app = ferrobase_testlog::private_tempdir();
    write_manifest(app.path(), "notes", &[]);
    std::fs::write(app.path().join("packages/README.md"), "ignored").unwrap();
    assert_eq!(names_of(app.path()).await, ["notes"]);
}

#[tokio::test]
async fn a_dot_directory_is_skipped() {
    let app = ferrobase_testlog::private_tempdir();
    write_manifest(app.path(), "notes", &[]);
    std::fs::create_dir_all(app.path().join("packages/.git")).unwrap();
    std::fs::create_dir_all(app.path().join("packages/.cache/inner")).unwrap();
    assert_eq!(names_of(app.path()).await, ["notes"]);
}

#[tokio::test]
async fn a_dangling_link_and_a_link_out_of_the_app_are_manifest_path() {
    let app = ferrobase_testlog::private_tempdir();
    write_manifest(app.path(), "notes", &[]);
    let link = app.path().join("packages/crm");
    std::os::unix::fs::symlink(app.path().join("gone"), &link).unwrap();
    let message = error_of(app.path()).await;
    assert!(message.contains("manifest_path") && message.contains("packages/crm"), "{message}");
    std::fs::remove_file(&link).unwrap();

    // A link to a directory that holds the app (or is the app) is a cycle.
    std::os::unix::fs::symlink(app.path().parent().unwrap(), &link).unwrap();
    let message = error_of(app.path()).await;
    assert!(message.contains("manifest_path") && message.contains("holds the app"), "{message}");
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(app.path(), &link).unwrap();
    let message = error_of(app.path()).await;
    assert!(message.contains("manifest_path") && message.contains("holds the app"), "{message}");
    std::fs::remove_file(&link).unwrap();

    // The twin: a link to a directory inside the app is a package.
    let inside = app.path().join("lib");
    write_manifest(&inside, "crm", &[]);
    std::os::unix::fs::symlink(inside.join("packages/crm"), &link).unwrap();
    assert_eq!(names_of(app.path()).await, ["crm", "notes"]);
}

/// A package directory may be a link to a directory anywhere (a sibling repository). Its files stay inside the
/// directory that the link leads to.
#[tokio::test]
async fn a_linked_package_directory_loads_and_its_files_stay_inside_it() {
    let app = ferrobase_testlog::private_tempdir();
    write_manifest(app.path(), "notes", &[]);
    let outside = ferrobase_testlog::private_tempdir();
    write_manifest(outside.path(), "crm", &[]);
    let link = app.path().join("packages/crm");
    std::os::unix::fs::symlink(outside.path().join("packages/crm"), &link).unwrap();
    assert_eq!(names_of(app.path()).await, ["crm", "notes"]);

    // A file of the package that links further out is refused, also when the package is linked.
    let elsewhere = ferrobase_testlog::private_tempdir();
    std::fs::write(elsewhere.path().join("helper.ts"), "export const description = 'x'\n").unwrap();
    std::os::unix::fs::symlink(elsewhere.path().join("helper.ts"), outside.path().join("packages/crm/helper.ts")).unwrap();
    std::fs::write(
        outside.path().join("packages/crm/manifest.ts"),
        "import { description } from './helper'\nexport default { name: 'crm', version: '1.0.0', description, peerVersions: { ferrobase: '*' } }\n",
    )
    .unwrap();
    let message = error_of(app.path()).await;
    assert!(message.contains("manifest_path") && message.contains("outside the package"), "{message}");

    // The twin: the same import of a real file loads.
    std::fs::remove_file(outside.path().join("packages/crm/helper.ts")).unwrap();
    std::fs::write(outside.path().join("packages/crm/helper.ts"), "export const description = 'x'\n").unwrap();
    assert_eq!(names_of(app.path()).await, ["crm", "notes"]);
}

/// The failures of the directories and manifests are listed together, in the order of the names, not of `read_dir`.
#[tokio::test]
async fn load_failures_are_listed_in_name_order() {
    let app = ferrobase_testlog::private_tempdir();
    for name in ["my_c", "my_a", "my_b", "notes"] {
        std::fs::create_dir_all(app.path().join("packages").join(name)).unwrap();
    }
    let error = App::load(app.path(), &ManagerRoles::NONE, rust()).await.err().unwrap();
    let failed = error.downcast_ref::<PackageLoadFailed>().unwrap_or_else(|| panic!("no PackageLoadFailed in {error:#}"));
    let listed: Vec<(&str, &str)> = failed.0.iter().map(|failure| (failure.package.as_str(), failure.code)).collect();
    assert_eq!(listed, [("my_a", "manifest_name"), ("my_b", "manifest_name"), ("my_c", "manifest_name"), ("notes", "manifest_missing")]);
}

#[tokio::test]
async fn ferrobase_packages_names_the_binary_or_a_later_source() {
    let app = ferrobase_testlog::private_tempdir();
    write_manifest(app.path(), "notes", &[]);
    // A bare name that the binary lacks.
    std::fs::write(app.path().join("package.json"), r#"{"ferrobase": {"packages": ["mail"]}}"#).unwrap();
    let message = error_of(app.path()).await;
    assert!(message.contains("package_unavailable"), "{message}");
    // An npm name that `node_modules` lacks (plan 4g, ruling 20).
    std::fs::write(app.path().join("package.json"), r#"{"ferrobase": {"packages": ["@acme/mail"]}}"#).unwrap();
    let message = error_of(app.path()).await;
    assert!(message.contains("npm_package_missing"), "{message}");
    let error = App::load(app.path(), &ManagerRoles::NONE, rust()).await.err().unwrap();
    let failed = error.downcast_ref::<PackageLoadFailed>().unwrap_or_else(|| panic!("no PackageLoadFailed in {error:#}"));
    let listed: Vec<(&str, &str)> = failed.0.iter().map(|failure| (failure.code, failure.file.as_str())).collect();
    assert_eq!(listed, [("npm_package_missing", "node_modules/@acme/mail/manifest.ts")]);
    // A name with `/` that is not an npm name is refused at `package.json`.
    std::fs::write(app.path().join("package.json"), r#"{"ferrobase": {"packages": ["@acme/../mail"]}}"#).unwrap();
    let error = App::load(app.path(), &ManagerRoles::NONE, rust()).await.err().unwrap();
    let typed =
        error.chain().find_map(|cause| cause.downcast_ref::<ManifestError>()).unwrap_or_else(|| panic!("no ManifestError in {error:#}"));
    assert_eq!((typed.code, typed.file.as_str(), typed.field.as_str()), ("npm_name", "package.json", "ferrobase.packages"));

    // The twin: a name of the binary installs the Rust package, in the order of the set.
    std::fs::write(app.path().join("package.json"), r#"{"ferrobase": {"packages": ["fbtest"]}}"#).unwrap();
    assert_eq!(names_of(app.path()).await, ["fbtest", "notes"]);

    // A value that is not a list of package names, and a list with an item that is not a text.
    for value in [r#""mail""#, r#"["fbtest", 3]"#, r#"{"mail": true}"#] {
        std::fs::write(app.path().join("package.json"), format!(r#"{{"ferrobase": {{"packages": {value}}}}}"#)).unwrap();
        let error = App::load(app.path(), &ManagerRoles::NONE, rust()).await.err().unwrap();
        let typed = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<ManifestError>())
            .unwrap_or_else(|| panic!("{value}: no ManifestError in {error:#}"));
        assert_eq!(
            (typed.code, typed.file.as_str(), typed.field.as_str()),
            ("package_list", "package.json", "ferrobase.packages"),
            "{value}"
        );
        assert!(typed.message.contains("a list of package names"), "{value}: {}", typed.message);
    }

    std::fs::write(app.path().join("package.json"), r#"{"ferrobase": {"packages": []}}"#).unwrap();
    assert_eq!(names_of(app.path()).await, ["notes"]);
}

#[tokio::test]
async fn each_failure_of_the_set_is_in_the_message() {
    let app = ferrobase_testlog::private_tempdir();
    write_manifest(app.path(), "crm", &[("mail", "^1")]);
    write_manifest(app.path(), "notes", &[("ferrobase", ">=2")]);
    let message = error_of(app.path()).await;
    assert!(message.contains("peer_missing") && message.contains("peer_conflict"), "{message}");
}

#[tokio::test]
async fn the_example_loads() {
    let app = common::example_copy();
    let loaded = App::load(app.path(), &ManagerRoles::NONE, rust()).await.unwrap();
    // `calendar` and `contacts` need the Rust package `dav`; `drive` needs `dav` and the package `notes`, so both come
    // before it.
    let names: Vec<&str> = loaded.packages.iter().map(|package| package.name.as_str()).collect();
    assert_eq!(names, ["dav", "calendar", "contacts", "driveref", "notes", "drive"]);
    let notes = loaded.packages.iter().find(|package| package.name.as_str() == "notes").unwrap();
    assert_eq!(notes.manifest.version, "1.0.0");
}

#[test]
fn package_json_with_an_empty_list_starts_serve() {
    let app = common::example_copy();
    let path = app.path().join("package.json");
    let mut json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    json["ferrobase"]["packages"] = serde_json::json!([]);
    std::fs::write(&path, serde_json::to_string_pretty(&json).unwrap()).unwrap();
    let data = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let server = common::start_app(app.path(), data.path());
    assert!(server.url.starts_with("http"), "{}", server.url);
}

/// A schema of `crm` with a relation and an `exists` on the collection `notes/notes` of the example.
const CRM_SCHEMA: &str = "import { and, collection, defineSchema, eq, exists, peerCollection, relation, text } from '@ferrobase/client/schema'

export default defineSchema({
    deals: collection({
        fields: { title: text(), note: relation('notes/notes') },
        rules: {
            read: (deal) => exists(peerCollection('notes/notes', ['private']), (note) => and(eq(note.id, deal.note), eq(note.private, false))),
        },
    }),
})
";

/// The example with a package `crm` whose manifest is `manifest` and whose schema is `CRM_SCHEMA`.
fn crm_app(manifest: &str) -> tempfile::TempDir {
    let app = common::example_copy();
    std::fs::create_dir_all(app.path().join("packages/crm")).unwrap();
    std::fs::write(app.path().join("packages/crm/manifest.ts"), manifest).unwrap();
    std::fs::write(app.path().join("packages/crm/schema.ts"), CRM_SCHEMA).unwrap();
    app
}

fn crm_manifest(peers: &str, optional: &str) -> String {
    format!(
        "export default {{ name: 'crm', version: '1.0.0', description: 'Test package crm', peerVersions: {{ ferrobase: '*'{peers} }}, optionalPeers: [{optional}] }}\n"
    )
}

/// Covers `peers_of`: the relation and the `exists` of a package to a collection of `notes` need `notes` as a required
/// peer, and nothing else.
#[tokio::test]
async fn a_schema_names_a_collection_of_a_peer_only_when_the_peer_is_required() {
    let none = crm_app(&crm_manifest("", ""));
    let message = error_of(none.path()).await;
    assert!(message.contains("schema_foreign_collection") && message.contains("notes/notes"), "{message}");

    let optional = crm_app(&crm_manifest(", notes: '^1.0'", "'notes'"));
    let message = error_of(optional.path()).await;
    assert!(message.contains("optional_peer_reference") && message.contains("notes/notes"), "{message}");

    // The twin: the same schema with `notes` as a required peer loads, with `notes` before `crm` (the packages `dav`,
    // `calendar`, `contacts` and `driveref` of the example come first; `drive`, which also needs `notes`, comes after `crm` in name
    // order).
    let required = crm_app(&crm_manifest(", notes: '^1.0'", ""));
    assert_eq!(names_of(required.path()).await, ["dav", "calendar", "contacts", "driveref", "notes", "crm", "drive"]);
}

/// An app with the local packages `notes` and `extra`, and the npm package `cal` of the base set in
/// `node_modules/@t/cal` (its `package.json` is `cal_json`).
fn imports_app(cal_json: &serde_json::Value) -> tempfile::TempDir {
    let app = ferrobase_testlog::private_tempdir();
    write_manifest(app.path(), "notes", &[]);
    write_manifest(app.path(), "extra", &[("notes", "^1.0")]);
    let cal = app.path().join("node_modules/@t/cal");
    std::fs::create_dir_all(&cal).unwrap();
    std::fs::write(
        cal.join("manifest.ts"),
        "export default { name: 'cal', version: '1.0.0', description: 'Test package cal', peerVersions: { ferrobase: '*' } }\n",
    )
    .unwrap();
    std::fs::write(cal.join("package.json"), cal_json.to_string()).unwrap();
    std::fs::write(app.path().join("package.json"), r#"{"ferrobase": {"packages": ["@t/cal"]}}"#).unwrap();
    app
}

fn cal_json(exports: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "name": "@t/cal", "exports": exports })
}

fn write_package_json(app: &Path, package: &str, json: &serde_json::Value) {
    std::fs::write(app.join("packages").join(package).join("package.json"), json.to_string()).unwrap();
}

/// The one `ManifestError` of the failed load of `app`.
async fn load_failure(app: &Path) -> ManifestError {
    let error = App::load(app, &ManagerRoles::NONE, rust()).await.err().unwrap_or_else(|| panic!("the app loaded"));
    if let Some(failed) = error.downcast_ref::<PackageLoadFailed>() {
        assert_eq!(failed.0.len(), 1, "{error:#}");
        return failed.0[0].clone();
    }
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<ManifestError>())
        .cloned()
        .unwrap_or_else(|| panic!("no ManifestError in {error:#}"))
}

/// Rulings 1 and 5 of plan package-imports: the map has the npm name and the `exports` of each package, from its
/// `package.json`; a package with none has no name and no entries.
#[tokio::test]
async fn the_map_has_the_npm_name_and_exports_of_each_package() {
    let app = imports_app(&cal_json(&serde_json::json!({ "./api": "./lib/api.ts" })));
    write_package_json(app.path(), "notes", &serde_json::json!({ "name": "@t/notes", "exports": { "./ui/*": "./ui/*.tsx" } }));
    let loaded = App::load(app.path(), &ManagerRoles::NONE, rust()).await.unwrap();
    let imports = loaded.package_imports();
    let found: std::collections::BTreeSet<(String, Option<String>, usize)> =
        imports.packages().iter().map(|package| (package.name.clone(), package.npm.clone(), package.exports.entries.len())).collect();
    let expected: std::collections::BTreeSet<(String, Option<String>, usize)> = [
        ("notes".to_string(), Some("@t/notes".to_string()), 1),
        ("extra".to_string(), None, 0),
        ("cal".to_string(), Some("@t/cal".to_string()), 1),
    ]
    .into();
    assert_eq!(found, expected);
    let notes = imports.packages().iter().find(|package| package.name == "notes").unwrap();
    assert_eq!(notes.exports.entries, [("./ui/*".to_string(), vec!["./ui/*.tsx".to_string()])]);
    assert_eq!(notes.dir, app.path().join("packages/notes").canonicalize().unwrap());
    let extra = imports.packages().iter().find(|package| package.name == "extra").unwrap();
    assert_eq!(extra.required_peers, ["notes"]);
}

/// Ruling 1 of plan package-imports: a bad `exports` map of a local or an npm package stops the load, naming the file.
#[tokio::test]
async fn a_bad_exports_map_stops_the_load() {
    let bad = serde_json::json!({ "./a": "../x" });
    let app = imports_app(&cal_json(&serde_json::json!({ "./api": "./lib/api.ts" })));
    write_package_json(app.path(), "notes", &serde_json::json!({ "name": "@t/notes", "exports": bad }));
    let failure = load_failure(app.path()).await;
    assert_eq!(
        (failure.code, failure.file.as_str(), failure.field.as_str()),
        ("package_exports", "packages/notes/package.json", "exports[\"./a\"]"),
        "{failure}"
    );

    let npm = imports_app(&cal_json(&bad));
    let failure = load_failure(npm.path()).await;
    assert_eq!((failure.code, failure.file.as_str()), ("package_exports", "node_modules/@t/cal/package.json"), "{failure}");

    // A name that is not an npm name is the code of the npm name.
    let named = imports_app(&cal_json(&serde_json::json!({})));
    write_package_json(named.path(), "notes", &serde_json::json!({ "name": "Not A Name" }));
    let failure = load_failure(named.path()).await;
    assert_eq!((failure.code, failure.file.as_str()), ("npm_name", "packages/notes/package.json"), "{failure}");
}

/// Spec 14.4.2: two local packages with one npm name stop the load.
#[tokio::test]
async fn two_local_packages_with_one_npm_name_stop_the_load() {
    let app = imports_app(&cal_json(&serde_json::json!({})));
    write_package_json(app.path(), "notes", &serde_json::json!({ "name": "@t/notes" }));
    write_package_json(app.path(), "extra", &serde_json::json!({ "name": "@t/notes" }));
    let message = error_of(app.path()).await;
    assert!(message.contains("package_npm_name_taken") && message.contains("@t/notes"), "{message}");
    assert!(message.contains("the package notes") && message.contains("the package extra"), "{message}");
    // The code is typed: `build --json` finds it by a downcast, not in the text.
    let error = App::load(app.path(), &ManagerRoles::NONE, rust()).await.err().unwrap();
    let typed = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<ferrobase_build::BuildError>())
        .unwrap_or_else(|| panic!("no BuildError in {error:#}"));
    assert_eq!(typed.code(), "package_npm_name_taken");

    // The twin: one name each.
    write_package_json(app.path(), "extra", &serde_json::json!({ "name": "@t/extra" }));
    assert_eq!(names_of(app.path()).await.len(), 3);
}

/// Ruling 9 of plan package-imports: `ferrobase.optionalPackages` is a map of package names to npm names.
#[tokio::test]
async fn optional_packages_must_be_a_map_of_npm_names() {
    let app = imports_app(&cal_json(&serde_json::json!({})));
    for value in [serde_json::json!(["cal"]), serde_json::json!({ "cal": "Not A Name" }), serde_json::json!({ "Cal!": "@t/cal" })] {
        let json = serde_json::json!({ "ferrobase": { "packages": ["@t/cal"], "optionalPackages": value } });
        std::fs::write(app.path().join("package.json"), json.to_string()).unwrap();
        let failure = load_failure(app.path()).await;
        assert_eq!((failure.code, failure.file.as_str()), ("app_optional_packages", "package.json"), "{value}: {failure}");
    }

    // The twin: a map of package names to npm names.
    let json = serde_json::json!({ "ferrobase": { "packages": ["@t/cal"], "optionalPackages": { "cal": "@t/cal", "gone": "@t/gone" } } });
    std::fs::write(app.path().join("package.json"), json.to_string()).unwrap();
    let loaded = App::load(app.path(), &ManagerRoles::NONE, rust()).await.unwrap();
    let expected: std::collections::BTreeMap<String, String> =
        [("cal".to_string(), "@t/cal".to_string()), ("gone".to_string(), "@t/gone".to_string())].into();
    assert_eq!(loaded.package_imports().shell_optional(), &expected);
}

/// Final review I2: two entries of `ferrobase.optionalPackages` with one npm name are `app_optional_packages`, and the
/// message names both keys: the build would take the first and `ferrobase types` the last.
#[tokio::test]
async fn two_optional_packages_with_one_npm_name_are_refused() {
    let app = imports_app(&cal_json(&serde_json::json!({})));
    let json =
        serde_json::json!({ "ferrobase": { "packages": ["@t/cal"], "optionalPackages": { "gone": "@t/gone", "gone2": "@t/gone" } } });
    std::fs::write(app.path().join("package.json"), json.to_string()).unwrap();
    let failure = load_failure(app.path()).await;
    assert_eq!((failure.code, failure.file.as_str()), ("app_optional_packages", "package.json"), "{failure}");
    for text in ["\"gone\"", "\"gone2\"", "@t/gone"] {
        assert!(failure.message.contains(text), "{text} is not in {}", failure.message);
    }

    // The twin: one npm name each.
    let json =
        serde_json::json!({ "ferrobase": { "packages": ["@t/cal"], "optionalPackages": { "gone": "@t/gone", "gone2": "@t/gone2" } } });
    std::fs::write(app.path().join("package.json"), json.to_string()).unwrap();
    let loaded = App::load(app.path(), &ManagerRoles::NONE, rust()).await.unwrap();
    assert_eq!(loaded.package_imports().shell_optional().len(), 2);
}

/// Ruling 20 of plan package-imports: with no `ferrobase.optionalPackages` the load passes and the map is empty.
#[tokio::test]
async fn no_optional_packages_is_an_empty_map() {
    let app = ferrobase_testlog::private_tempdir();
    write_manifest(app.path(), "notes", &[]);
    std::fs::write(app.path().join("package.json"), r#"{"name": "app"}"#).unwrap();
    let loaded = App::load(app.path(), &ManagerRoles::NONE, rust()).await.unwrap();
    assert!(loaded.package_imports().shell_optional().is_empty());
}

/// Ruling 4 and the security checklist of plan package-mounts: a bad `ferrobase.packageRoutes` stops the load with
/// `app_package_routes`, and so does a `dir` or `publicDir` whose path is, holds or is below a declared path of an
/// installed Rust package (`/dav` of `dav`): the core would give the pages of every package to that package.
#[tokio::test]
async fn a_bad_package_routes_stops_the_load() {
    let app = ferrobase_testlog::private_tempdir();
    write_manifest(app.path(), "notes", &[]);
    let write = |routes: serde_json::Value| {
        let json = serde_json::json!({ "ferrobase": { "packages": ["dav"], "packageRoutes": routes } });
        std::fs::write(app.path().join("package.json"), json.to_string()).unwrap();
    };
    for (routes, field) in [
        (serde_json::json!({ "dir": "[x]" }), "ferrobase.packageRoutes.dir"),
        (serde_json::json!("a"), "ferrobase.packageRoutes"),
        (serde_json::json!({ "dir": "dav" }), "ferrobase.packageRoutes.dir"),
        (serde_json::json!({ "dir": "(app)/dav/x" }), "ferrobase.packageRoutes.dir"),
        (serde_json::json!({ "publicDir": "dav" }), "ferrobase.packageRoutes.publicDir"),
    ] {
        write(routes.clone());
        let failure = load_failure(app.path()).await;
        assert_eq!(
            (failure.code, failure.file.as_str(), failure.field.as_str()),
            ("app_package_routes", "package.json", field),
            "{routes}: {failure}"
        );
    }

    // The twins: `null` is no key, and a directory apart from `/dav` loads.
    for routes in [serde_json::Value::Null, serde_json::json!({ "dir": "a/(app)", "publicDir": "davx" })] {
        write(routes.clone());
        let loaded = App::load(app.path(), &ManagerRoles::NONE, rust()).await.unwrap_or_else(|error| panic!("{routes}: {error:#}"));
        let names: std::collections::BTreeSet<String> = loaded.packages.iter().map(|package| package.name.to_string()).collect();
        let expected: std::collections::BTreeSet<String> = ["dav", "notes"].map(String::from).into();
        assert_eq!(names, expected, "{routes}");
    }
    // Above a declared path: `/mail` is above `/mail/config-v1.1.xml` of `mailproto`.
    let json = serde_json::json!({ "ferrobase": { "packages": ["mailproto"], "packageRoutes": { "dir": "mail" } } });
    std::fs::write(app.path().join("package.json"), json.to_string()).unwrap();
    let failure = load_failure(app.path()).await;
    assert_eq!(
        (failure.code, failure.file.as_str(), failure.field.as_str()),
        ("app_package_routes", "package.json", "ferrobase.packageRoutes.dir"),
        "{failure}"
    );
    // `dav` is a free name with no package `dav` installed.
    let json = serde_json::json!({ "ferrobase": { "packageRoutes": { "dir": "dav" } } });
    std::fs::write(app.path().join("package.json"), json.to_string()).unwrap();
    assert_eq!(names_of(app.path()).await, ["notes"]);
}
