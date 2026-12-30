//! `GET operator/settings` (plan G16 PR 2, Task 9, and PR 3, Task 10) on a real `serve`. Each group sees its sections. A
//! secret shows only that it is set and its source. Each value names its source. An entry tells a screen whether it can
//! write the key, why not, what is stored and whether a restart is due. The last test opens an org of a shard.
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
use crate::remote_support::{RemoteApp, email_of, remote_app_copy, request, run_with_stdin, scoped_token_on};

/// The value of the SMTP password of the environment: in no answer.
const ENV_SECRET: &str = "smtp-password-of-the-environment";
/// The value of the stored S3 secret of the backup: in no answer.
const STORED_SECRET: &str = "s3-secret-of-the-database";
const PERMISSIONS: &str = concat!(
    r#"operator.permissions={"member":["settings:backup"],"owner":["settings:*","secrets:mail"],"viewer":["backups"],"#,
    r#""pkgread":["settings:pkg.withkeys"],"pkgsecret":["settings:pkg.withkeys","secrets:pkg.withkeys"],"#,
    r#""pkgs":["settings:packages"]}"#
);
/// The roles of [`plain`]: `mailer` may not write an endpoint key of `mail`, and `mailadmin` may.
const MAIL_PERMISSIONS: &str = concat!(
    r#"operator.permissions={"mailer":["settings:mail"],"mailadmin":["settings:mail","secrets:mail"],"#,
    r#""gone":["settings:pkg.gone"]}"#
);

fn private_file(path: &Path, text: &str) {
    std::fs::write(path, text).expect("a write");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("the mode");
}

/// An app with the package of the key fixtures.
fn keyed_app_copy() -> tempfile::TempDir {
    let copy = remote_app_copy();
    let withkeys = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ops/withkeys");
    common::copy_dir(&withkeys, &copy.path().join("packages/withkeys"));
    copy
}

/// A `serve` with three roles, a value of each source, a secret of the environment and a stored secret.
fn app() -> RemoteApp {
    let copy = keyed_app_copy();
    let data = ferrobase_testlog::private_tempdir();
    private_file(&data.path().join(".env"), "FERROBASE_AUTH_STEP_UP_MINUTES=7\n");
    private_file(&data.path().join("ferrobase.toml"), "[mail]\nfrom = \"ops@example.test\"\n");
    let file = copy.path().join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).expect("package.json")).expect("JSON");
    package["ferrobase"]["auth"]["issuerName"] = json!("Operator reads");
    std::fs::write(&file, package.to_string()).expect("package.json");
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

/// A `serve` of `copy` on `data` with no value of a deployment but the roles, the permissions and those of `env`.
fn serve_plain(copy: tempfile::TempDir, data: tempfile::TempDir, env: &[(&str, &str)]) -> RemoteApp {
    let mut command = serve_command(copy.path(), data.path());
    command.args(["--set", "auth.roles=owner,member,mailer,mailadmin,gone", "--set", MAIL_PERMISSIONS]);
    command.envs(env.iter().copied());
    let server = start_command(&mut command);
    RemoteApp { app: copy, data, server }
}

