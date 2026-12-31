//! The write routes of the operator API (plan G16 PR 3). `PUT operator/mfa` runs on the change gate: its group before
//! the body, the body, the dry run, the step-up check, then the write. The last test opens an org of a shard.
//!
//! Test rules: no sleep, no poll, no time bound, no fixed port. `HANG_GUARD` is a failure path only.
use std::collections::BTreeSet;
use std::io::{BufRead as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use ferrobase::{AuthServe, Embedding, Instance, InstanceSpec, Settings};
use ferrobase_auth::test_support::SettingsPatch;
use ferrobase_js::EngineCounts;
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

use crate::common::in_process::{backup_in, convert_service, org_layers, prebuilt_of};
use crate::common::operator_scene::{OperatorScene, code, refusal};
use crate::common::shard::example_copy_with_no_js_listener;
use crate::common::{self, serve_command, start_command};
use crate::remote_support::{RemoteApp, email_of, remote_app_copy, request, scoped_token_on};
use crate::stored_settings::Logged;

/// `owner` holds `mfa`; `member` holds `backups` only.
const PERMISSIONS: &str = r#"{"owner": ["mfa"], "member": ["backups"]}"#;

/// The settings of the scene (`operator_scene::patch`) with the permissions `permissions`.
fn scene_patch(permissions: &str) -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,member")
        .set("operator.permissions", permissions)
        .set("auth.stepUpMinutes", "10")
        .set("auth.accessTokenSeconds", "3600")
}

async fn put_mfa(scene: &OperatorScene, bearer: &str, grants: &[&str], body: &Value) -> (u16, Value) {
    let headers: Vec<(&str, &str)> = grants.iter().map(|grant| ("x-ferrobase-step-up", *grant)).collect();
    let answer = scene.send("PUT", "operator/mfa", Some(bearer), &headers, Some(body)).await;
    (answer.0, answer.2)
}

async fn require_mfa(scene: &OperatorScene, bearer: &str) -> Value {
    let (status, _, body) = scene.send("GET", "operator/mfa", Some(bearer), &[], None).await;
    assert_eq!(status, 200, "{body}");
    body["requireMfa"].clone()
}

fn events_of(scene: &OperatorScene) -> BTreeSet<String> {
    let of_mfa = |name: &str| name == "operator.mfa.set" || name == "mfa.required_changed";
    scene.auth.events().into_iter().filter(|event| of_mfa(&event.event)).map(|event| event.event).collect()
}

#[tokio::test]
async fn the_mfa_write_needs_its_group_and_step_up() {
    let scene = OperatorScene::start_with(scene_patch(PERMISSIONS)).await;
    let (_, holder) = scene.user("owner").await;
    let (member, other) = scene.user("member").await;
    let on = json!({"requireMfa": true});

    let answer = put_mfa(&scene, &holder.access_token, &[], &json!({"requireMfa": true, "dryRun": true})).await;
    assert_eq!(answer, (200, json!({"requireMfa": true, "dryRun": true})));
    assert_eq!(require_mfa(&scene, &holder.access_token).await, json!(false), "a dry run writes nothing");
    assert_eq!(events_of(&scene), BTreeSet::new(), "a dry run writes no event");

    for body in [json!({"requireMfa": "x"}), json!({"requireMfa": true, "x": 1}), json!({})] {
        let (status, answer) = put_mfa(&scene, &holder.access_token, &[], &body).await;
        assert_eq!((status, code(&answer)), (400, "invalid_request"), "{body}");
        assert_eq!(answer["error"]["message"], "the body is {requireMfa, dryRun?} with no other key", "{body}");
    }

    let (status, answer) = put_mfa(&scene, &other.access_token, &[], &on).await;
    assert_eq!((status, code(&answer)), (403, "forbidden"), "{answer}");
    let refused: Vec<_> = scene.auth.events().into_iter().filter(|event| event.event == "operator.mfa.set").collect();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].user.as_deref(), Some(member.id.as_str()));
    assert_eq!((&refused[0].detail["group"], &refused[0].detail["outcome"]), (&json!("mfa"), &json!("forbidden")), "{refused:?}");

    assert_eq!(put_mfa(&scene, &holder.access_token, &[], &on).await, (200, json!({"requireMfa": true, "dryRun": false})));
    assert_eq!(require_mfa(&scene, &holder.access_token).await, json!(true));
    assert_eq!(events_of(&scene), BTreeSet::from(["mfa.required_changed".to_string(), "operator.mfa.set".to_string()]));

    scene.auth.clock().advance(Duration::from_secs(11 * 60));
    let off = json!({"requireMfa": false});
    let (status, answer) = put_mfa(&scene, &holder.access_token, &[], &off).await;
    assert_eq!((status, code(&answer)), (403, "reauth_required"), "a stale proof: {answer}");
    assert_eq!(require_mfa(&scene, &holder.access_token).await, json!(true), "nothing changed");
    let answer = put_mfa(&scene, &holder.access_token, &[], &json!({"requireMfa": false, "dryRun": true})).await;
    assert_eq!(answer, (200, json!({"requireMfa": false, "dryRun": true})), "a dry run needs no step-up");
}

#[tokio::test]
async fn a_token_needs_a_grant_of_mfa_for_the_mfa_write() {
    let scene = OperatorScene::start().await;
    let (root, signed) = scene.superuser().await;
    let token = scene.auth.api_token(&root, &["read", "admin"]).await;
    let on = json!({"requireMfa": true});
    let (status, answer) = put_mfa(&scene, &token, &[], &on).await;
    assert_eq!((status, code(&answer), &answer["error"]["reason"]), (403, "reauth_required", &json!("grant_missing")));
    let body = json!({"group": "mfa", "fn": "set"});
    let grant = scene.send("POST", "operator/grants", Some(&signed.access_token), &[], Some(&body)).await;
    assert_eq!(grant.0, 201, "{}", grant.2);
    let grant = grant.2["grant"].as_str().expect("a grant").to_string();
    assert_eq!(put_mfa(&scene, &token, &[&grant], &on).await, (200, json!({"requireMfa": true, "dryRun": false})));
}

