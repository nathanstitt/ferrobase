//! The help values of the server (plan 4e, Task 12, rulings 28, 36 and 37): `GET /api/packages/help-values` answers a
//! signed-in user with the value of each declared help token and of each `bool` setting that a `hiddenWhen` names, and
//! never a secret. The route is a core route of `serve`, `serve --prebuilt` and `dev`.
//!
//! Test rules: no sleep, no poll, no time bound, no random input, no fixed port. Each wait is a request, an answer, a
//! ready line or a dev event; `HANG_GUARD` is a failure path only.
use crate::common;
use crate::dev;

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use common::{EXAMPLE, copy_dir, example_copy, exit_output, ferrobase, serve_command, start_command, token_for};
use ferrobase::help_values::{HelpValues, help_conditions_of, help_values_of};
use ferrobase_build::ClientPackage;
use ferrobase_data::PackageName;
use ferrobase_js::PackageConfig;
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

const HOST_ENV: (&str, &str) = ("FERROBASE_PKG_NOTES_HOST", "notes.acme.test");
const HIDE_ENV: (&str, &str) = ("FERROBASE_PKG_NOTES_HIDE_TIPS", "true");
const KEY_ENV: (&str, &str) = ("FERROBASE_PKG_NOTES_API_KEY", "sk-the-secret-value-9f3a");

/// The manifest of `notes` with a `string` setting, a `bool` setting, a secret, and a help token of the `string` setting.
const MANIFEST: &str = "import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'notes',
    version: '1.0.0',
    description: 'Notes, tags and authors of the example app',
    peerVersions: { ferrobase: '>=0.0.1 <1' },
    server: 'server/index.ts',
    // The server code of the example defines the listener `notes.hello`, which needs this grant.
    capabilities: { listen: ['hello'] },
    config: {
        host: { type: 'string', description: 'The host of the notes site' },
        hideTips: { type: 'bool', default: false, description: 'Hide the tips' },
    },
    secrets: {
        apiKey: { description: 'The key of the notes service' },
    },
    client: {
        helpTokens: { 'notes-host': { setting: 'host' } },
        slotTypes: { cards: 'lib/slots#NoteCard' },
    },
})
";

const TIPS: &str = "---\ntitle: Tips\nsummary: Small tips\nhiddenWhen: pkg.notes.hideTips\n---\nThe site is {{notes-host}}.\n";

/// The files that make `notes` of the example give its help values.
const NOTES_FILES: [(&str, &str); 2] = [("packages/notes/manifest.ts", MANIFEST), ("packages/notes/help/tips.md", TIPS)];

