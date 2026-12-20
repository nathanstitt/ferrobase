//! A Rust package that runs (plan 4b, Task 7): the package `fbtest` is active when its secret has a value and inactive
//! when it has none; its routes below `/api/fbtest/` and its top-level path `/.well-known/fbtest` answer, or answer 503
//! `package_inactive`; `package list` tells the state. The servers are `ferrobase-test serve`.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. A test waits on the ready line and on the exit of the
//! process; the log is read after the process ended.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::{
    io::{Read as _, Write as _},
    os::unix::fs::PermissionsExt as _,
    path::Path,
    process::Stdio,
    thread::JoinHandle,
};

use common::{PUBLIC_URL, Server, example_copy, ferrobase, ferrobase_test, start_command};
use serde_json::{Value, json};

const TOKEN_ENV: (&str, &str) = ("FERROBASE_PKG_FBTEST_TOKEN", "t1");

/// The app of the example, with `ferrobase.packages` of its `package.json` set to `["fbtest"]`.
fn fbtest_app() -> tempfile::TempDir {
    let app = example_copy();
    let file = app.path().join("package.json");
    let mut package: Value = match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str(&text).unwrap(),
        Err(_) => json!({}),
    };
    package["ferrobase"]["packages"] = json!(["fbtest"]);
    std::fs::write(file, package.to_string()).unwrap();
    app
}

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn config_file(data: &Path, text: &str) {
    let file = data.join("ferrobase.toml");
    std::fs::write(&file, text).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// A server of `ferrobase-test serve`, and its log (stderr) that a thread drains.
struct Logged {
    server: Server,
    log: JoinHandle<String>,
}

impl Logged {
    /// Stops the server in order, and gives its whole log.
    fn stop(self) -> String {
        drop(self.server);
        self.log.join().unwrap()
    }
}

/// Starts the server and waits for its ready line.
fn start(app: &Path, data: &Path, env: &[(&str, &str)]) -> Logged {
    let mut command = ferrobase_test(&[
        "serve",
        "--app",
        app.to_str().unwrap(),
        "--data",
        data.to_str().unwrap(),
        "--port",
        "0",
        "--public-url",
        PUBLIC_URL,
    ]);
    command.env("RUST_LOG", "ferrobase=info");
    for (name, value) in env {
        command.env(name, value);
    }
    let mut server = start_command(command.stderr(Stdio::piped()));
    let mut stderr = server.child.stderr.take().unwrap();
    let log = ferrobase_log::spawn_thread(move || {
        let mut text = String::new();
        stderr.read_to_string(&mut text).unwrap();
        text
    });
    Logged { server, log }
}

fn has_table(data: &Path, name: &str) -> bool {
    let database =
        ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let count: i64 =
        database.query_row("SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name = ?1", [name], |row| row.get(0)).unwrap();
    count == 1
}

fn get(server: &Server, path: &str) -> (u16, String) {
    match ureq::get(&format!("{}{path}", server.url)).call() {
        Ok(response) => (response.status(), response.into_string().unwrap()),
        Err(ureq::Error::Status(code, response)) => (code, response.into_string().unwrap()),
        Err(error) => panic!("{path}: {error}"),
    }
}

fn get_json(server: &Server, path: &str) -> (u16, Value) {
    let (status, body) = get(server, path);
    (status, serde_json::from_str(&body).unwrap_or_else(|error| panic!("{path}: {error}: {body}")))
}

/// The `package_state` lines of `fbtest` in a log. The example app has the Rust package `dav` too (the peer of `drive`),
/// which writes its own line.
fn state_lines(log: &str) -> Vec<&str> {
    log.lines().filter(|line| line.contains("package_state") && line.contains("the package fbtest is")).collect()
}

/// The answer of a 503 `package_inactive` for `fbtest`.
fn assert_inactive(answer: (u16, Value), path: &str) {
    let (status, body) = answer;
    assert_eq!(status, 503, "{path}: {body}");
    assert_eq!(body["error"]["code"], "package_inactive", "{path}: {body}");
    assert_eq!(body["error"]["missing"], json!(["pkg.fbtest.token"]), "{path}: {body}");
    assert!(body["error"]["message"].as_str().is_some_and(|text| text.contains("fbtest")), "{path}: {body}");
}

/// `ferrobase-test config secret set pkg.fbtest.token --value-stdin --json` against the server of `data`.
fn set_token(app: &Path, data: &Path, value: &str) -> Value {
    let mut command = ferrobase_test(&["config", "secret", "set", "pkg.fbtest.token", "--value-stdin", "--json"]);
    command.args(["--data", data.to_str().unwrap(), "--public-url", PUBLIC_URL, "--app", app.to_str().unwrap()]);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(format!("{value}\n").as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stdout));
    serde_json::from_slice(&output.stdout).unwrap()
}