/// The gate answers a superuser's API token on a change of a superuser session with `session_only`, not `forbidden`.
/// The test route asks for a grantable step-up, so only the gate can give this answer.
#[tokio::test]
async fn a_change_of_a_superuser_session_is_session_only_for_a_token() {
    let scene = OperatorScene::start_with(scene_patch(r#"{"member": ["settings:api"]}"#)).await;
    let (root, signed) = scene.superuser().await;
    let token = scene.auth.api_token(&root, &["read", "admin"]).await;
    let path = "operator/_test/session-change";
    let answer = scene.send("POST", path, Some(&token), &[], None).await;
    assert_eq!((refusal(&answer), &answer.2["error"]["reason"]), ((403, "reauth_required"), &json!("session_only")));
    let events = |scene: &OperatorScene| {
        let kind = "operator.settings.api_token_step_up";
        scene.auth.events().into_iter().filter(|event| event.event == kind).collect::<Vec<_>>()
    };
    assert!(events(&scene).is_empty(), "session_only is no forbidden: {:?}", events(&scene));

    let (member, other) = scene.user("member").await;
    let answer = scene.send("POST", path, Some(&other.access_token), &[], None).await;
    assert_eq!(refusal(&answer), (403, "forbidden"), "a holder of settings:api who is no superuser");
    let rows = events(&scene);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].user.as_deref(), Some(member.id.as_str()));
    assert_eq!((&rows[0].detail["group"], &rows[0].detail["outcome"]), (&json!("settings:api"), &json!("forbidden")));

    let answer = scene.send("POST", path, Some(&signed.access_token), &[], None).await;
    assert_eq!((answer.0, &answer.2), (200, &json!({"proof": "session"})));
}

/// Each of `requests` (method, path below `operator/`, body) of a superuser in an org of a shard whose supervisor env
/// file is `env`.
async fn shard_requests(env: &str, requests: &[(&str, &str, Option<Value>)]) -> Vec<(u16, Value)> {
    let app = example_copy_with_no_js_listener();
    let prebuilt = prebuilt_of(app.path());
    let (data, supervisor) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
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
            layers: org_layers(supervisor.path(), env),
            log_routes: ferrobase_log::LogRoutes::new(false),
            supervisor: std::sync::Arc::new(ferrobase_packages::supervisor::NoSupervisor),
            convert: convert_service(),
        },
    };
    let instance = tokio::time::timeout(HANG_GUARD, Instance::open(spec)).await.expect("the open ends").expect("an open").instance;
    let access = common::token_for(data.path(), "shardroot");
    common::auth_json(data.path(), &["set-superuser", "--user", "shardroot@example.test", "--on"], "");

    let mut answers = Vec::new();
    for (method, path, body) in requests {
        let body = body.as_ref().map_or_else(axum::body::Body::empty, |body| axum::body::Body::from(body.to_string()));
        let mut request = axum::http::Request::builder()
            .method(*method)
            .uri(format!("/api/ferrobase/v1/operator/{path}"))
            .header("authorization", format!("Bearer {access}"))
            .header("content-type", "application/json")
            .body(body)
            .expect("a request");
        let peer: std::net::SocketAddr = "127.0.0.1:5000".parse().expect("an address");
        request.extensions_mut().insert(axum::extract::ConnectInfo(peer));
        let answer = tokio::time::timeout(HANG_GUARD, tower::ServiceExt::oneshot(instance.router(), request))
            .await
            .expect("an answer before the guard")
            .expect("an answer");
        let status = answer.status().as_u16();
        let bytes = axum::body::to_bytes(answer.into_body(), usize::MAX).await.expect("a body");
        answers.push((status, serde_json::from_slice(&bytes).expect("JSON")));
    }
    let closed = tokio::time::timeout(HANG_GUARD, instance.close(1001)).await.expect("the close ends");
    assert!(closed.is_ok(), "{closed:?}");
    answers
}

/// `PUT mfa` in an org of a shard: the answers of a dry run and of the write.
async fn shard_put_mfa(env: &str) -> [(u16, Value); 2] {
    let dry = ("PUT", "mfa", Some(json!({"requireMfa": false, "dryRun": true})));
    let write = ("PUT", "mfa", Some(json!({"requireMfa": false})));
    shard_requests(env, &[dry, write]).await.try_into().expect("two answers")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_mfa_write_of_a_shard_org_keeps_its_rule() {
    for (status, body) in shard_put_mfa("FERROBASE_REQUIRE_MFA=true\n").await {
        assert_eq!((status, code(&body)), (403, "shard_level_key"), "{body}");
    }
    let [dry, written] = shard_put_mfa("").await;
    assert_eq!(dry, (200, json!({"requireMfa": false, "dryRun": true})));
    assert_eq!(written, (200, json!({"requireMfa": false, "dryRun": false})));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_org_of_a_shard_refuses_each_settings_write() {
    let value = |value: Value| Some(json!({ "value": value }));
    let requests = [
        ("PUT", "settings/backup.keep", value(json!(9))),
        ("PUT", "settings/upgrades.auto", value(json!("on"))),
        ("PUT", "settings/api.tokenStepUp", Some(json!({"value": "off", "dryRun": true}))),
        ("DELETE", "settings/backup.keep", None),
        ("DELETE", "settings/upgrades.auto?dryRun=true", None),
        ("PUT", "settings/nope.key", value(json!(1))),
    ];
    for ((method, path, _), (status, body)) in requests.iter().zip(shard_requests("", &requests).await) {
        assert_eq!((status, code(&body)), (409, "settings_supervised"), "{method} {path}: {body}");
    }
}

// The writes of the stored settings, on a real `serve`.

/// The roles of the settings scene: each holds the groups of its name below.
const ROLES: &str = "auth.roles=owner,member,viewer,mailer,mailadmin,upgrader,packer,pkgread,pkgsecret,apirole";
const SETTING_PERMISSIONS: &str = concat!(
    r#"operator.permissions={"member":["settings:backup"],"viewer":["backups"],"mailer":["settings:mail"],"#,
    r#""mailadmin":["settings:mail","secrets:mail"],"upgrader":["settings:upgrades"],"#,
    r#""packer":["settings:upgrades","packages"],"pkgread":["settings:pkg.withkeys"],"#,
    r#""pkgsecret":["settings:pkg.withkeys","secrets:pkg.withkeys"],"apirole":["settings:api"]}"#
);

/// What a settings scene sets on its `serve`, beside the roles and the permissions.
#[derive(Default, Clone)]
struct Scene<'a> {
    args: &'a [&'a str],
    env: &'a [(&'a str, &'a str)],
    dotenv: Option<&'a str>,
    file: Option<&'a str>,
}

fn private_file(path: &Path, text: &str) {
    std::fs::write(path, text).expect("a write");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("the mode");
}

fn start_server(app: &Path, data: &Path, scene: &Scene<'_>) -> common::Server {
    let mut command = serve_command(app, data);
    command.args(["--set", ROLES, "--set", SETTING_PERMISSIONS]).args(scene.args);
    command.envs(scene.env.iter().copied());
    start_command(&mut command)
}