fn plain(env: &[(&str, &str)]) -> RemoteApp {
    serve_plain(keyed_app_copy(), ferrobase_testlog::private_tempdir(), env)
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

fn put(app: &RemoteApp, bearer: &str, key: &str, value: Value) {
    let path = format!("/api/ferrobase/v1/operator/settings/{key}");
    let (status, body) = request(app.url(), "PUT", &path, Some(bearer), Some(&json!({ "value": value })));
    assert_eq!(status, 200, "{key}: {body}");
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

/// An entry that the caller cannot write, with no stored value. `lock` is `null` or a word.
fn entry(key: &str, value: Value, secret: bool, set: bool, source: &str, applies_at: &str, lock: Value) -> Value {
    json!({"key": key, "value": value, "secret": secret, "set": set, "source": source, "writable": false, "lock": lock,
        "stored": null, "pending": false, "appliesAt": applies_at})
}

/// `writable` and `lock` of the row of `key`.
fn write_of(body: &Value, key: &str) -> (bool, Value) {
    let row = row(body, key);
    (row["writable"].as_bool().expect("writable"), row["lock"].clone())
}

/// `stored` of `row` without the time, which no test knows.
fn stored_of(row: &Value) -> Value {
    let mut stored = row["stored"].clone();
    if let Some(fields) = stored.as_object_mut() {
        assert!(fields.remove("updatedAt").is_some_and(|at| at.as_i64().is_some_and(|at| at > 0)), "{row}");
    }
    stored
}

fn user_id_of(app: &RemoteApp, bearer: &str) -> Value {
    let (status, me) = request(app.url(), "GET", "/api/ferrobase/v1/operator/me", Some(bearer), None);
    assert_eq!(status, 200, "{me}");
    me["user"]["id"].clone()
}

fn database(data: &Path) -> rusqlite::Connection {
    ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
        .expect("the database")
}

/// A row that no write made, as a test of an old or a damaged database.
fn insert_row(data: &Path, key: &str, text: &str) {
    database(data)
        .execute("INSERT INTO _settings (key, value, updated_at, updated_by) VALUES (?1, ?2, 1, NULL)", [key, text])
        .expect("a row");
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
    let deployment = json!("deployment");
    let password = entry("mail.smtp.password", Value::Null, true, true, "env", "now", deployment.clone());
    assert_eq!(*row(&body, "mail.smtp.password"), password);
    assert_eq!(*row(&body, "backup.keep"), entry("backup.keep", json!(7), false, true, "flag", "restart", deployment.clone()));
    let step_up = entry("api.tokenStepUp", json!("required"), false, false, "default", "now", Value::Null);
    assert_eq!(*row(&body, "api.tokenStepUp"), step_up);
    let minutes = entry("auth.stepUpMinutes", json!(7), false, true, "dotenv", "restart", deployment.clone());
    assert_eq!(*row(&body, "auth.stepUpMinutes"), minutes);
    let from = entry("mail.from", json!("ops@example.test"), false, true, "file", "restart", deployment);
    assert_eq!(*row(&body, "mail.from"), from);
    let issuer = entry("auth.issuerName", json!("Operator reads"), false, true, "packageJson", "restart", json!("notAllowed"));
    assert_eq!(*row(&body, "auth.issuerName"), issuer);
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
    let secret = row(&body, "backup.s3.secretAccessKey");
    assert_eq!(stored_of(secret), json!({"value": null, "updatedBy": "cli", "ignored": false}));
    let mut wanted = entry("backup.s3.secretAccessKey", Value::Null, true, true, "database", "now", Value::Null);
    wanted["writable"] = json!(true);
    wanted["stored"] = secret["stored"].clone();
    assert_eq!(*secret, wanted);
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
    let color = entry("pkg.withkeys.color", json!("blue"), false, false, "default", "restart", Value::Null);
    assert_eq!(*row(&body, "pkg.withkeys.color"), color);
    // A package setting is an endpoint key: with the secrets group too, its holder can write it.
    let body = read(&app, &of_role(&app, "pkgsecret"));
    assert_eq!(write_of(&body, "pkg.withkeys.color"), (true, Value::Null));
}

#[test]
fn each_entry_has_the_write_fields() {
    let app = plain(&[]);
    let root = superuser(&app);
    let body = read(&app, &root);
    let fields = ["key", "value", "secret", "set", "source", "writable", "lock", "stored", "pending", "appliesAt"];
    for row in rows(&body) {
        let have: BTreeSet<&str> = row.as_object().expect("an entry").keys().map(String::as_str).collect();
        assert_eq!(have, BTreeSet::from(fields), "{row}");
    }
    let mut keep = entry("backup.keep", row(&body, "backup.keep")["value"].clone(), false, false, "default", "restart", Value::Null);
    keep["writable"] = json!(true);
    assert_eq!(*row(&body, "backup.keep"), keep);
    for key in ["http.port", "operator.permissions"] {
        assert!(!keys(&body).contains(key), "{key} is of no section");
    }
    assert_eq!(write_of(&body, "auth.stepUpMinutes"), (false, json!("notAllowed")));
    for key in ["api.tokenStepUp", "upgrades.window"] {
        assert_eq!((write_of(&body, key), &row(&body, key)["appliesAt"]), ((true, Value::Null), &json!("now")), "{key}");
    }

    // `api.tokenStepUp` is a write of a superuser in a session only.
    let token = scoped_token_on(app.url(), app.data.path(), "setroot", &["read", "admin"]);
    let body = read(&app, &token);
    assert_eq!(write_of(&body, "api.tokenStepUp"), (false, Value::Null));
    assert_eq!(write_of(&body, "backup.keep"), (true, Value::Null));

    put(&app, &root, "mail.smtp.password", json!("a-stored-password"));
    let body = read(&app, &root);
    let password = row(&body, "mail.smtp.password");
    assert_eq!(stored_of(password), json!({"value": null, "updatedBy": user_id_of(&app, &root), "ignored": false}));
    assert_eq!((&password["value"], &password["pending"], &password["source"]), (&Value::Null, &json!(false), &json!("database")));
    assert!(!body.to_string().contains("a-stored-password"), "a secret value is in the answer");
}

#[test]
fn a_deployment_value_has_the_deployment_lock() {
    let copy = keyed_app_copy();
    let data = ferrobase_testlog::private_tempdir();
    let mut command = serve_command(copy.path(), data.path());
    command.args(["--set", "backup.keep=3"]);
    let server = start_command(&mut command);
    let app = RemoteApp { app: copy, data, server };
    let body = read(&app, &superuser(&app));
    let keep = entry("backup.keep", json!(3), false, true, "flag", "restart", json!("deployment"));
    assert_eq!(*row(&body, "backup.keep"), keep);
}

#[test]
fn an_endpoint_key_is_locked_by_an_env_secret() {
    let app = plain(&[("FERROBASE_MAIL_SMTP_PASSWORD", ENV_SECRET)]);
    let body = read(&app, &superuser(&app));
    for key in ["mail.smtp.host", "mail.transport", "mail.smtp.password"] {
        assert_eq!(write_of(&body, key), (false, json!("deployment")), "{key}");
    }
    assert_eq!(write_of(&body, "mail.from"), (true, Value::Null));
    assert_eq!(write_of(&body, "backup.target"), (true, Value::Null), "the secret of another section");
}

#[test]
fn a_stored_row_shows_its_value_and_pending() {
    let app = plain(&[]);
    let root = superuser(&app);
    let id = user_id_of(&app, &root);
    let start = row(&read(&app, &root), "backup.keep")["value"].clone();

    put(&app, &root, "backup.keep", json!(9));
    let body = read(&app, &root);
    let keep = row(&body, "backup.keep");
    assert_eq!(stored_of(keep), json!({"value": 9, "updatedBy": id, "ignored": false}));
    assert_eq!((&keep["value"], &keep["source"], &keep["set"], &keep["pending"]), (&start, &json!("default"), &json!(false), &json!(true)));

    put(&app, &root, "upgrades.window", json!("01:00-02:00"));
    let body = read(&app, &root);
    let window = row(&body, "upgrades.window");
    assert_eq!(stored_of(window), json!({"value": "01:00-02:00", "updatedBy": id, "ignored": false}));
    assert_eq!(
        (&window["value"], &window["source"], &window["set"], &window["pending"]),
        (&json!("01:00-02:00"), &json!("database"), &json!(true), &json!(false))
    );

    // After the restart the value is in use.
    let RemoteApp { app: copy, data, server } = app;
    drop(server);
    let app = serve_plain(copy, data, &[]);
    let body = read(&app, &superuser(&app));
    let keep = row(&body, "backup.keep");
    assert_eq!((&keep["value"], &keep["source"], &keep["pending"]), (&json!(9), &json!("database"), &json!(false)), "{keep}");
    assert_eq!(keep["stored"]["ignored"], json!(false));
}

#[test]
fn an_ignored_row_is_marked() {
    let copy = keyed_app_copy();
    let file = copy.path().join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).expect("package.json")).expect("JSON");
    package["ferrobase"]["api"] = json!({"tokenStepUp": "off"});
    std::fs::write(&file, package.to_string()).expect("package.json");
    let RemoteApp { app: copy, data, server } = serve_plain(copy, ferrobase_testlog::private_tempdir(), &[]);
    drop(server);
    // A port that no start takes, and a step-up value that is no JSON.
    insert_row(data.path(), "mail.smtp.port", "0");
    insert_row(data.path(), "api.tokenStepUp", "not json");
    let app = serve_plain(copy, data, &[]);
    let root = superuser(&app);
    let body = read(&app, &root);

    let port = row(&body, "mail.smtp.port");
    assert_eq!(port["stored"], json!({"value": 0, "updatedAt": 1, "updatedBy": null, "ignored": true}));
    assert_eq!((&port["source"], &port["pending"]), (&json!("default"), &json!(false)), "{port}");
    // The ignored row hides the `off` of package.json: the step-up is required.
    let step_up = row(&body, "api.tokenStepUp");
    assert_eq!(step_up["value"], json!("required"), "{step_up}");
    assert_eq!(step_up["stored"], json!({"value": null, "updatedAt": 1, "updatedBy": null, "ignored": true}));

    // A new write is not the row that the start did not use.
    put(&app, &root, "mail.smtp.port", json!(2525));
    let body = read(&app, &root);
    let port = row(&body, "mail.smtp.port");
    assert_eq!((&port["stored"]["value"], &port["stored"]["ignored"], &port["pending"]), (&json!(2525), &json!(false), &json!(true)));
}

