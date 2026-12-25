//! `GET operator/settings` (plan G16 PR 2, Task 9) on a real `serve`. Each group sees its sections. A secret shows only
//! that it is set and its source. Each value names its source. The last test opens an org of a shard for the source
//! `supervisor`.
//!
//! Test rules: no sleep, no poll, no time bound, no fixed port. `HANG_GUARD` is a failure path only.
use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use ferrobase::{AuthServe, Embedding, Instance, InstanceSpec, Settings};
use ferrobase_js::EngineCounts;
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

use crate::common::in_process::{backup_in, convert_service, org_layers, prebuilt_of};
use crate::common::shard::example_copy_with_no_js_listener;
use crate::common::{self, ferrobase, serve_command, start_command};
use crate::remote_support::{RemoteApp, email_of, remote_app_copy, request, run_with_stdin};

/// The value of the SMTP password of the environment: in no answer.
const ENV_SECRET: &str = "smtp-password-of-the-environment";
/// The value of the stored S3 secret of the backup: in no answer.
const STORED_SECRET: &str = "s3-secret-of-the-database";
const PERMISSIONS: &str = concat!(
    r#"operator.permissions={"member":["settings:backup"],"owner":["settings:*","secrets:mail"],"viewer":["backups"],"#,
    r#""pkgread":["settings:pkg.withkeys"],"pkgsecret":["settings:pkg.withkeys","secrets:pkg.withkeys"],"#,
    r#""pkgs":["settings:packages"]}"#
);

fn private_file(path: &Path, text: &str) {
    std::fs::write(path, text).expect("a write");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("the mode");
}

/// A `serve` with three roles, a value of each source, a secret of the environment and a stored secret.
fn app() -> RemoteApp {
    let copy = remote_app_copy();
    let data = ferrobase_testlog::private_tempdir();
    private_file(&data.path().join(".env"), "FERROBASE_AUTH_STEP_UP_MINUTES=7\n");
    private_file(&data.path().join("ferrobase.toml"), "[mail]\nfrom = \"ops@example.test\"\n");
    let file = copy.path().join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).expect("package.json")).expect("JSON");
    package["ferrobase"]["auth"]["issuerName"] = json!("Operator reads");
    std::fs::write(&file, package.to_string()).expect("package.json");
    let withkeys = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ops/withkeys");
    common::copy_dir(&withkeys, &copy.path().join("packages/withkeys"));
    let mut command = serve_command(copy.path(), data.path());
    let roles = "auth.roles=owner,member,viewer,pkgread,pkgsecret,pkgs";
    command.args(["--set", roles, "--set", "backup.keep=7", "--set", PERMISSIONS]);
    command.env("FERROBASE_MAIL_SMTP_PASSWORD", ENV_SECRET);
    let server = start_command(&mut command);
    let app = RemoteApp { app: copy, data, server };
    let mut set = ferrobase(&["config", "secret", "set", "backup.s3.secretAccessKey", "--value-stdin", "--data"]);
    let stored = run_with_stdin(set.arg(app.data.path()), &format!("{STORED_SECRET}\n"));
    assert!(stored.status.success(), "{}", String::from_utf8_lossy(&stored.stderr));
    app
}

/// The session token of a new user of `role`.
fn of_role(app: &RemoteApp, role: &str) -> String {
    let name = format!("set{role}");
    app.user(&name);
    common::auth_json(app.data.path(), &["set-role", "--user", &email_of(&name), "--role", role], "");
    app.sign_in(&name).access
}

fn superuser(app: &RemoteApp) -> String {
    let email = app.user("setroot");
    common::auth_json(app.data.path(), &["set-superuser", "--user", &email, "--on"], "");
    app.sign_in("setroot").access
}

fn settings(app: &RemoteApp, bearer: &str) -> (u16, Value) {
    request(app.url(), "GET", "/api/ferrobase/v1/operator/settings", Some(bearer), None)
}

fn read(app: &RemoteApp, bearer: &str) -> Value {
    let (status, body) = settings(app, bearer);
    assert_eq!(status, 200, "{body}");
    body
}

fn rows(body: &Value) -> &[Value] {
    body["keys"].as_array().expect("a list of keys")
}

