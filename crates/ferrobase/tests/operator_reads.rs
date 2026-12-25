//! The operator reads of packages, package operations, backups and MFA (plan G16 PR 2, Task 8). The process tests run
//! the real `serve`. The case of a server with no backup service uses the operator scene.
//!
//! Test rules: no sleep, no poll, no time bound, no fixed port. `HANG_GUARD` is a failure path only.
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use ferrobase_auth::test_support::SettingsPatch;
use serde_json::{Value, json};

use crate::backup_pre_migration::add_migration;
use crate::common::operator_scene::{OperatorScene, refusal};
use crate::common::{self, copy_dir, exit_output, ferrobase, start_app, start_app_with};
use crate::remote_support::{RemoteApp, email_of, remote_app_copy, request};

/// A `read` and `admin` token of a new superuser of `app`.
fn superuser_token(app: &RemoteApp) -> String {
    let email = app.user("opreads");
    common::auth_json(app.data.path(), &["set-superuser", "--user", &email, "--on"], "");
    app.scoped_token("opreads", &["read", "admin"])
}

fn get(url: &str, path: &str, bearer: &str) -> (u16, Value) {
    request(url, "GET", &format!("/api/ferrobase/v1/operator/{path}"), Some(bearer), None)
}

/// The body of a `GET` that must answer 200.
fn read(url: &str, path: &str, bearer: &str) -> Value {
    let (status, body) = get(url, path, bearer);
    assert_eq!(status, 200, "{path}: {body}");
    body
}

fn code_of(answer: &(u16, Value)) -> (u16, &str) {
    (answer.0, answer.1["error"]["code"].as_str().unwrap_or(""))
}

/// The JSON of a command of the binary that must end with code 0.
fn command(args: &[&str]) -> Value {
    let output = exit_output(&mut ferrobase(args));
    assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).expect("one JSON document")
}

fn text(path: &Path) -> &str {
    path.to_str().expect("a UTF-8 path")
}

fn set_of<'a>(list: &'a Value, key: &str) -> BTreeSet<&'a str> {
    list.as_array().expect("a list").iter().map(|row| row[key].as_str().expect("a text")).collect()
}

/// Installs the operator package of the grants fixture `name` on the server of `app`.
fn install(app: &RemoteApp, root: &Path, name: &str) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/grants").join(name);
    copy_dir(&fixture, &root.join(name));
    let spec = root.join(name).canonicalize().expect("the package directory");
    let (spec, dir, data) = (text(&spec), text(app.app.path()), text(app.data.path()));
    let done = command(&["package", "install", spec, "--grant-all", "--app", dir, "--data", data, "--json"]);
    assert_eq!(done["state"], "done", "{done}");
}

#[test]
fn packages_give_the_live_set_the_build_and_the_server_version() {
    let app = RemoteApp::start();
    let token = superuser_token(&app);
    let body = read(app.url(), "packages", &token);
    let listed = command(&["package", "list", "--data", text(app.data.path()), "--json"]);
    assert_eq!(set_of(&body["packages"], "name"), set_of(&listed["packages"], "name"), "{body}");
    assert!(set_of(&body["packages"], "name").contains("notes"), "{body}");
    assert_eq!(body["server"]["version"], env!("CARGO_PKG_VERSION"), "{body}");
    assert_eq!(body["build"]["server"]["version"], env!("CARGO_PKG_VERSION"), "{body}");
    assert!(body["build"]["packages"].as_object().is_some_and(|packages| packages.contains_key("notes")), "{body}");
    for package in body["packages"].as_array().expect("a list") {
        let keys: BTreeSet<&str> = package.as_object().expect("an object").keys().map(String::as_str).collect();
        assert_eq!(keys, BTreeSet::from(["name", "version", "origin", "kind", "source", "grants", "state"]), "{package}");
        assert!(package["grants"]["asked"].is_object() && package["grants"]["granted"].is_object(), "{package}");
    }
}