fn write(app: &Path, file: &str, text: &str) {
    let path = app.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A copy of the example app with `notes` as above.
fn notes_app() -> tempfile::TempDir {
    let app = example_copy();
    for (file, text) in NOTES_FILES {
        write(app.path(), file, text);
    }
    app
}

/// `ferrobase build` of `app` into `out`.
fn build(app: &Path, out: &Path) {
    let output = exit_output(&mut ferrobase(&["build", "--app", app.to_str().unwrap(), "--out", out.to_str().unwrap()]));
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

/// `serve` of `app` on `data` with the variables `env` in the environment of the child, and `more` arguments.
fn serve(app: &Path, data: &Path, env: &[(&str, &str)], more: &[&str]) -> common::Server {
    start_command(serve_command(app, data).args(more).envs(env.iter().copied()))
}

/// The status and the body of a GET of `/api/packages/help-values` on `url`, with the bearer `token` when it is given.
async fn ask(url: &str, token: Option<&str>) -> (u16, String) {
    let client = ferrobase_client_tls::builder().unwrap().no_proxy().build().unwrap();
    let mut request = client.get(format!("{url}/api/packages/help-values"));
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = tokio::time::timeout(HANG_GUARD, request.send()).await.expect("the request ends").unwrap();
    let status = response.status().as_u16();
    let text = tokio::time::timeout(HANG_GUARD, response.text()).await.expect("the answer ends").unwrap();
    (status, text)
}

async fn token(data: &Path, name: &str) -> String {
    let (data, name) = (data.to_owned(), name.to_owned());
    ferrobase_log::spawn_blocking(move || token_for(&data, &name)).await.unwrap()
}

fn expected_values() -> Value {
    json!({ "tokens": { "notes-host": "notes.acme.test" }, "conditions": { "pkg.notes.hideTips": true } })
}

/// Q9 (fact B9): the route is a core route that answers before the dispatch of a package: with no session it is the
/// `401 invalid_token` of the route, not the `404 not_found` that `/api/{*rest}` gives a path of no package.
#[tokio::test]
async fn the_help_values_route_is_a_core_route() {
    let app = notes_app();
    let data = ferrobase_testlog::private_tempdir();
    let server = {
        let (app, data) = (app.path().to_owned(), data.path().to_owned());
        ferrobase_log::spawn_blocking(move || serve(&app, &data, &[], &[])).await.unwrap()
    };
    let (status, body) = ask(&server.url, None).await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!((status, body["error"]["code"].as_str()), (401, Some("invalid_token")), "{body}");
}

/// Final review of 4e, M2: the path with a trailing slash is the JSON 404 `not_found` of `/api`, and another verb on the
/// path is the JSON 405 `method_not_allowed` of the core routes, each with no value in the body.
#[tokio::test]
async fn another_path_or_verb_is_a_json_error() {
    let app = notes_app();
    let data = ferrobase_testlog::private_tempdir();
    let server = {
        let (app, data) = (app.path().to_owned(), data.path().to_owned());
        ferrobase_log::spawn_blocking(move || serve(&app, &data, &[HOST_ENV, HIDE_ENV], &[])).await.unwrap()
    };
    let token = token(data.path(), "help-m2").await;
    let client = ferrobase_client_tls::builder().unwrap().no_proxy().build().unwrap();
    let path = format!("{}/api/packages/help-values", server.url);
    let requests = [
        (client.get(format!("{path}/")), 404, "not_found"),
        (client.post(&path), 405, "method_not_allowed"),
        (client.delete(&path), 405, "method_not_allowed"),
    ];
    for (request, status, code) in requests {
        let response = tokio::time::timeout(HANG_GUARD, request.bearer_auth(&token).send()).await.expect("the request ends").unwrap();
        let got = response.status().as_u16();
        let kind = response.headers().get("content-type").and_then(|value| value.to_str().ok()).map(str::to_string);
        let text = tokio::time::timeout(HANG_GUARD, response.text()).await.expect("the answer ends").unwrap();
        let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        assert_eq!((got, body["error"]["code"].as_str()), (status, Some(code)), "{text}");
        assert_eq!(kind.as_deref(), Some("application/json"), "{text}");
        assert!(!text.contains("notes.acme.test") && !text.contains("hideTips"), "{text}");
    }
}

/// HV1: a signed-in user gets the values of the declared token and of the condition. Twin (ruling 36): the same app served
/// with `--prebuilt` gives the same answer, and the answer says `no-store`.
#[tokio::test]
async fn a_signed_in_user_gets_the_values() {
    let app = notes_app();
    let out = ferrobase_testlog::private_tempdir();
    let web = out.path().join("web");
    build(app.path(), &web);
    for prebuilt in [false, true] {
        let data = ferrobase_testlog::private_tempdir();
        let server = {
            let (app, data, web) = (app.path().to_owned(), data.path().to_owned(), web.clone());
            ferrobase_log::spawn_blocking(move || {
                let more: Vec<&str> = if prebuilt { vec!["--prebuilt", web.to_str().unwrap()] } else { Vec::new() };
                serve(&app, &data, &[HOST_ENV, HIDE_ENV], &more)
            })
            .await
            .unwrap()
        };
        let token = token(data.path(), "help-a").await;
        let client = ferrobase_client_tls::builder().unwrap().no_proxy().build().unwrap();
        let response = client.get(format!("{}/api/packages/help-values", server.url)).bearer_auth(&token).send().await.unwrap();
        assert_eq!(response.status().as_u16(), 200, "prebuilt {prebuilt}");
        let headers = response.headers().clone();
        assert_eq!(headers.get("cache-control").and_then(|value| value.to_str().ok()), Some("no-store"), "prebuilt {prebuilt}");
        assert_eq!(headers.get("content-type").and_then(|value| value.to_str().ok()), Some("application/json"), "prebuilt {prebuilt}");
        let body: Value = response.json().await.unwrap();
        assert_eq!(body, expected_values(), "prebuilt {prebuilt}");
    }
}

/// HV2: with no session there is no value in the body. The twin is HV1. A bearer that no session has is refused too.
#[tokio::test]
async fn no_session_no_values() {
    let app = notes_app();
    let data = ferrobase_testlog::private_tempdir();
    let server = {
        let (app, data) = (app.path().to_owned(), data.path().to_owned());
        ferrobase_log::spawn_blocking(move || serve(&app, &data, &[HOST_ENV, HIDE_ENV], &[])).await.unwrap()
    };
    for token in [None, Some("not-a-token-of-any-session")] {
        let (status, body) = ask(&server.url, token).await;
        assert_eq!(status, 401, "{token:?}: {body}");
        assert!(!body.contains("notes.acme.test") && !body.contains("notes-host") && !body.contains("hideTips"), "{token:?}: {body}");
    }
}

/// HV3: a setting with no value (and no default) is `null`; a `bool` with no value is `false`.
#[tokio::test]
async fn a_setting_with_no_value_is_null() {
    let app = notes_app();
    let data = ferrobase_testlog::private_tempdir();
    let server = {
        let (app, data) = (app.path().to_owned(), data.path().to_owned());
        ferrobase_log::spawn_blocking(move || serve(&app, &data, &[], &[])).await.unwrap()
    };
    let token = token(data.path(), "help-b").await;
    let (status, body) = ask(&server.url, Some(&token)).await;
    assert_eq!(status, 200, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body, json!({ "tokens": { "notes-host": null }, "conditions": { "pkg.notes.hideTips": false } }));
}

/// HV4: a secret setting is never answered, also when its key is the one that a token names. The twin is HV1.
#[tokio::test]
async fn secrets_are_never_answered() {
    let app = notes_app();
    let data = ferrobase_testlog::private_tempdir();
    // The manifest refuses a token that names a secret (`manifest_client`, Task 1), so the secret has a value in the
    // environment of the server and no name in the declared tokens and conditions.
    let server = {
        let (app, data) = (app.path().to_owned(), data.path().to_owned());
        ferrobase_log::spawn_blocking(move || serve(&app, &data, &[HOST_ENV, HIDE_ENV, KEY_ENV], &[])).await.unwrap()
    };
    let token = token(data.path(), "help-c").await;
    let (status, body) = ask(&server.url, Some(&token)).await;
    assert_eq!(status, 200, "{body}");
    assert!(!body.contains(KEY_ENV.1) && !body.contains("apiKey"), "the secret is in the body: {body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body, expected_values());
}

/// A `bool` setting of the package that a `hiddenWhen` of another package names is not answered: the condition keys of a
/// package are its own (F4). The unit under test is the one that the start calls.
#[test]
fn a_condition_names_a_setting_of_its_own_package_only() {
    let app = ferrobase_testlog::private_tempdir();
    write(app.path(), "packages/notes/help/own.md", "---\ntitle: Own\nsummary: s\nhiddenWhen: '!pkg.notes.hideTips'\n---\nBody\n");
    write(app.path(), "packages/notes/help/other.md", "---\ntitle: Other\nsummary: s\nhiddenWhen: pkg.mail.hideImap\n---\nBody\n");
    write(app.path(), "packages/mail/help/own.md", "---\ntitle: Mail\nsummary: s\nhiddenWhen: pkg.mail.hideImap\n---\nBody\n");
    let packages =
        vec![package("notes", &["pkg.notes.hideTips"], &[], app.path()), package("mail", &["pkg.mail.hideImap"], &[], app.path())];
    let conditions = help_conditions_of(app.path(), &packages);
    assert_eq!(conditions, BTreeSet::from(["pkg.notes.hideTips".to_string(), "pkg.mail.hideImap".to_string()]));

    // Mail has no topic that names its key here: only a topic of the package puts a key into the set.
    std::fs::remove_file(app.path().join("packages/mail/help/own.md")).unwrap();
    write(app.path(), "packages/mail/help/other.md", "---\ntitle: Other\nsummary: s\n---\nBody\n");
    let conditions = help_conditions_of(app.path(), &packages);
    assert_eq!(conditions, BTreeSet::from(["pkg.notes.hideTips".to_string()]), "a topic of notes names a key of mail");
}

fn package(name: &str, bools: &[&str], tokens: &[(&str, &str)], app: &Path) -> ClientPackage {
    ClientPackage {
        name: name.to_string(),
        version: "1.0.0".to_string(),
        dir: app.join("packages").join(name),
        companion: None,
        companion_missing: None,
        routes: None,
        public_routes: None,
        nav: None,
        settings: Vec::new(),
        help: Some("help".to_string()),
        native_modules: Vec::new(),
        schema: None,
        required_peers: Vec::new(),
        optional_peers: Vec::new(),
        absent_optional_peers: Vec::new(),
        slot_types: BTreeMap::new(),
        slots: Vec::new(),
        help_tokens: tokens.iter().map(|(token, key)| ((*token).to_string(), (*key).to_string())).collect(),
        config_bools: bools.iter().map(|key| (*key).to_string()).collect(),
    }
}

fn config(values: &[(&str, &str, Value)]) -> PackageConfig {
    let mut packages: BTreeMap<PackageName, BTreeMap<String, Option<Value>>> = BTreeMap::new();
    for (name, key, value) in values {
        let value = if value.is_null() { None } else { Some(value.clone()) };
        packages.entry(PackageName::parse(name).unwrap()).or_default().insert((*key).to_string(), value);
    }
    PackageConfig::new(packages)
}

/// The values come from the declared tokens and the named conditions only: a key that is no declared token or no named
/// bool setting is not in the answer, a value that is no string is `null`, a token that names a key of another package
/// answers `null`.
#[test]
fn the_values_hold_only_what_is_declared_and_named() {
    let app = Path::new("/unused");
    let notes = package(
        "notes",
        &["pkg.notes.hideTips", "pkg.notes.other"],
        &[("notes-host", "pkg.notes.host"), ("notes-count", "pkg.notes.count")],
        app,
    );
    let mail = package("mail", &["pkg.mail.hideImap"], &[("mail-leak", "pkg.notes.host")], app);
    let config = config(&[
        ("notes", "host", json!("notes.acme.test")),
        ("notes", "count", json!(3)),
        ("notes", "hideTips", json!(true)),
        ("notes", "other", json!(true)),
        ("notes", "hidden", json!("not declared")),
        ("mail", "hideImap", json!(true)),
    ]);
    let conditions = BTreeSet::from(["pkg.notes.hideTips".to_string(), "pkg.mail.nothing".to_string()]);
    let values = help_values_of(&vec![notes, mail], &conditions, &config);
    assert_eq!(
        values,
        HelpValues {
            tokens: BTreeMap::from([
                ("mail-leak".to_string(), None),
                ("notes-count".to_string(), None),
                ("notes-host".to_string(), Some("notes.acme.test".to_string())),
            ]),
            conditions: BTreeMap::from([("pkg.notes.hideTips".to_string(), true)]),
        }
    );
}

fn dev_files() -> Vec<(&'static str, &'static str)> {
    NOTES_FILES.to_vec()
}

/// HV5: `dev` answers as `serve` does. The settings come from the env file of the session. After a change of the manifest
/// (the backend loads again) the values are those of the new load.
#[tokio::test]
async fn dev_answers_too() {
    let dir = ferrobase_testlog::private_tempdir();
    let env_file = dir.path().join("notes.env");
    std::fs::write(&env_file, format!("{}={}\n{}={}\n", HOST_ENV.0, HOST_ENV.1, HIDE_ENV.0, HIDE_ENV.1)).unwrap();
    std::fs::set_permissions(&env_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let example: PathBuf = dev::repo().join("example");
    let mut h = dev::Harness::start(&example, &dev_files(), |options| options.settings.auth.env_file = Some(env_file.clone())).await;
    let data = h.data.clone();
    let bearer = format!("Bearer {}", token(&data, "help-dev").await);
    let get = |bearer: Option<&str>| {
        let mut request = axum::http::Request::get("/api/packages/help-values");
        if let Some(bearer) = bearer {
            request = request.header("authorization", bearer);
        }
        request.body(axum::body::Body::empty()).unwrap()
    };
    let answer = h.request(get(Some(&bearer))).await;
    assert_eq!(answer.status().as_u16(), 200);
    assert_eq!(answer.headers().get("cache-control").and_then(|value| value.to_str().ok()), Some("no-store"));
    let body: Value = serde_json::from_str(&dev::body(answer).await).unwrap();
    assert_eq!(body, expected_values());

    let answer = h.request(get(None)).await;
    let status = answer.status().as_u16();
    let body: Value = serde_json::from_str(&dev::body(answer).await).unwrap_or(Value::Null);
    assert_eq!((status, body["error"]["code"].as_str()), (401, Some("invalid_token")), "{body}");

    // A new load of the backend: the token now names a setting that has a default.
    let changed = MANIFEST
        .replace("setting: 'host'", "setting: 'alt'")
        .replace("hideTips:", "alt: { type: 'string', default: 'alt.acme.test', description: 'Another host' },\n        hideTips:");
    let change = h.write("packages/notes/manifest.ts", &changed);
    h.send_one(change);
    let backend = async {
        loop {
            if matches!(h.event().await, ferrobase::dev::events::Event::Backend { .. }) {
                break;
            }
        }
    };
    tokio::time::timeout(HANG_GUARD, backend).await.expect("no backend event within the hang guard");
    let answer = h.request(get(Some(&bearer))).await;
    let body: Value = serde_json::from_str(&dev::body(answer).await).unwrap();
    assert_eq!(body, json!({ "tokens": { "notes-host": "alt.acme.test" }, "conditions": { "pkg.notes.hideTips": true } }));
    h.stop().await;
}

/// The fbclient app: the example that installs `fbclient` with its companion (as `tests/rust_client.rs` makes it).
fn fbclient_app() -> tempfile::TempDir {
    let app = ferrobase_testlog::private_tempdir();
    for entry in std::fs::read_dir(EXAMPLE).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "node_modules" || name == "dist" || name == "vite.config.ts" {
            continue;
        }
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &app.path().join(&name));
        } else {
            std::fs::copy(entry.path(), app.path().join(&name)).unwrap();
        }
    }
    let modules = app.path().join("node_modules");
    std::fs::create_dir_all(modules.join("@ferrobase")).unwrap();
    let example_modules = Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap();
    for entry in std::fs::read_dir(&example_modules).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() == "@ferrobase" {
            for scoped in std::fs::read_dir(entry.path()).unwrap() {
                let scoped = scoped.unwrap();
                std::os::unix::fs::symlink(scoped.path(), modules.join("@ferrobase").join(scoped.file_name())).unwrap();
            }
        } else {
            std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
        }
    }
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fbclient-client"), &modules.join("@ferrobase/fbclient-client"));
    let file = app.path().join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    package["ferrobase"]["packages"] = json!(["fbclient"]);
    std::fs::write(file, package.to_string()).unwrap();
    app
}

/// HV6: the token of a Rust package (declared in its decl, with the companion installed) has its value.
#[tokio::test]
async fn a_rust_token() {
    let app = fbclient_app();
    let data = ferrobase_testlog::private_tempdir();
    let server = {
        let (app, data) = (app.path().to_owned(), data.path().to_owned());
        ferrobase_log::spawn_blocking(move || serve(&app, &data, &[], &[])).await.unwrap()
    };
    let token = token(data.path(), "help-d").await;
    let (status, body) = ask(&server.url, Some(&token)).await;
    assert_eq!(status, 200, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["tokens"]["fbclient-greeting"], json!("hello"), "{body}");
}