fn keys(body: &Value) -> BTreeSet<&str> {
    rows(body).iter().map(|row| row["key"].as_str().expect("a key")).collect()
}

fn row<'a>(body: &'a Value, key: &str) -> &'a Value {
    rows(body).iter().find(|row| row["key"] == key).unwrap_or_else(|| panic!("no {key} in {body}"))
}

fn entry(key: &str, value: Value, secret: bool, set: bool, source: &str, applies_at: &str) -> Value {
    json!({"key": key, "value": value, "secret": secret, "set": set, "source": source, "writable": false, "appliesAt": applies_at})
}

#[test]
fn a_section_group_sees_only_its_section() {
    let app = app();
    let body = read(&app, &of_role(&app, "member"));
    let keys = keys(&body);
    assert!(keys.contains("backup.keep"), "{keys:?}");
    assert!(keys.iter().all(|key| key.starts_with("backup.")), "{keys:?}");
    assert!(rows(&body).iter().all(|row| row["secret"] == false), "{body}");
}

#[test]
fn the_star_group_sees_each_section_and_secrets_need_their_group() {
    let app = app();
    let body = read(&app, &of_role(&app, "owner"));
    let keys = keys(&body);
    for key in ["api.tokenStepUp", "auth.stepUpMinutes", "backup.keep", "mail.smtp.password"] {
        assert!(keys.contains(key), "{key}: {keys:?}");
    }
    for prefix in ["http.", "tls.", "serverCode.", "storage.", "files.", "log.", "sync.", "shard.", "operator."] {
        assert!(!keys.iter().any(|key| key.starts_with(prefix)), "{prefix}: {keys:?}");
    }
    let secrets: BTreeSet<&str> =
        rows(&body).iter().filter(|row| row["secret"] == true).map(|row| row["key"].as_str().expect("a key")).collect();
    assert!(!secrets.is_empty() && secrets.iter().all(|key| key.starts_with("mail.")), "{secrets:?}");
    assert_eq!(*row(&body, "mail.smtp.password"), entry("mail.smtp.password", Value::Null, true, true, "env", "now"));
    assert_eq!(*row(&body, "backup.keep"), entry("backup.keep", json!(7), false, true, "flag", "restart"));
    assert_eq!(*row(&body, "api.tokenStepUp"), entry("api.tokenStepUp", json!("required"), false, false, "default", "restart"));
    assert_eq!(*row(&body, "auth.stepUpMinutes"), entry("auth.stepUpMinutes", json!(7), false, true, "dotenv", "restart"));
    assert_eq!(*row(&body, "mail.from"), entry("mail.from", json!("ops@example.test"), false, true, "file", "restart"));
    assert_eq!(*row(&body, "auth.issuerName"), entry("auth.issuerName", json!("Operator reads"), false, true, "packageJson", "restart"));
}

#[test]
fn no_answer_holds_a_secret_value() {
    let app = app();
    let root = superuser(&app);
    for bearer in [root.clone(), of_role(&app, "owner"), of_role(&app, "member")] {
        let text = read(&app, &bearer).to_string();
        assert!(!text.contains(ENV_SECRET) && !text.contains(STORED_SECRET), "a secret value is in an answer");
    }
    let body = read(&app, &root);
    let stored = entry("backup.s3.secretAccessKey", Value::Null, true, true, "database", "now");
    assert_eq!(*row(&body, "backup.s3.secretAccessKey"), stored);
}

#[test]
fn a_caller_with_no_settings_group_is_forbidden() {
    let app = app();
    let (status, body) = settings(&app, &of_role(&app, "viewer"));
    assert_eq!((status, body["error"]["code"].as_str()), (403, Some("forbidden")), "{body}");
}

#[test]
fn a_superuser_sees_each_listed_section() {
    let app = app();
    let owner = read(&app, &of_role(&app, "owner"));
    let body = read(&app, &superuser(&app));
    assert!(keys(&body).is_superset(&keys(&owner)), "{body}");
    let secrets: BTreeSet<&str> =
        rows(&body).iter().filter(|row| row["secret"] == true).filter_map(|row| row["key"].as_str()?.split('.').next()).collect();
    for section in ["backup", "mail", "packages"] {
        assert!(secrets.contains(section), "{section}: {secrets:?}");
    }
}