fn serve_scene(scene: Scene<'_>) -> RemoteApp {
    let app = remote_app_copy();
    let data = ferrobase_testlog::private_tempdir();
    if let Some(text) = scene.dotenv {
        private_file(&data.path().join(".env"), text);
    }
    if let Some(text) = scene.file {
        private_file(&data.path().join("ferrobase.toml"), text);
    }
    let withkeys = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ops/withkeys");
    common::copy_dir(&withkeys, &app.path().join("packages/withkeys"));
    let server = start_server(app.path(), data.path(), &scene);
    RemoteApp { app, data, server }
}

/// The session token of a new user of `role`.
fn of_role(app: &RemoteApp, role: &str) -> String {
    let name = format!("set{role}");
    app.user(&name);
    common::auth_json(app.data.path(), &["set-role", "--user", &email_of(&name), "--role", role], "");
    app.sign_in(&name).access
}

fn root(app: &RemoteApp) -> String {
    let email = app.user("setroot");
    common::auth_json(app.data.path(), &["set-superuser", "--user", &email, "--on"], "");
    app.sign_in("setroot").access
}

fn database(data: &Path) -> rusqlite::Connection {
    ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
        .expect("the database")
}

/// Makes the step-up proof of each session old.
fn stale(app: &RemoteApp) {
    database(app.data.path()).execute("UPDATE _sessions SET proved_at = 0", []).expect("the old proof");
}

/// The stored value text of `key`.
fn stored(app: &RemoteApp, key: &str) -> Option<String> {
    database(app.data.path())
        .prepare("SELECT value FROM _settings WHERE key = ?1")
        .expect("a statement")
        .query_map([key], |row| row.get::<_, String>(0))
        .expect("the row")
        .next()
        .map(|value| value.expect("a text"))
}

/// The operator events of `kind_prefix`, in their order: the kind and the detail.
fn operator_events(app: &RemoteApp, kind_prefix: &str) -> Vec<(String, Value)> {
    let conn = database(app.data.path());
    let mut statement = conn.prepare("SELECT event, detail FROM _auth_events ORDER BY id").expect("a statement");
    let rows = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))).expect("the events");
    rows.map(|row| row.expect("a row"))
        .filter(|(event, _)| event.starts_with(kind_prefix))
        .map(|(event, detail)| (event, serde_json::from_str(&detail).expect("JSON")))
        .collect()
}

fn send(app: &RemoteApp, method: &str, path: &str, bearer: &str, body: Option<&Value>) -> (u16, Value) {
    request(app.url(), method, &format!("/api/ferrobase/v1/operator/{path}"), Some(bearer), body)
}

fn put(app: &RemoteApp, bearer: &str, key: &str, value: Value) -> (u16, Value) {
    send(app, "PUT", &format!("settings/{key}"), bearer, Some(&json!({ "value": value })))
}

fn delete(app: &RemoteApp, bearer: &str, key: &str) -> (u16, Value) {
    send(app, "DELETE", &format!("settings/{key}"), bearer, None)
}

fn answer_code(answer: &(u16, Value)) -> (u16, &str) {
    (answer.0, code(&answer.1))
}

/// `PUT` with a grant of the step-up header.
fn put_with_grant(app: &RemoteApp, bearer: &str, grant: &str, key: &str, value: Value) -> (u16, Value) {
    let url = format!("{}/api/ferrobase/v1/operator/settings/{key}", app.url());
    let sent = ureq::put(&url)
        .set("Authorization", &format!("Bearer {bearer}"))
        .set("x-ferrobase-step-up", grant)
        .set("Content-Type", "application/json")
        .send_string(&json!({ "value": value }).to_string());
    let response = match sent {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("PUT {key}: {error}"),
    };
    let status = response.status();
    let body = serde_json::from_str(&response.into_string().expect("a body")).expect("JSON");
    (status, body)
}

fn grant(app: &RemoteApp, session: &str, group: &str, function: &str) -> String {
    let body = json!({"group": group, "fn": function});
    let (status, answer) = send(app, "POST", "grants", session, Some(&body));
    assert_eq!(status, 201, "{answer}");
    answer["grant"].as_str().expect("a grant").to_string()
}

#[test]
fn a_superuser_session_writes_and_removes_a_restart_key() {
    let app = serve_scene(Scene::default());
    let root = root(&app);
    let written = json!({"key": "backup.keep", "value": 9, "source": "database", "appliesAt": "restart", "pending": true,
        "dryRun": false});
    assert_eq!(put(&app, &root, "backup.keep", json!(9)), (200, written));
    assert_eq!(stored(&app, "backup.keep").as_deref(), Some("9"));
    let removed = json!({"key": "backup.keep", "removed": true, "source": "default", "appliesAt": "restart",
        "pending": false, "dryRun": false});
    assert_eq!(delete(&app, &root, "backup.keep"), (200, removed));
    assert_eq!(stored(&app, "backup.keep"), None);
    let events = operator_events(&app, "operator.settings.");
    let set = json!({"group": "settings:backup", "fn": "set", "outcome": "ok", "key": "backup.keep", "value": 9, "old": 7});
    let remove = json!({"group": "settings:backup", "fn": "remove", "outcome": "ok", "key": "backup.keep", "old": 9});
    assert_eq!(events, [("operator.settings.set".to_string(), set), ("operator.settings.removed".to_string(), remove)]);
}

#[test]
fn a_dry_run_writes_nothing_and_needs_no_step_up() {
    let app = serve_scene(Scene::default());
    let root = root(&app);
    assert_eq!(put(&app, &root, "backup.keep", json!(4)).0, 200);
    stale(&app);
    let body = json!({"value": 9, "dryRun": true});
    let dry = json!({"key": "backup.keep", "value": 9, "source": "database", "appliesAt": "restart", "pending": true,
        "dryRun": true});
    assert_eq!(send(&app, "PUT", "settings/backup.keep", &root, Some(&body)), (200, dry));
    let dry = json!({"key": "backup.keep", "removed": true, "source": "default", "appliesAt": "restart", "pending": false,
        "dryRun": true});
    assert_eq!(send(&app, "DELETE", "settings/backup.keep?dryRun=true", &root, None), (200, dry));
    assert_eq!(stored(&app, "backup.keep").as_deref(), Some("4"));
    assert_eq!(operator_events(&app, "operator.settings.").len(), 1, "a dry run writes no event");
}

#[test]
fn a_write_needs_step_up() {
    let app = serve_scene(Scene::default());
    let root = root(&app);
    stale(&app);
    for answer in [put(&app, &root, "backup.keep", json!(9)), delete(&app, &root, "backup.keep")] {
        assert_eq!(answer_code(&answer), (403, "reauth_required"), "{}", answer.1);
        assert_eq!(answer.1["error"]["reason"], Value::Null, "{}", answer.1);
    }
    assert_eq!(stored(&app, "backup.keep"), None);
}

