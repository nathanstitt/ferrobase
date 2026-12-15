//! The base set of an app (plan 4a-1, Task 6): `App::load` reads `packages/*/manifest.ts`, checks the set and gives the
//! packages in dependency order.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. Test apps are `tempdir`s with mode 0700; the test waits
//! on the ready line of the server.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::{os::unix::fs::PermissionsExt as _, path::Path};

use common::manifest::write_manifest;
use ferrobase::app::App;

fn app_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

async fn names_of(app: &Path) -> Vec<String> {
    let app = App::load(app, &[]).await.unwrap();
    app.packages.iter().map(|package| package.name.to_string()).collect()
}

async fn error_of(app: &Path) -> String {
    match App::load(app, &[]).await {
        Ok(app) => panic!("the app loaded with {} packages", app.packages.len()),
        Err(error) => format!("{error:#}"),
    }
}

#[tokio::test]
async fn an_app_with_two_packages_loads_in_dependency_order() {
    let app = app_dir();
    write_manifest(app.path(), "notes", &[]);
    write_manifest(app.path(), "crm", &[("notes", "^1.0")]);
    assert_eq!(names_of(app.path()).await, ["notes", "crm"]);

    let renamed = app_dir();
    write_manifest(renamed.path(), "notes", &[]);
    write_manifest(renamed.path(), "acrm", &[("notes", "^1.0")]);
    assert_eq!(names_of(renamed.path()).await, ["notes", "acrm"]);
}

#[tokio::test]
async fn a_directory_with_no_manifest_stops() {
    let app = app_dir();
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
    let app = app_dir();
    std::fs::create_dir_all(app.path().join("packages/my_notes")).unwrap();
    let message = error_of(app.path()).await;
    assert!(message.contains("manifest_name") && message.contains("my_notes"), "{message}");

    let reserved = app_dir();
    std::fs::create_dir_all(reserved.path().join("packages/app")).unwrap();
    let message = error_of(reserved.path()).await;
    assert!(message.contains("manifest_name") && message.contains("packages/app"), "{message}");
}

#[tokio::test]
async fn a_file_in_packages_is_ignored() {
    let app = app_dir();
    write_manifest(app.path(), "notes", &[]);
    std::fs::write(app.path().join("packages/README.md"), "ignored").unwrap();
    assert_eq!(names_of(app.path()).await, ["notes"]);
}

#[tokio::test]
async fn ferrobase_packages_is_later() {
    let app = app_dir();
    write_manifest(app.path(), "notes", &[]);
    std::fs::write(app.path().join("package.json"), r#"{"ferrobase": {"packages": ["mail"]}}"#).unwrap();
    let message = error_of(app.path()).await;
    assert!(message.contains("package_source_later"), "{message}");

    std::fs::write(app.path().join("package.json"), r#"{"ferrobase": {"packages": "mail"}}"#).unwrap();
    let message = error_of(app.path()).await;
    assert!(message.contains("package_source_later"), "{message}");

    std::fs::write(app.path().join("package.json"), r#"{"ferrobase": {"packages": []}}"#).unwrap();
    assert_eq!(names_of(app.path()).await, ["notes"]);
}

#[tokio::test]
async fn each_failure_of_the_set_is_in_the_message() {
    let app = app_dir();
    write_manifest(app.path(), "crm", &[("mail", "^1")]);
    write_manifest(app.path(), "notes", &[("ferrobase", ">=2")]);
    let message = error_of(app.path()).await;
    assert!(message.contains("peer_missing") && message.contains("peer_conflict"), "{message}");
}

#[tokio::test]
async fn the_example_loads() {
    let app = common::example_copy();
    let loaded = App::load(app.path(), &[]).await.unwrap();
    assert_eq!(loaded.packages.len(), 1);
    assert_eq!(loaded.packages[0].name.as_str(), "notes");
    assert_eq!(loaded.packages[0].manifest.version, "1.0.0");
}

#[test]
fn package_json_with_an_empty_list_starts_serve() {
    let app = common::example_copy();
    let path = app.path().join("package.json");
    let mut json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    json["ferrobase"]["packages"] = serde_json::json!([]);
    std::fs::write(&path, serde_json::to_string_pretty(&json).unwrap()).unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let server = common::start_app(app.path(), data.path());
    assert!(server.url.starts_with("http"), "{}", server.url);
}