#[test]
fn package_grants_and_ops_pages() {
    let app = RemoteApp::start();
    let token = superuser_token(&app);
    let data = text(app.data.path());
    let shown = command(&["package", "grants", "notes", "--data", data, "--json"]);
    assert_eq!(read(app.url(), "packages/notes/grants", &token), shown);
    let answer = get(app.url(), "packages/nothing-here/grants", &token);
    assert_eq!(code_of(&answer), (404, "package_not_installed"), "{}", answer.1);

    let root = ferrobase_testlog::private_tempdir();
    install(&app, root.path(), "sqluser-1.0.0");
    install(&app, root.path(), "fetcher-1.0.0");
    let all = read(app.url(), "packages/ops", &token);
    assert_eq!(all["next"], Value::Null, "{all}");
    let ids: Vec<&str> = all["ops"].as_array().expect("a list").iter().map(|op| op["id"].as_str().expect("an id")).collect();
    assert!(ids.len() >= 2, "{all}");
    let first = read(app.url(), "packages/ops?limit=1", &token);
    assert_eq!(first["ops"][0]["id"].as_str(), Some(ids[0]), "newest first: {first}");
    assert_eq!(first["ops"][0]["kind"], "install", "{first}");
    assert_eq!(first["next"].as_str(), Some(ids[0]), "{first}");
    let second = read(app.url(), &format!("packages/ops?limit=1&before={}", ids[0]), &token);
    assert_eq!(second["ops"][0]["id"].as_str(), Some(ids[1]), "{second}");
    let long = format!("before={}", "a".repeat(65));
    for query in ["limit=0", "limit=101", "limit=x", "other=1", long.as_str()] {
        let answer = get(app.url(), &format!("packages/ops?{query}"), &token);
        assert_eq!(code_of(&answer), (400, "invalid_request"), "{query}: {}", answer.1);
    }
    assert_eq!(get(app.url(), "packages/ops?limit=100", &token).0, 200, "the twin of the limit");
}

#[test]
fn backups_list_the_target_and_the_pre_migration_sets() {
    let copy = remote_app_copy();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(copy.path(), data.path()));
    add_migration(copy.path(), data.path(), "0006_operator_reads.sql", "operator-reads");
    let server = start_app(copy.path(), data.path());
    let app = RemoteApp { app: copy, data, server };
    let token = superuser_token(&app);
    let data = text(app.data.path());

    assert_eq!(read(app.url(), "backups", &token), json!({"sets": []}), "no set in the target yet");
    command(&["backup", "now", "--data", data, "--json"]);
    let target = command(&["backup", "list", "--data", data, "--json"]);
    let body = read(app.url(), "backups", &token);
    assert_eq!(body["sets"].as_array().map(Vec::len), Some(1), "{body}");
    // The command also checks each blob, so its rows have more keys than the rows of the control op.
    assert_eq!(set_of(&body["sets"], "id"), set_of(&target["sets"], "id"));
    assert_eq!(read(app.url(), "backups?from=target", &token), body);

    let listed = command(&["backup", "list", "--from", "pre-migration", "--data", data, "--json"]);
    let body = read(app.url(), "backups?from=pre-migration", &token);
    assert_eq!(set_of(&body["sets"], "kind"), BTreeSet::from(["pre-migration"]), "{body}");
    assert_eq!(set_of(&body["sets"], "id"), set_of(&listed["sets"], "id"));
    for query in ["from=other", "from=target&from=target", "x=1"] {
        let answer = get(app.url(), &format!("backups?{query}"), &token);
        assert_eq!(code_of(&answer), (400, "invalid_request"), "{query}: {}", answer.1);
    }
}

#[test]
fn pre_migration_with_no_set_is_an_empty_list() {
    let app = RemoteApp::start();
    let token = superuser_token(&app);
    assert_eq!(read(app.url(), "backups?from=pre-migration", &token), json!({"sets": []}));
}

#[test]
fn mfa_gives_require_mfa() {
    let app = RemoteApp::start();
    let token = superuser_token(&app);
    assert_eq!(read(app.url(), "mfa", &token), json!({"requireMfa": false}));
    common::auth_json(app.data.path(), &["settings", "set", "requireMfa", "true"], "");
    assert_eq!(read(app.url(), "mfa", &token), json!({"requireMfa": true}));
}