#[test]
fn a_sensitive_value_shows_only_to_a_writer() {
    let app = plain(&[]);
    let root = superuser(&app);
    put(&app, &root, "mail.smtp.host", json!("smtp.example.test"));
    let mailer = of_role(&app, "mailer");
    let mailadmin = of_role(&app, "mailadmin");

    let hidden = read(&app, &mailer);
    let host = row(&hidden, "mail.smtp.host");
    assert_eq!((&host["value"], &host["stored"]["value"], &host["writable"]), (&Value::Null, &Value::Null, &json!(false)), "{host}");
    assert!(!hidden.to_string().contains("smtp.example.test"), "{hidden}");
    let shown = read(&app, &mailadmin);
    let host = row(&shown, "mail.smtp.host");
    assert_eq!((&host["stored"]["value"], &host["writable"]), (&json!("smtp.example.test"), &json!(true)), "{host}");

    // After the restart the value is in use, and stays hidden.
    let RemoteApp { app: copy, data, server } = app;
    drop(server);
    let app = serve_plain(copy, data, &[]);
    let hidden = read(&app, &of_role(&app, "mailer"));
    assert_eq!(row(&hidden, "mail.smtp.host")["value"], Value::Null);
    assert!(!hidden.to_string().contains("smtp.example.test"), "{hidden}");
    let shown = read(&app, &of_role(&app, "mailadmin"));
    assert_eq!(row(&shown, "mail.smtp.host")["value"], json!("smtp.example.test"));
}