#[test]
fn a_package_section_is_apart_from_the_other_sections() {
    let app = app();
    let body = read(&app, &of_role(&app, "pkgread"));
    assert_eq!(keys(&body), BTreeSet::from(["pkg.withkeys.color"]), "{body}");
    let body = read(&app, &of_role(&app, "pkgsecret"));
    assert_eq!(keys(&body), BTreeSet::from(["pkg.withkeys.apiKey", "pkg.withkeys.color"]), "{body}");
    let body = read(&app, &of_role(&app, "pkgs"));
    let other = keys(&body);
    assert!(!other.is_empty() && other.iter().all(|key| key.starts_with("packages.")), "{other:?}");
}

/// A package setting with no value in a layer has the default of its manifest.
#[test]
fn a_package_setting_at_its_default_shows_the_default() {
    let app = app();
    let body = read(&app, &of_role(&app, "pkgread"));
    let color = entry("pkg.withkeys.color", json!("blue"), false, false, "default", "restart");
    assert_eq!(*row(&body, "pkg.withkeys.color"), color);
}

/// An org of a shard: a value that the supervisor or the plan of the router sets has the source `supervisor`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_value_of_the_supervisor_shows_its_source() {
    let app = example_copy_with_no_js_listener();
    let prebuilt = prebuilt_of(app.path());
    let (data, supervisor) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let env = "FERROBASE_MAIL_SMTP_PASSWORD=from-the-supervisor\nFERROBASE_AUTH_STEP_UP_MINUTES=9\n";
    let mut layers = org_layers(supervisor.path(), env);
    layers.set.insert("backup.keep".to_string(), "3".to_string());
    let spec = InstanceSpec {
        app_dir: app.path(),
        data: data.path(),
        prebuilt: Some(prebuilt.path()),
        source_maps: false,
        settings: Settings { backup: backup_in(data.path()), ..Settings::default() },
        auth: AuthServe::product(),
        engine_counts: EngineCounts::new(),
        embedding: Embedding::Supervised {
            org: "acme".to_string(),
            layers,
            log_routes: ferrobase_log::LogRoutes::new(false),
            supervisor: std::sync::Arc::new(ferrobase_packages::supervisor::NoSupervisor),
            convert: convert_service(),
        },
    };
    let instance = tokio::time::timeout(HANG_GUARD, Instance::open(spec)).await.expect("the open ends").expect("an open").instance;
    let access = common::token_for(data.path(), "shardroot");
    common::auth_json(data.path(), &["set-superuser", "--user", "shardroot@example.test", "--on"], "");

    let mut request = axum::http::Request::builder()
        .uri("/api/ferrobase/v1/operator/settings")
        .header("authorization", format!("Bearer {access}"))
        .body(axum::body::Body::empty())
        .expect("a request");
    let peer: std::net::SocketAddr = "127.0.0.1:5000".parse().expect("an address");
    request.extensions_mut().insert(axum::extract::ConnectInfo(peer));
    let answer = tokio::time::timeout(HANG_GUARD, tower::ServiceExt::oneshot(instance.router(), request))
        .await
        .expect("an answer before the guard")
        .expect("an answer");
    let status = answer.status().as_u16();
    let bytes = axum::body::to_bytes(answer.into_body(), usize::MAX).await.expect("a body");
    let body: Value = serde_json::from_slice(&bytes).expect("JSON");
    assert_eq!(status, 200, "{body}");
    assert_eq!(*row(&body, "backup.keep"), entry("backup.keep", json!(3), false, true, "supervisor", "restart"));
    let minutes = entry("auth.stepUpMinutes", json!(9), false, true, "supervisor", "restart");
    assert_eq!(*row(&body, "auth.stepUpMinutes"), minutes);
    let secret = entry("mail.smtp.password", Value::Null, true, true, "supervisor", "now");
    assert_eq!(*row(&body, "mail.smtp.password"), secret);
    assert!(!body.to_string().contains("from-the-supervisor"), "a secret value is in the answer");

    let closed = tokio::time::timeout(HANG_GUARD, instance.close(1001)).await.expect("the close ends");
    assert!(closed.is_ok(), "{closed:?}");
}