#[test]
fn a_deployment_value_refuses_and_the_twin_writes() {
    let sources = [
        (Scene { args: &["--set", "backup.keep=3"], ..Scene::default() }, "a flag"),
        (Scene { env: &[("FERROBASE_BACKUP_KEEP", "3")], ..Scene::default() }, "the environment"),
        (Scene { dotenv: Some("FERROBASE_BACKUP_KEEP=3\n"), ..Scene::default() }, "the .env file"),
        (Scene { file: Some("[backup]\nkeep = 3\n"), ..Scene::default() }, "the configuration file"),
    ];
    for (scene, kind) in sources {
        let app = serve_scene(scene);
        let root = root(&app);
        for answer in [put(&app, &root, "backup.keep", json!(9)), delete(&app, &root, "backup.keep")] {
            assert_eq!(answer_code(&answer), (409, "set_by_deployment"), "{kind}: {}", answer.1);
            let message = answer.1["error"]["message"].as_str().expect("a message");
            assert!(message.contains("backup.keep") && message.contains(kind) && !message.contains('3'), "{message}");
        }
        assert_eq!(stored(&app, "backup.keep"), None);
    }
    let app = serve_scene(Scene::default());
    let root = root(&app);
    assert_eq!(put(&app, &root, "backup.keep", json!(9)).0, 200);
    assert_eq!(delete(&app, &root, "backup.keep").0, 200);
}

#[test]
fn the_token_step_up_is_a_superuser_session_write() {
    let app = serve_scene(Scene::default());
    let root = root(&app);
    let token = scoped_token_on(app.url(), app.data.path(), "setroot", &["read", "admin"]);
    let before = put(&app, &token, "backup.keep", json!(8));
    assert_eq!((answer_code(&before), &before.1["error"]["reason"]), ((403, "reauth_required"), &json!("grant_missing")));

    let granted = grant(&app, &root, "settings:api", "set");
    for answer in
        [put(&app, &token, "api.tokenStepUp", json!("off")), put_with_grant(&app, &token, &granted, "api.tokenStepUp", json!("off"))]
    {
        assert_eq!((answer_code(&answer), &answer.1["error"]["reason"]), ((403, "reauth_required"), &json!("session_only")));
    }
    let answer = put(&app, &of_role(&app, "apirole"), "api.tokenStepUp", json!("off"));
    assert_eq!(answer_code(&answer), (403, "forbidden"), "{}", answer.1);

    let written = json!({"key": "api.tokenStepUp", "value": "off", "source": "database", "appliesAt": "now",
        "pending": false, "dryRun": false});
    assert_eq!(put(&app, &root, "api.tokenStepUp", json!("off")), (200, written));
    let ok: Vec<(String, Value)> =
        operator_events(&app, "operator.settings.api_token_step_up").into_iter().filter(|(_, detail)| detail["outcome"] == "ok").collect();
    let detail = json!({"group": "settings:api", "fn": "set", "outcome": "ok", "key": "api.tokenStepUp", "old": "required",
        "new": "off"});
    assert_eq!(ok, [("operator.settings.api_token_step_up".to_string(), detail)]);
    // Live: the token needs no grant now, and still cannot change the setting of the step-up.
    assert_eq!(put(&app, &token, "backup.keep", json!(8)).0, 200);
    let answer = put(&app, &token, "api.tokenStepUp", json!("required"));
    assert_eq!((answer_code(&answer), &answer.1["error"]["reason"]), ((403, "reauth_required"), &json!("session_only")));

    let removed = json!({"key": "api.tokenStepUp", "removed": true, "source": "default", "appliesAt": "now",
        "pending": false, "dryRun": false});
    assert_eq!(delete(&app, &root, "api.tokenStepUp"), (200, removed));
    let answer = put(&app, &token, "backup.keep", json!(6));
    assert_eq!(answer_code(&answer), (403, "reauth_required"), "the removal is live: {}", answer.1);
}

#[test]
fn an_endpoint_key_needs_the_secret_group_and_no_env_secret() {
    let env: &[(&str, &str)] = &[("FERROBASE_MAIL_SMTP_PASSWORD", "from-env"), ("FERROBASE_PKG_WITHKEYS_API_KEY", "from-env")];
    let app = serve_scene(Scene { env, ..Scene::default() });
    let (mailer, root) = (of_role(&app, "mailer"), root(&app));
    let answer = put(&app, &mailer, "mail.smtp.host", json!("localhost"));
    assert_eq!(answer_code(&answer), (403, "forbidden"), "{}", answer.1);
    assert_eq!(put(&app, &mailer, "mail.from", json!("app@example.test")).0, 200);
    for answer in [put(&app, &root, "mail.smtp.host", json!("localhost")), put(&app, &root, "pkg.withkeys.color", json!("red"))] {
        assert_eq!(answer_code(&answer), (409, "set_by_deployment"), "{}", answer.1);
        assert!(!answer.1.to_string().contains("from-env"), "{}", answer.1);
    }
    // A remove passes that rule; here no row is stored.
    let answer = delete(&app, &root, "mail.smtp.host");
    assert_eq!((answer.0, &answer.1["removed"]), (200, &json!(false)), "{}", answer.1);

    let app = serve_scene(Scene::default());
    let answer = put(&app, &of_role(&app, "mailer"), "mail.smtp.host", json!("localhost"));
    assert_eq!(answer_code(&answer), (403, "forbidden"), "{}", answer.1);
    assert_eq!(put(&app, &of_role(&app, "mailadmin"), "mail.smtp.host", json!("localhost")).0, 200);
    let answer = put(&app, &of_role(&app, "pkgread"), "pkg.withkeys.color", json!("red"));
    assert_eq!(answer_code(&answer), (403, "forbidden"), "{}", answer.1);
    let answer = put(&app, &of_role(&app, "pkgsecret"), "pkg.withkeys.color", json!("red"));
    assert_eq!((answer.0, &answer.1["appliesAt"]), (200, &json!("restart")), "{}", answer.1);
}