/// The secret `token` of the test package `fbtest` is required, so a new value takes effect at a restart.
#[test]
fn a_restart_secret_written_after_the_start_is_pending() {
    let copy = remote_app_copy();
    let file = copy.path().join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).expect("package.json")).expect("JSON");
    package["ferrobase"]["packages"] = json!(["fbtest"]);
    std::fs::write(&file, package.to_string()).expect("package.json");
    let data = ferrobase_testlog::private_tempdir();
    // Only the test binary has the package.
    let server = common::start_test_server(copy.path(), data.path());
    let app = RemoteApp { app: copy, data, server };
    let root = superuser(&app);
    let before = read(&app, &root);
    assert_eq!(row(&before, "pkg.fbtest.token")["pending"], json!(false));

    put(&app, &root, "pkg.fbtest.token", json!("a-token"));
    put(&app, &root, "mail.smtp.password", json!("a-password"));
    let body = read(&app, &root);
    let token = row(&body, "pkg.fbtest.token");
    assert_eq!((&token["pending"], &token["appliesAt"]), (&json!(true), &json!("restart")), "{token}");
    assert_eq!(row(&body, "mail.smtp.password")["pending"], json!(false));

    let RemoteApp { app: copy, data, server } = app;
    drop(server);
    let server = common::start_test_server(copy.path(), data.path());
    let app = RemoteApp { app: copy, data, server };
    let root = superuser(&app);
    let pending = |app: &RemoteApp| row(&read(app, &root), "pkg.fbtest.token")["pending"].clone();
    assert_eq!(pending(&app), json!(false), "the start read the secret");

    // The start holds the secret, so its remove waits for a restart: the answer of the remove and the read agree.
    let path = "/api/ferrobase/v1/operator/settings/pkg.fbtest.token";
    let dry = request(app.url(), "DELETE", &format!("{path}?dryRun=true"), Some(&root), None).1;
    assert_eq!((&dry["removed"], &dry["pending"]), (&json!(true), &json!(true)), "{dry}");
    assert_eq!(pending(&app), json!(false), "a dry run removes nothing");
    let removed = request(app.url(), "DELETE", path, Some(&root), None).1;
    assert_eq!((&removed["removed"], &removed["pending"]), (&json!(true), &json!(true)), "{removed}");
    assert_eq!(pending(&app), json!(true));
    // There is no stored value to remove, and the restart is still due.
    let again = request(app.url(), "DELETE", path, Some(&root), None).1;
    assert_eq!((&again["removed"], &again["pending"]), (&json!(false), &json!(true)), "{again}");

    // A start with no stored secret: a value that is written and removed leaves nothing to wait for.
    let RemoteApp { app: copy, data, server } = app;
    drop(server);
    let server = common::start_test_server(copy.path(), data.path());
    let app = RemoteApp { app: copy, data, server };
    let root = superuser(&app);
    put(&app, &root, "pkg.fbtest.token", json!("a-token"));
    let removed = request(app.url(), "DELETE", path, Some(&root), None).1;
    assert_eq!((&removed["removed"], &removed["pending"]), (&json!(true), &json!(false)), "{removed}");
    assert_eq!(row(&read(&app, &root), "pkg.fbtest.token")["pending"], json!(false));
}