/// The row of `fbtest` of `ferrobase package list --data <data> --json`.
fn listed(data: &Path, env: &[(&str, &str)]) -> Value {
    let mut command = ferrobase(&["package", "list", "--data", data.to_str().unwrap(), "--json"]);
    for (name, value) in env {
        command.env(name, value);
    }
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    let packages = document["packages"].as_array().unwrap();
    assert!(!packages.is_empty(), "{document}");
    packages.iter().find(|row| row["name"] == "fbtest").unwrap_or_else(|| panic!("{document}")).clone()
}

/// A1: with no secret the server starts and the package is inactive: one `package_state` line, 503 from its route and
/// from its top-level path, and its tables are there. The twin is A3.
#[test]
fn inactive_without_its_secret() {
    let app = fbtest_app();
    let data = private_dir();
    let logged = start(app.path(), data.path(), &[]);
    assert_inactive(get_json(&logged.server, "/api/fbtest/state"), "/api/fbtest/state");
    assert_inactive(get_json(&logged.server, "/.well-known/fbtest"), "/.well-known/fbtest");
    assert!(has_table(data.path(), "_fbtest_tokens"), "the tables of an inactive package are there");
    let log = logged.stop();
    let lines = state_lines(&log);
    assert_eq!(lines.len(), 1, "{log}");
    assert!(lines[0].contains("inactive") && lines[0].contains("pkg.fbtest.token"), "{}", lines[0]);
}

/// A2: a secret that the command stores on the running server needs a restart: the answer says so, the route stays 503,
/// and after a stop and a start of the same data the package is active.
#[test]
fn a_stored_secret_needs_a_restart() {
    let app = fbtest_app();
    let data = private_dir();
    let logged = start(app.path(), data.path(), &[]);
    assert_inactive(get_json(&logged.server, "/api/fbtest/state"), "/api/fbtest/state");
    let answer = set_token(app.path(), data.path(), "t1");
    assert_eq!(answer["result"]["restartNeeded"], true, "{answer}");
    assert_inactive(get_json(&logged.server, "/api/fbtest/state"), "/api/fbtest/state");
    drop(logged.stop());

    let again = start(app.path(), data.path(), &[]);
    assert_eq!(get_json(&again.server, "/api/fbtest/state"), (200, json!({"greeting": "hello", "tokens": 0})));
    let log = again.stop();
    let lines = state_lines(&log);
    assert_eq!(lines.len(), 1, "{log}");
    assert!(lines[0].contains("active") && !lines[0].contains("inactive"), "{}", lines[0]);
}

/// A3: with its secret in the env and a setting in the file the package is active: it reads the setting, writes a row
/// through its private table, and `package list` on the running server says `active` from the server.
#[test]
fn active_with_env() {
    let app = fbtest_app();
    let data = private_dir();
    config_file(data.path(), "[pkg.fbtest]\ngreeting = \"hi\"\n");
    let logged = start(app.path(), data.path(), &[TOKEN_ENV]);
    assert_eq!(get_json(&logged.server, "/api/fbtest/state"), (200, json!({"greeting": "hi", "tokens": 0})));
    let posted = ureq::post(&format!("{}/api/fbtest/tokens", logged.server.url)).send_string("abc").unwrap();
    assert_eq!(posted.status(), 204);
    assert_eq!(get_json(&logged.server, "/api/fbtest/state"), (200, json!({"greeting": "hi", "tokens": 1})));
    let row = listed(data.path(), &[]);
    assert_eq!((&row["state"], &row["stateSource"]), (&json!("active"), &json!("server")), "{row}");
    assert_eq!(row["missing"], json!([]), "{row}");
    let log = logged.stop();
    let lines = state_lines(&log);
    assert_eq!(lines.len(), 1, "{log}");
    assert!(lines[0].contains("active") && !lines[0].contains("inactive"), "{}", lines[0]);
}

/// R1: a JS package that needs `fbtest` provides to its two registries, and the routes of `fbtest` read them.
#[test]
fn the_registry_of_a_rust_package() {
    let app = fbtest_app();
    let dir = app.path().join("packages/crm");
    std::fs::create_dir_all(dir.join("server")).unwrap();
    std::fs::write(
        dir.join("manifest.ts"),
        "export default { name: 'crm', version: '1.0.0', description: 'Test package crm', peerVersions: { ferrobase: '*', fbtest: '*' }, server: 'server/index.ts' }\n",
    )
    .unwrap();
    // The check of `fbtest.echo` wants an object with a text `text` as the result of an entry.
    std::fs::write(
        dir.join("server/index.ts"),
        "import { registries } from 'ferrobase:server'
registries.provide('fbtest.echo', (input: { text: string }) => ({ text: 'crm:' + input.text }))
registries.provide('fbtest.labels', 'crm-label')
",
    )
    .unwrap();
    let data = private_dir();
    let logged = start(app.path(), data.path(), &[TOKEN_ENV]);
    assert_eq!(get_json(&logged.server, "/api/fbtest/echo?text=x"), (200, json!([{"package": "crm", "answer": {"text": "crm:x"}}])));
    assert_eq!(get_json(&logged.server, "/api/fbtest/labels"), (200, json!([{"package": "crm", "value": "crm-label"}])));
    drop(logged.stop());
}