/// C1 after the deployment took over a secret: the start does not use a stored endpoint, GET tells so, and a remove
/// takes the row away.
#[test]
fn a_stored_endpoint_under_a_secret_of_the_deployment_is_ignored_and_can_be_removed() {
    let app = serve_scene(Scene::default());
    let session = root(&app);
    for (key, value) in [("mail.smtp.host", "planted.example"), ("mail.from", "app@example.test")] {
        assert_eq!(put(&app, &session, key, json!(value)).0, 200, "{key}");
    }
    let RemoteApp { app: dir, data, server } = app;
    drop(server);
    let env: &[(&str, &str)] = &[("FERROBASE_MAIL_SMTP_PASSWORD", "from-env")];
    let server = start_server(dir.path(), data.path(), &Scene { env, ..Scene::default() });
    let app = RemoteApp { app: dir, data, server };
    let session = root(&app);

    let row = settings_row(&app, &session, "mail.smtp.host");
    assert_eq!((&row["value"], &row["source"], &row["pending"]), (&Value::Null, &json!("default"), &json!(false)), "{row}");
    assert_eq!((&row["stored"]["value"], &row["stored"]["ignored"]), (&json!("planted.example"), &json!(true)), "{row}");
    assert_eq!(row["lock"], "deployment", "{row}");
    assert_eq!(settings_row(&app, &session, "mail.from")["source"], "database");

    // A write of the endpoint stays refused; a key that is no endpoint takes writes.
    let answer = put(&app, &session, "mail.smtp.host", json!("other.example"));
    assert_eq!(answer_code(&answer), (409, "set_by_deployment"), "{}", answer.1);
    assert_eq!(put(&app, &session, "mail.from", json!("b@example.test")).0, 200);
    let answer = delete(&app, &session, "mail.smtp.host");
    assert_eq!((answer.0, &answer.1["removed"], &answer.1["pending"]), (200, &json!(true), &json!(false)), "{}", answer.1);
    assert_eq!(stored(&app, "mail.smtp.host"), None);
}

#[test]
fn an_upgrades_key_needs_the_packages_group_and_applies_now() {
    let app = serve_scene(Scene::default());
    let answer = put(&app, &of_role(&app, "upgrader"), "upgrades.window", json!("01:00-02:00"));
    assert_eq!(answer_code(&answer), (403, "forbidden"), "{}", answer.1);
    let written = json!({"key": "upgrades.window", "value": "01:00-02:00", "source": "database", "appliesAt": "now",
        "pending": false, "dryRun": false});
    assert_eq!(put(&app, &of_role(&app, "packer"), "upgrades.window", json!("01:00-02:00")), (200, written));
}

#[test]
fn the_refusals_come_in_their_order() {
    let app = serve_scene(Scene::default());
    let root = root(&app);
    let answer = put(&app, &root, "nope.key", json!(1));
    assert_eq!(answer_code(&answer), (404, "unknown_setting"), "{}", answer.1);
    let keys =
        ["operator.permissions", "upgrades.resultJob", "packages.npmTokens", "packages.gitTokens", "packages.gitHosts", "backup.dir"];
    for key in keys {
        for answer in [put(&app, &root, key, json!("x")), delete(&app, &root, key)] {
            assert_eq!(answer_code(&answer), (403, "setting_not_writable"), "{key}: {}", answer.1);
        }
    }
    for key in [format!("pkg.{}", "a".repeat(300)), "a%2Fb".to_string()] {
        let answer = put(&app, &root, &key, json!(1));
        assert_eq!(answer_code(&answer), (400, "invalid_request"), "{}", answer.1);
    }

    // The group is checked before the body.
    let line = status_of_an_endless_put(&app, &of_role(&app, "viewer"), "backup.keep");
    assert!(line.starts_with("HTTP/1.1 403 "), "{line}");
}

#[test]
fn the_route_writes_no_git_key() {
    let app = serve_scene(Scene::default());
    let root = root(&app);
    for key in ["packages.gitTokens", "packages.gitHosts"] {
        let answer = put(&app, &root, key, json!(["git.example=gitea"]));
        assert_eq!(answer_code(&answer), (403, "setting_not_writable"), "{key}: {}", answer.1);
        assert_eq!(stored(&app, key), None, "{key}");
    }
}

/// The status line of a `PUT` of `key` whose body never ends.
fn status_of_an_endless_put(app: &RemoteApp, bearer: &str, key: &str) -> String {
    let address = app.url().strip_prefix("http://").expect("a plain url");
    let mut stream = std::net::TcpStream::connect(address).expect("a connection");
    stream.set_read_timeout(Some(HANG_GUARD)).expect("the guard");
    let head = format!(
        "PUT /api/ferrobase/v1/operator/settings/{key} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {bearer}\r\n\
         Content-Type: application/json\r\nContent-Length: 100\r\n\r\n{{"
    );
    stream.write_all(head.as_bytes()).expect("the head");
    let mut line = String::new();
    std::io::BufReader::new(stream).read_line(&mut line).expect("a status line before the guard");
    line
}

/// A value that no answer, log line or event can hold.
const MARKER: &str = "MARKER-secret-value-9f2c41";

/// The row of `key` in `GET settings`.
fn settings_row(app: &RemoteApp, bearer: &str, key: &str) -> Value {
    let (status, body) = send(app, "GET", "settings", bearer, None);
    assert_eq!(status, 200, "{body}");
    body["keys"].as_array().expect("keys").iter().find(|row| row["key"] == key).expect("the key").clone()
}

/// Each auth event: the kind and the detail text.
fn all_events(app: &RemoteApp) -> Vec<(String, String)> {
    let conn = database(app.data.path());
    let mut statement = conn.prepare("SELECT event, detail FROM _auth_events ORDER BY id").expect("a statement");
    let rows = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))).expect("the events");
    rows.map(|row| row.expect("a row")).collect()
}