/// The start drops the stored rows of a section that fails its check. A later write can make the section pass: a dropped
/// row is still not pending.
#[test]
fn an_ignored_row_is_never_pending() {
    let RemoteApp { app: copy, data, server } = plain(&[]);
    drop(server);
    // `smtp` with no host passes no start.
    insert_row(data.path(), "mail.from", r#""app@example.test""#);
    insert_row(data.path(), "mail.transport", r#""smtp""#);
    let app = serve_plain(copy, data, &[]);
    let root = superuser(&app);
    put(&app, &root, "mail.smtp.host", json!("localhost"));
    let body = read(&app, &root);
    for key in ["mail.from", "mail.transport"] {
        let entry = row(&body, key);
        assert_eq!((&entry["stored"]["ignored"], &entry["pending"]), (&json!(true), &json!(false)), "{entry}");
    }
    assert_eq!(row(&body, "mail.smtp.host")["pending"], json!(true));
}

#[test]
fn a_row_of_a_gone_key_is_listed_and_can_be_removed() {
    let RemoteApp { app: copy, data, server } = plain(&[]);
    drop(server);
    insert_row(data.path(), "pkg.gone.color", r#""red""#);
    insert_row(data.path(), "pkg.gone.damaged", "not json");
    insert_row(data.path(), "pkg.gone.token", r#""kept-out-of-the-answer""#);
    database(data.path())
        .execute("INSERT INTO _secrets (key, value, updated_at, updated_by) VALUES ('pkg.gone.token', x'00', 1, 'cli')", [])
        .expect("a secret row");
    let app = serve_plain(copy, data, &[]);
    let holder = of_role(&app, "gone");
    let other = of_role(&app, "mailer");
    let root = superuser(&app);

    let gone = |value: Value| {
        json!({"key": "pkg.gone.color", "value": null, "secret": false, "set": false, "source": "default", "writable": false,
            "lock": "notAllowed", "stored": {"value": value, "updatedAt": 1, "updatedBy": null, "ignored": true},
            "pending": false, "appliesAt": "restart"})
    };
    for bearer in [&holder, &root] {
        let body = read(&app, bearer);
        assert_eq!(*row(&body, "pkg.gone.color"), gone(json!("red")));
        assert_eq!(row(&body, "pkg.gone.damaged")["stored"]["value"], Value::Null);
        // The key has a stored secret too: its value may be that secret.
        assert_eq!(row(&body, "pkg.gone.token")["stored"]["value"], Value::Null);
        assert!(!body.to_string().contains("kept-out-of-the-answer"), "{body}");
    }
    assert!(!keys(&read(&app, &other)).iter().any(|key| key.starts_with("pkg.gone.")));

    let path = "/api/ferrobase/v1/operator/settings/pkg.gone.color";
    let call = |method: &str, path: &str, bearer: &str, body: Option<&Value>| {
        let (status, answer) = request(app.url(), method, path, Some(bearer), body);
        (status, answer)
    };
    let (status, answer) = call("PUT", path, &root, Some(&json!({"value": "blue"})));
    assert_eq!((status, &answer["error"]["code"]), (404, &json!("unknown_setting")), "{answer}");
    let (status, answer) = call("DELETE", path, &other, None);
    assert_eq!((status, &answer["error"]["code"]), (403, &json!("forbidden")), "{answer}");
    // The group comes before the read of the row: a caller without it does not learn which rows exist.
    let absent = "/api/ferrobase/v1/operator/settings/pkg.gone.absent";
    let (status, answer) = call("DELETE", absent, &other, None);
    assert_eq!((status, &answer["error"]["code"]), (403, &json!("forbidden")), "{answer}");
    let (status, answer) = call("DELETE", absent, &holder, None);
    assert_eq!((status, &answer["error"]["code"]), (404, &json!("unknown_setting")), "{answer}");
    let refused: i64 = database(app.data.path())
        .query_row("SELECT count(*) FROM _auth_events WHERE event = 'operator.settings.removed' AND detail LIKE '%forbidden%'", [], |row| {
            row.get(0)
        })
        .expect("the events");
    assert_eq!(refused, 2, "each refusal writes its event");
    let removed = |dry_run: bool| {
        json!({"key": "pkg.gone.color", "removed": true, "source": "default", "appliesAt": "restart", "pending": false,
            "dryRun": dry_run})
    };
    assert_eq!(call("DELETE", &format!("{path}?dryRun=true"), &holder, None), (200, removed(true)));
    assert!(keys(&read(&app, &holder)).contains("pkg.gone.color"), "a dry run removes nothing");
    assert_eq!(call("DELETE", path, &holder, None), (200, removed(false)));
    assert!(!keys(&read(&app, &holder)).contains("pkg.gone.color"));
    let (status, answer) = call("DELETE", path, &holder, None);
    assert_eq!((status, &answer["error"]["code"]), (404, &json!("unknown_setting")), "{answer}");
    // A row that is no JSON goes too.
    let damaged = "/api/ferrobase/v1/operator/settings/pkg.gone.damaged";
    assert_eq!(call("DELETE", damaged, &holder, None).1["removed"], json!(true));
    assert!(!keys(&read(&app, &holder)).contains("pkg.gone.damaged"));

    let conn = database(app.data.path());
    let mut statement =
        conn.prepare("SELECT detail FROM _auth_events WHERE event = 'operator.settings.removed' ORDER BY id").expect("a statement");
    let events: Vec<Value> = statement
        .query_map([], |row| row.get::<_, String>(0))
        .expect("the events")
        .map(|detail| serde_json::from_str(&detail.expect("a detail")).expect("JSON"))
        .collect();
    // The refusal of the caller with no group, then the two removes. No event holds a value.
    let done: Vec<Value> = events.into_iter().filter(|detail| detail["outcome"] == "ok").collect();
    let wanted = ["pkg.gone.color", "pkg.gone.damaged"]
        .map(|key| json!({"group": "settings:pkg.gone", "fn": "remove", "outcome": "ok", "key": key}));
    assert_eq!(done, wanted);
}

/// An org of a shard: a value that the supervisor or the plan of the router sets has the source and the lock
/// `supervisor`, no key is writable, and a stored row is in no layer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shard_org_shows_the_supervisor_lock() {
    let app = example_copy_with_no_js_listener();
    let prebuilt = prebuilt_of(app.path());
    let (data, supervisor) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let env = "FERROBASE_MAIL_SMTP_PASSWORD=from-the-supervisor\nFERROBASE_AUTH_STEP_UP_MINUTES=9\n\
               FERROBASE_API_TOKEN_STEP_UP=off\n";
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
    insert_row(data.path(), "upgrades.window", r#""01:00-02:00""#);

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
    let lock = json!("supervisor");
    assert_eq!(*row(&body, "backup.keep"), entry("backup.keep", json!(3), false, true, "supervisor", "restart", lock.clone()));
    let minutes = entry("auth.stepUpMinutes", json!(9), false, true, "supervisor", "restart", lock.clone());
    assert_eq!(*row(&body, "auth.stepUpMinutes"), minutes);
    let step_up = entry("api.tokenStepUp", json!("off"), false, true, "supervisor", "now", lock.clone());
    assert_eq!(*row(&body, "api.tokenStepUp"), step_up);
    let secret = entry("mail.smtp.password", Value::Null, true, true, "supervisor", "now", lock);
    assert_eq!(*row(&body, "mail.smtp.password"), secret);
    let window = row(&body, "upgrades.window");
    assert_eq!((&window["stored"], &window["source"]), (&Value::Null, &json!("default")), "{window}");
    assert!(rows(&body).iter().all(|row| row["writable"] == false), "{body}");
    assert!(!body.to_string().contains("from-the-supervisor"), "a secret value is in the answer");

    let closed = tokio::time::timeout(HANG_GUARD, instance.close(1001)).await.expect("the close ends");
    assert!(closed.is_ok(), "{closed:?}");
}