/// R2: the declared top-level path and each path below it are the package's; a path that only starts with the same
/// letters is not. The twin of the last is a path that no package declares: the same answer.
#[test]
fn top_level_paths() {
    let app = fbtest_app();
    let data = private_dir();
    let logged = start(app.path(), data.path(), &[TOKEN_ENV]);
    assert_eq!(get(&logged.server, "/.well-known/fbtest"), (200, "fbtest".to_string()));
    assert_eq!(get(&logged.server, "/.well-known/fbtest/deep"), (200, "fbtest".to_string()));
    let near = get(&logged.server, "/.well-known/fbtestx");
    assert_ne!(near.1, "fbtest", "{near:?}");
    assert_eq!(near, get(&logged.server, "/.well-known/nothing"), "the static site answers both");
    drop(logged.stop());
}

/// R4: other first segments stay as they were: a name that is no package is the 404 JSON, and a core route answers.
#[test]
fn other_first_segments_stay() {
    let app = fbtest_app();
    let data = private_dir();
    let logged = start(app.path(), data.path(), &[TOKEN_ENV]);
    let (status, body) = get_json(&logged.server, "/api/notfbtest/x");
    assert_eq!((status, &body["error"]["code"]), (404, &json!("not_found")), "{body}");
    let sign_out =
        match ureq::post(&format!("{}/api/auth/sign-out", logged.server.url)).set("content-type", "application/json").send_string("{}") {
            Ok(response) => response.status(),
            Err(ureq::Error::Status(code, _)) => code,
            Err(error) => panic!("{error}"),
        };
    assert_eq!(sign_out, 204, "a core route of auth answers as before: a sign-out with no session is empty");
    drop(logged.stop());
}

/// R5: with no server `package list` computes the state from the env and the stored secrets, and says that it did.
#[test]
fn offline_state() {
    let app = fbtest_app();
    let data = private_dir();
    drop(start(app.path(), data.path(), &[]).stop());
    let row = listed(data.path(), &[]);
    assert_eq!((&row["state"], &row["stateSource"]), (&json!("inactive"), &json!("offline")), "{row}");
    assert_eq!(row["missing"], json!(["pkg.fbtest.token"]), "{row}");
    let row = listed(data.path(), &[TOKEN_ENV]);
    assert_eq!((&row["state"], &row["stateSource"]), (&json!("active"), &json!("offline")), "{row}");
    assert_eq!(row["missing"], json!([]), "{row}");
}

/// R5: the offline state reads the `.env` file of the data directory (a secret from it makes the package active) and its
/// configuration file (a file that the checks refuse is an error of `package list`; a secret is never read from it, so a
/// valid file with no token leaves the package inactive).
#[test]
fn offline_state_reads_the_env_file_and_the_config_file() {
    let app = fbtest_app();
    let data = private_dir();
    drop(start(app.path(), data.path(), &[]).stop());

    let env_file = data.path().join(".env");
    std::fs::write(&env_file, "FERROBASE_PKG_FBTEST_TOKEN=t1\n").unwrap();
    std::fs::set_permissions(&env_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let row = listed(data.path(), &[]);
    assert_eq!((&row["state"], &row["stateSource"]), (&json!("active"), &json!("offline")), "{row}");
    std::fs::remove_file(&env_file).unwrap();

    config_file(data.path(), "[pkg.fbtest]\ngreeting = \"hi\"\n");
    let row = listed(data.path(), &[]);
    assert_eq!((&row["state"], &row["missing"]), (&json!("inactive"), &json!(["pkg.fbtest.token"])), "{row}");

    config_file(data.path(), "this is [not toml\n");
    let output = ferrobase(&["package", "list", "--data", data.path().to_str().unwrap(), "--json"]).output().unwrap();
    assert_ne!(output.status.code(), Some(0), "a configuration file that does not parse must stop the list");
    assert!(String::from_utf8_lossy(&output.stderr).contains("ferrobase.toml"), "{}", String::from_utf8_lossy(&output.stderr));
}