#[test]
fn a_secret_write_answers_no_value() {
    let dir = remote_app_copy();
    let data = ferrobase_testlog::private_tempdir();
    let withkeys = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ops/withkeys");
    common::copy_dir(&withkeys, &dir.path().join("packages/withkeys"));
    let mut command = serve_command(dir.path(), data.path());
    command.args(["--set", ROLES, "--set", SETTING_PERMISSIONS]).env("RUST_LOG", "debug");
    let Logged { server, stderr } = Logged::start(command);
    let app = RemoteApp { app: dir, data, server };
    let mut answers = Vec::new();

    for (role, key) in [("mailadmin", "mail.smtp.password"), ("pkgsecret", "pkg.withkeys.apiKey")] {
        let holder = of_role(&app, role);
        let path = format!("settings/{key}");
        let answered = |removed: Option<bool>, source: &str, dry_run: bool| {
            let mut answer = json!({"key": key, "source": source, "appliesAt": "now", "pending": false, "dryRun": dry_run});
            if let Some(removed) = removed {
                answer["removed"] = json!(removed);
            }
            (200, answer)
        };
        let dry = send(&app, "PUT", &path, &holder, Some(&json!({"value": MARKER, "dryRun": true})));
        assert_eq!(dry, answered(None, "database", true), "{key}");
        assert_eq!(settings_row(&app, &holder, key)["set"], json!(false), "a dry run writes nothing");

        let written = put(&app, &holder, key, json!(MARKER));
        assert_eq!(written, answered(None, "database", false), "{key}");
        let row = settings_row(&app, &holder, key);
        assert_eq!((&row["set"], &row["source"], &row["value"]), (&json!(true), &json!("database"), &Value::Null), "{row}");

        let dry = send(&app, "DELETE", &format!("{path}?dryRun=true"), &holder, None);
        assert_eq!(dry, answered(Some(true), "default", true), "{key}");
        let removed = delete(&app, &holder, key);
        assert_eq!(removed, answered(Some(true), "default", false), "{key}");
        let again = delete(&app, &holder, key);
        assert_eq!(again, answered(Some(false), "default", false), "{key}");
        answers.extend([dry.1, written.1, row, removed.1, again.1]);
    }

    let events = all_events(&app);
    let secret_events: Vec<(String, Value)> = events
        .iter()
        .filter(|(event, _)| event.contains("secret"))
        .map(|(event, detail)| (event.clone(), serde_json::from_str(detail).expect("JSON")))
        .collect();
    let wanted: Vec<(String, Value)> = ["mail", "pkg.withkeys"]
        .into_iter()
        .zip(["mail.smtp.password", "pkg.withkeys.apiKey"])
        .flat_map(|(section, key)| {
            [("set", "operator.secrets.set"), ("remove", "operator.secrets.removed")].map(|(function, event)| {
                let detail = json!({"group": format!("secrets:{section}"), "fn": function, "outcome": "ok", "key": key});
                (event.to_string(), detail)
            })
        })
        .collect();
    assert_eq!(secret_events, wanted);

    stale(&app);
    let root = root(&app);
    stale(&app);
    for answer in [put(&app, &root, "mail.smtp.password", json!(MARKER)), delete(&app, &root, "mail.smtp.password")] {
        assert_eq!(answer_code(&answer), (403, "reauth_required"), "{}", answer.1);
        answers.push(answer.1);
    }

    assert!(!format!("{answers:?}{events:?}").contains(MARKER));
    let RemoteApp { server, .. } = app;
    drop(server);
    let lines = stderr.join().expect("the lines of stderr");
    assert!(lines.iter().any(|line| line.contains("a stored configuration secret was set")), "{lines:?}");
    assert!(lines.iter().all(|line| !line.contains(MARKER)), "{lines:?}");
}

#[test]
fn an_env_secret_refuses_the_operator_write() {
    let key = "mail.smtp.password";
    let sources = [
        (Scene { env: &[("FERROBASE_MAIL_SMTP_PASSWORD", MARKER)], ..Scene::default() }, "env"),
        (Scene { dotenv: Some("FERROBASE_MAIL_SMTP_PASSWORD=MARKER-secret-value-9f2c41\n"), ..Scene::default() }, ".env"),
    ];
    for (scene, kind) in sources {
        let app = serve_scene(scene);
        let holder = of_role(&app, "mailadmin");
        let path = format!("settings/{key}");
        let dry = json!({"value": "x", "dryRun": true});
        for answer in [
            put(&app, &holder, key, json!("x")),
            delete(&app, &holder, key),
            send(&app, "PUT", &path, &holder, Some(&dry)),
            send(&app, "DELETE", &format!("{path}?dryRun=true"), &holder, None),
        ] {
            assert_eq!(answer_code(&answer), (409, "set_by_deployment"), "{kind}: {}", answer.1);
            let message = answer.1["error"]["message"].as_str().expect("a message");
            assert!(message.contains(key) && message.contains(kind) && !message.contains(MARKER), "{message}");
        }
        // The command line keeps its own rule: it stores the value below the deployment value.
        let data = app.data.path().to_str().expect("a path");
        let mut command = common::ferrobase(&["config", "secret", "set", key, "--value-stdin", "--data", data]);
        command.args(["--public-url", common::PUBLIC_URL, "--json"]);
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("the command");
        child.stdin.take().expect("stdin").write_all(b"from-cli\n").expect("the value");
        let output = child.wait_with_output().expect("an end");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }
}

#[test]
fn a_secret_of_another_section_is_forbidden() {
    let app = serve_scene(Scene::default());
    let holder = of_role(&app, "mailadmin");
    let line = status_of_an_endless_put(&app, &holder, "backup.s3.secretAccessKey");
    assert!(line.starts_with("HTTP/1.1 403 "), "{line}");
    let answer = delete(&app, &holder, "backup.s3.secretAccessKey");
    assert_eq!(answer_code(&answer), (403, "forbidden"), "{}", answer.1);
    let answer = put(&app, &of_role(&app, "mailer"), "mail.smtp.password", json!(MARKER));
    assert_eq!(answer_code(&answer), (403, "forbidden"), "{}", answer.1);
    let events = operator_events(&app, "operator.secrets.");
    assert!(events.iter().any(|(event, detail)| event == "operator.secrets.set" && detail["outcome"] == "forbidden"), "{events:?}");
}

#[test]
fn a_secret_value_that_is_not_a_string_is_invalid() {
    let app = serve_scene(Scene::default());
    let root = root(&app);
    let key = "mail.smtp.password";
    let path = format!("settings/{key}");
    let fixed = "the body is {value, dryRun?} with a text value and no other key";
    for body in [json!({"value": 5}), json!({"value": null}), json!({"value": [MARKER]}), json!({"value": MARKER, "x": 1}), json!({})] {
        let answer = send(&app, "PUT", &path, &root, Some(&body));
        assert_eq!((answer_code(&answer), &answer.1["error"]["message"]), ((400, "invalid_request"), &json!(fixed)), "{}", answer.1);
    }
    let too_long = format!("{MARKER}{}", "x".repeat(64 * 1024 + 1 - MARKER.len()));
    for value in [too_long, String::new(), format!("{MARKER}\0")] {
        for dry in [true, false] {
            let answer = send(&app, "PUT", &path, &root, Some(&json!({"value": value, "dryRun": dry})));
            assert_eq!(answer_code(&answer), (400, "invalid_value"), "{}", answer.1);
            assert!(!answer.1.to_string().contains(MARKER), "{}", answer.1);
        }
    }
    assert_eq!(settings_row(&app, &root, key)["set"], json!(false));
    assert_eq!(put(&app, &root, key, json!("x".repeat(64 * 1024))).0, 200);
}