#[test]
fn a_member_with_backups_reads_backups_only() {
    let copy = remote_app_copy();
    let data = ferrobase_testlog::private_tempdir();
    let permissions = r#"operator.permissions={"member":["backups"]}"#;
    let server = start_app_with(copy.path(), data.path(), &["--set", "auth.roles=owner,member", "--set", permissions]);
    let app = RemoteApp { app: copy, data, server };
    app.user("opmember");
    common::auth_json(app.data.path(), &["set-role", "--user", &email_of("opmember"), "--role", "member"], "");
    let session = app.sign_in("opmember");
    assert_eq!(get(app.url(), "backups", &session.access).0, 200);
    for path in ["packages", "packages/ops", "packages/notes/grants", "mfa"] {
        let answer = get(app.url(), path, &session.access);
        assert_eq!(code_of(&answer), (403, "forbidden"), "{path}: {}", answer.1);
    }
}

/// The source of a package has no credential: a crate name or a directory. A role with `packages` sees it, so it also
/// sees the server path of an operator package.
#[test]
fn a_packages_holder_sees_the_source_of_each_package() {
    let copy = remote_app_copy();
    let data = ferrobase_testlog::private_tempdir();
    let permissions = r#"operator.permissions={"owner":["packages"]}"#;
    let server = start_app_with(copy.path(), data.path(), &["--set", "auth.roles=owner,member", "--set", permissions]);
    let app = RemoteApp { app: copy, data, server };
    let root = ferrobase_testlog::private_tempdir();
    install(&app, root.path(), "fetcher-1.0.0");
    app.user("opowner");
    common::auth_json(app.data.path(), &["set-role", "--user", &email_of("opowner"), "--role", "owner"], "");
    let body = read(app.url(), "packages", &app.sign_in("opowner").access);
    let source = |name: &str| {
        let found = body["packages"].as_array().expect("a list").iter().find(|package| package["name"] == name);
        found.unwrap_or_else(|| panic!("no {name} in {body}"))["source"].clone()
    };
    assert_eq!(source("notes"), json!({"local": "packages/notes"}));
    let installed = root.path().join("fetcher-1.0.0").canonicalize().expect("the package directory");
    assert_eq!(source("fetcher"), json!({"local": text(&installed)}));
}

#[tokio::test]
async fn a_server_with_no_backup_service_is_unavailable_here() {
    let scene = OperatorScene::start().await;
    let (_, signed) = scene.superuser().await;
    // The scene is as `dev`: no backup service, no data directory and no settings of a start.
    for path in ["backups", "backups?from=pre-migration", "packages", "packages/notes/grants", "settings"] {
        let answer = scene.send("GET", &format!("operator/{path}"), Some(&signed.access_token), &[], None).await;
        assert_eq!(refusal(&answer), (503, "unavailable_here"), "{path}: {}", answer.2);
    }
    // A read of the database needs no part of the server.
    let answer = scene.send("GET", "operator/packages/ops", Some(&signed.access_token), &[], None).await;
    assert_eq!((answer.0, &answer.2["next"]), (200, &Value::Null), "{}", answer.2);
}

#[tokio::test]
async fn a_read_needs_no_step_up_and_a_group_of_its_route() {
    let permissions = r#"{"member": ["grants"], "owner": ["packages", "settings:backup"]}"#;
    let patch = SettingsPatch::default()
        .set("auth.roles", "owner,member")
        .set("operator.permissions", permissions)
        .set("auth.stepUpMinutes", "10")
        .set("auth.accessTokenSeconds", "3600");
    let scene = OperatorScene::start_with(patch).await;
    let (_, grants) = scene.user("member").await;
    let (_, packages) = scene.user("owner").await;
    scene.auth.clock().advance(Duration::from_secs(11 * 60));
    let send = async |path: &str, bearer: &str| scene.send("GET", &format!("operator/{path}"), Some(bearer), &[], None).await;
    // `grants` or `packages` reads the grants of a package: the answer passes the group check.
    for bearer in [&grants.access_token, &packages.access_token] {
        let answer = send("packages/notes/grants", bearer).await;
        assert_eq!(refusal(&answer), (503, "unavailable_here"), "{}", answer.2);
    }
    for path in ["packages", "packages/ops", "backups", "mfa", "settings"] {
        let answer = send(path, &grants.access_token).await;
        assert_eq!(refusal(&answer), (403, "forbidden"), "{path}: {}", answer.2);
    }
    // The scene has no settings: `unavailable_here` shows that the stale proof passed each check.
    let answer = send("settings", &packages.access_token).await;
    assert_eq!(refusal(&answer), (503, "unavailable_here"), "{}", answer.2);
    assert_eq!(send("packages/ops", &packages.access_token).await.0, 200, "a stale proof reads");
}