#[test]
fn a_null_value_is_invalid_value() {
    let app = serve_scene(Scene::default());
    let root = root(&app);
    for (key, dry) in [("backup.keep", true), ("backup.keep", false), ("api.tokenStepUp", false), ("upgrades.window", false)] {
        let body = json!({"value": null, "dryRun": dry});
        let answer = send(&app, "PUT", &format!("settings/{key}"), &root, Some(&body));
        assert_eq!(answer_code(&answer), (400, "invalid_value"), "{key} {dry}: {}", answer.1);
        let message = format!("the value of {key} is null; DELETE removes a stored value");
        assert_eq!(answer.1["error"]["message"], json!(message), "{}", answer.1);
        assert_eq!(stored(&app, key), None, "{key}");
    }
    // A key of the deployment is refused for that first, whatever the value is.
    let app = serve_scene(Scene { env: &[("FERROBASE_BACKUP_KEEP", "3")], ..Scene::default() });
    let answer = put(&app, &self::root(&app), "backup.keep", Value::Null);
    assert_eq!(answer_code(&answer), (409, "set_by_deployment"), "{}", answer.1);
}

/// A schedule with an S3 target needs the S3 secret at the start: no write may leave the two without it.
#[test]
fn no_write_leaves_an_s3_schedule_without_its_secret() {
    let backup_key = data_encoding::BASE64URL_NOPAD.encode(&[9_u8; 32]);
    let env = [("FERROBASE_BACKUP_KEY", backup_key.as_str())];
    let app = serve_scene(Scene { env: &env, ..Scene::default() });
    let root = root(&app);
    let secret = "backup.s3.secretAccessKey";
    for (key, value) in [
        (secret, "the-secret"),
        ("backup.s3.endpoint", "https://s3.example.test"),
        ("backup.s3.bucket", "sets"),
        ("backup.s3.accessKeyId", "AKIAEXAMPLE"),
        ("backup.target", "s3"),
        ("backup.schedule", "0 3 * * *"),
    ] {
        let answer = put(&app, &root, key, json!(value));
        assert_eq!(answer.0, 200, "{key}: {}", answer.1);
    }
    let needs = |key: &str| format!("the setting {key} does not pass its check: {secret} needs_other_key");
    let dry = send(&app, "DELETE", &format!("settings/{secret}?dryRun=true"), &root, None);
    for answer in [dry, delete(&app, &root, secret)] {
        assert_eq!(answer_code(&answer), (400, "invalid_value"), "{}", answer.1);
        assert_eq!(answer.1["error"]["message"], json!(needs(secret)), "{}", answer.1);
    }
    assert_eq!(settings_row(&app, &root, secret)["set"], json!(true));

    // With no schedule a set needs the secret, and no start does: the remove passes.
    assert_eq!(delete(&app, &root, "backup.schedule").0, 200);
    let answer = delete(&app, &root, secret);
    assert_eq!((answer.0, &answer.1["removed"]), (200, &json!(true)), "{}", answer.1);
    for dry in [true, false] {
        let body = json!({"value": "0 3 * * *", "dryRun": dry});
        let answer = send(&app, "PUT", "settings/backup.schedule", &root, Some(&body));
        assert_eq!(answer_code(&answer), (400, "invalid_value"), "{}", answer.1);
        assert_eq!(answer.1["error"]["message"], json!(needs("backup.schedule")), "{}", answer.1);
    }
    assert_eq!(stored(&app, "backup.schedule"), None);
}

/// A section that fails with and without its stored values, as after a change of a directory under the running server: the
/// reads and the removes go on, and a write is refused.
#[test]
fn a_section_that_the_deployment_breaks_answers_no_storage_error() {
    let places = ferrobase_testlog::private_tempdir();
    let sets = places.path().join("sets");
    let dir = format!("backup.dir={}", sets.display());
    let app = serve_scene(Scene { args: &["--set", &dir], ..Scene::default() });
    let root = root(&app);
    assert_eq!(put(&app, &root, "backup.keep", json!(9)).0, 200);
    // A link into the database directory: no start takes it as a backup directory.
    std::fs::remove_dir_all(&sets).expect("the directory of the sets");
    std::os::unix::fs::symlink(app.data.path().join("db"), &sets).expect("a link");

    let answer = put(&app, &root, "backup.keep", json!(5));
    assert_eq!(answer_code(&answer), (400, "invalid_value"), "{}", answer.1);
    assert_eq!(settings_row(&app, &root, "backup.keep")["secret"], json!(false));
    let dry = send(&app, "DELETE", "settings/backup.keep?dryRun=true", &root, None);
    assert_eq!((dry.0, &dry.1["source"]), (200, &json!("default")), "{}", dry.1);
    let answer = delete(&app, &root, "backup.keep");
    assert_eq!((answer.0, &answer.1["removed"]), (200, &json!(true)), "{}", answer.1);
    assert_eq!(stored(&app, "backup.keep"), None);
    let removed = operator_events(&app, "operator.settings.removed");
    assert_eq!(removed[0].1["old"], json!(9), "{removed:?}");
}

#[test]
fn a_value_that_fails_its_check_is_invalid_value() {
    let app = serve_scene(Scene::default());
    let root = root(&app);
    assert_eq!(put(&app, &root, "backup.schedule", json!("0 3 * * *")).0, 200);
    // The message names the written key, and the key that the check refused with a word of a closed set: no value.
    for (key, value, why) in [
        ("backup.keep", json!("x-the-value"), "backup.keep not_valid"),
        ("mail.smtp.port", json!(0), "mail.smtp.port not_valid"),
        ("mail.smtp.username", json!("the-value\u{7}"), "mail.smtp.username not_valid"),
        ("mail.smtp.host", json!("the-value host"), "mail.smtp.host not_valid"),
        ("upgrades.window", json!("03:00-03:00"), "upgrades.window not_valid"),
        ("backup.target", json!("s3"), "backup.s3.endpoint needs_other_key"),
    ] {
        for dry in [true, false] {
            let body = json!({"value": value, "dryRun": dry});
            let answer = send(&app, "PUT", &format!("settings/{key}"), &root, Some(&body));
            assert_eq!(answer_code(&answer), (400, "invalid_value"), "{key} {dry}: {}", answer.1);
            let message = format!("the setting {key} does not pass its check: {why}");
            assert_eq!(answer.1["error"]["message"], json!(message), "{}", answer.1);
        }
        assert_eq!(stored(&app, key), None, "{key}");
    }
    let answer = put(&app, &root, "backup.s3.prefix", json!("x".repeat(17 * 1024)));
    assert_eq!(answer_code(&answer), (400, "invalid_value"), "{}", answer.1);
    assert_eq!(answer.1["error"]["message"], "the value of backup.s3.prefix has more than 16384 bytes of JSON", "{}", answer.1);
    let answer = put(&app, &root, "mail.transport", json!("smtp"));
    let message = "the setting mail.transport does not pass its check: mail.from needs_other_key";
    assert_eq!(answer.1["error"]["message"], message, "{}", answer.1);
    let fixed = "the body is {value, dryRun?} with no other key";
    for body in [Some(json!({"value": 1, "extra": 1})), Some(json!({})), None] {
        let answer = send(&app, "PUT", "settings/backup.keep", &root, body.as_ref());
        assert_eq!(answer_code(&answer), (400, "invalid_request"), "{}", answer.1);
        assert_eq!(answer.1["error"]["message"], fixed, "{}", answer.1);
    }
    for (method, path) in [("PUT", "settings/backup.keep?x=1"), ("DELETE", "settings/backup.keep?x=1")] {
        let answer = send(&app, method, path, &root, Some(&json!({"value": 1})));
        assert_eq!(answer_code(&answer), (400, "invalid_request"), "{method}: {}", answer.1);
    }
    let answer = send(&app, "DELETE", "settings/backup.keep?dryRun=yes", &root, None);
    assert_eq!(answer_code(&answer), (400, "invalid_request"), "{}", answer.1);
}

#[test]
fn two_writes_of_one_key_serialize() {
    let app = serve_scene(Scene::default());
    let root = root(&app);
    let (first, second) = ("01:00-02:00", "03:00-04:00");
    std::thread::scope(|scope| {
        let writes = [first, second].map(|window| {
            let (app, root) = (&app, &root);
            ferrobase_log::spawn_scoped(scope, move || put(app, root, "upgrades.window", json!(window)))
        });
        for write in writes {
            let answer = write.join().expect("a write");
            assert_eq!(answer.0, 200, "{}", answer.1);
        }
    });
    let events = operator_events(&app, "operator.settings.set");
    assert_eq!(events.len(), 2, "{events:?}");
    let (earlier, later) = (&events[0].1, &events[1].1);
    assert_eq!(earlier["old"], json!("03:00-05:00"), "{events:?}");
    assert_eq!(later["old"], earlier["value"], "{events:?}");
    assert_eq!(stored(&app, "upgrades.window"), Some(later["value"].to_string()));
}

/// Two stored rows of one section that are each invalid (a change of the deployment can make this): each DELETE goes
/// on, else neither row could go. A PUT in the section is still checked.
#[test]
fn a_delete_in_a_section_that_fails_already_goes_on() {
    let app = serve_scene(Scene::default());
    let root = root(&app);
    let rows = [("backup.keep", "\"x\""), ("backup.schedule", "\"x\""), ("upgrades.window", "\"x\""), ("upgrades.timeZone", "\"x\"")];
    for row in rows {
        database(app.data.path())
            .execute("INSERT INTO _settings (key, value, updated_at, updated_by) VALUES (?1, ?2, 0, NULL)", row)
            .expect("a bad row");
    }
    let answer = put(&app, &root, "backup.keep", json!(9));
    assert_eq!(answer_code(&answer), (400, "invalid_value"), "the schedule is bad: {}", answer.1);
    for (key, _) in rows {
        let dry = send(&app, "DELETE", &format!("settings/{key}?dryRun=true"), &root, None);
        assert_eq!(dry.0, 200, "{key}: {}", dry.1);
        let answer = delete(&app, &root, key);
        assert_eq!((answer.0, &answer.1["removed"]), (200, &json!(true)), "{key}: {}", answer.1);
        assert_eq!(stored(&app, key), None, "{key}");
    }
    assert_eq!(put(&app, &root, "backup.keep", json!(9)).0, 200);
}

/// The live `api.tokenStepUp` of two writes at the same time is the value of the later commit: the stored one.
#[test]
fn the_live_step_up_of_two_writes_is_the_last_commit() {
    let app = serve_scene(Scene::default());
    let root = root(&app);
    let token = scoped_token_on(app.url(), app.data.path(), "setroot", &["read", "admin"]);
    for round in 0..4 {
        std::thread::scope(|scope| {
            let writes = ["off", "required"].map(|value| {
                let (app, root) = (&app, &root);
                ferrobase_log::spawn_scoped(scope, move || put(app, root, "api.tokenStepUp", json!(value)))
            });
            for write in writes {
                let answer = write.join().expect("a write");
                assert_eq!(answer.0, 200, "{}", answer.1);
            }
        });
        let off = stored(&app, "api.tokenStepUp").as_deref() == Some("\"off\"");
        let (status, body) = put(&app, &token, "backup.keep", json!(8));
        assert_eq!(status, if off { 200 } else { 403 }, "round {round}: {body}");
    }
}

#[test]
fn a_written_value_never_stops_the_next_start() {
    let app = serve_scene(Scene::default());
    let session = root(&app);
    let answer = put(&app, &session, "mail.transport", json!("smtp"));
    assert_eq!(answer_code(&answer), (400, "invalid_value"), "no host yet: {}", answer.1);
    for (key, value) in [("mail.from", "app@example.test"), ("mail.smtp.host", "localhost"), ("mail.transport", "smtp")] {
        let answer = put(&app, &session, key, json!(value));
        assert_eq!(answer.0, 200, "{key}: {}", answer.1);
    }
    let answer = delete(&app, &session, "mail.smtp.host");
    assert_eq!(answer_code(&answer), (400, "invalid_value"), "a remove is checked too: {}", answer.1);

    let RemoteApp { app: dir, data, server } = app;
    drop(server);
    let server = start_server(dir.path(), data.path(), &Scene::default());
    let app = RemoteApp { app: dir, data, server };
    let (status, body) = send(&app, "GET", "settings", &root(&app), None);
    assert_eq!(status, 200, "{body}");
    let keys = body["keys"].as_array().expect("keys");
    for key in ["mail.from", "mail.smtp.host", "mail.transport"] {
        let row = keys.iter().find(|row| row["key"] == key).expect("the key");
        assert_eq!(row["source"], "database", "{row}");
    }
}

#[test]
fn a_token_with_a_grant_writes_a_key() {
    let app = serve_scene(Scene::default());
    let session = root(&app);
    let token = scoped_token_on(app.url(), app.data.path(), "setroot", &["read", "admin"]);
    let other = grant(&app, &session, "settings:backup", "remove");
    let answer = put_with_grant(&app, &token, &other, "backup.keep", json!(9));
    assert_eq!((answer_code(&answer), &answer.1["error"]["reason"]), ((403, "reauth_required"), &json!("grant_other_scope")));
    let set = grant(&app, &session, "settings:backup", "set");
    let answer = put_with_grant(&app, &token, &set, "backup.keep", json!(9));
    assert_eq!(answer.0, 200, "{}", answer.1);
}
