//! `ferrobase push devices|remove|test|captured` (part 1e-7, Task 11): the control ops of the push service, through the
//! control socket of a running `serve` or `test-server`. One hook serves the backup ops and the push ops.
//!
//! No test sleeps or polls. Each wait is a ready line, an answer or the exit of a child; the server is a child process that
//! the test stops in order (drop = SIGTERM). Each data directory is a private (0700) tempdir. No random input.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Output;

use common::{EXAMPLE, PUBLIC_URL, Server, exit_output, ferrobase, serve_command, start_command, token_for};
use serde_json::{Value, json};

fn private_dir() -> tempfile::TempDir {
    tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap()
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn all_output(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

fn json_of(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("not JSON: {}", all_output(output)))
}

/// `ferrobase push <args> --data <data>` (with `--json` when `json`).
fn push(data: &Path, args: &[&str], json: bool) -> Output {
    let mut command = ferrobase(&["push"]);
    command.args(args).args(["--data", text(data)]);
    if json {
        command.arg("--json");
    }
    exit_output(&mut command)
}

fn serve(data: &Path) -> Server {
    start_command(&mut serve_command(Path::new(EXAMPLE), data))
}

/// Registers an Android device for the bearer `token`; the id of the device.
fn register(server: &Server, token: &str, device_token: &str) -> String {
    let body = json!({ "platform": "android", "token": device_token, "bundle": "org.example.app", "environment": "production" });
    let answer = ureq::post(&format!("{}/api/push/devices", server.url))
        .set("authorization", &format!("Bearer {token}"))
        .set("content-type", "application/json")
        .send_string(&body.to_string())
        .unwrap()
        .into_string()
        .unwrap();
    let answer: Value = serde_json::from_str(&answer).unwrap();
    answer["device"]["id"].as_str().unwrap().to_owned()
}

/// L1: list, send, capture, remove; no output shows the device token.
#[test]
fn devices_test_captured_remove() {
    let data = private_dir();
    let server = serve(data.path());
    let token = token_for(data.path(), "push-l1");
    let device_token = "tok-secret-l1-android";
    let id = register(&server, &token, device_token);
    let email = "push-l1@example.test";

    let listed = push(data.path(), &["devices", "--user", email], true);
    assert_eq!(listed.status.code(), Some(0), "{}", all_output(&listed));
    let document = json_of(&listed);
    assert_eq!(document["devices"].as_array().map(Vec::len), Some(1), "{document}");
    assert_eq!(document["devices"][0]["id"], json!(id));
    assert_eq!(document["devices"][0]["platform"], "android");
    let text_listed = push(data.path(), &["devices", "--user", email], false);
    let line = String::from_utf8_lossy(&text_listed.stdout).to_string();
    assert!(line.starts_with(&format!("{id}  android  production  org.example.app  seen ")), "{line}");
    assert!(!line.contains("disabled"), "a live device: {line}");

    let sent = push(data.path(), &["test", "--user", email], false);
    assert_eq!(String::from_utf8_lossy(&sent.stdout), "captured 1, failed 0, disabled 0\n", "{}", all_output(&sent));

    let captured = push(data.path(), &["captured"], true);
    assert_eq!(captured.status.code(), Some(0), "{}", all_output(&captured));
    let document = json_of(&captured);
    assert_eq!(document["transport"], "capture");
    let pushes = document["pushes"].as_array().unwrap();
    assert_eq!(pushes.len(), 1, "{document}");
    assert_eq!(pushes[0]["device"], json!(id));
    assert!(pushes[0]["payload"].to_string().contains("\"Test\""), "{}", pushes[0]);
    let captured_text = push(data.path(), &["captured"], false);
    let line = String::from_utf8_lossy(&captured_text.stdout).to_string();
    assert_eq!(line.lines().count(), 1, "{line}");
    assert!(line.contains(&format!("  android  {id}  ")), "{line}");

    for output in [&listed, &text_listed, &sent, &captured, &captured_text] {
        assert!(!all_output(output).contains(device_token), "the token is in an output: {}", all_output(output));
    }

    let removed = push(data.path(), &["remove", &id], false);
    assert_eq!(String::from_utf8_lossy(&removed.stdout), "removed\n", "{}", all_output(&removed));
    let again = push(data.path(), &["remove", &id], false);
    assert_eq!(String::from_utf8_lossy(&again.stdout), "no such device\n", "{}", all_output(&again));
    let empty = json_of(&push(data.path(), &["devices", "--user", email], true));
    assert_eq!(empty["devices"], json!([]));
}

/// L2: with no server each command exits 1 with `server_not_running` and makes no file.
#[test]
fn no_server() {
    let data = private_dir();
    let commands: [&[&str]; 4] = [
        &["devices", "--user", "a@example.test"],
        &["remove", "01ARZ3NDEKTSV4RRFFQ69G5FAV"],
        &["test", "--user", "a@example.test"],
        &["captured"],
    ];
    for args in commands {
        let output = push(data.path(), args, true);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {}", all_output(&output));
        assert_eq!(json_of(&output)["error"]["code"], "server_not_running", "{args:?}");
        let plain = push(data.path(), args, false);
        assert_eq!(plain.status.code(), Some(1), "{args:?}");
        let message = String::from_utf8_lossy(&plain.stderr).to_string();
        assert!(message.contains("server_not_running") && message.contains("this command needs the running server"), "{message}");
        let files: Vec<_> = std::fs::read_dir(data.path()).unwrap().collect();
        assert!(files.is_empty(), "{args:?} made files: {files:?}");
    }
}

/// L3: the one hook serves the backup ops too.
#[test]
fn backup_ops_still_work() {
    let data = private_dir();
    let _server = serve(data.path());
    let mut command = ferrobase(&["backup", "now"]);
    command.args(["--data", text(data.path()), "--public-url", PUBLIC_URL, "--json"]);
    let output = exit_output(&mut command);
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert_eq!(json_of(&output)["kind"], "manual");
}

/// L4: a user that does not exist is `not_found`.
#[test]
fn a_user_that_does_not_exist() {
    let data = private_dir();
    let _server = serve(data.path());
    for args in [&["devices", "--user", "nobody@x.example"][..], &["test", "--user", "nobody@x.example"][..]] {
        let output = push(data.path(), args, true);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {}", all_output(&output));
        assert_eq!(json_of(&output)["error"]["code"], "not_found", "{args:?}");
    }
}

// L5 (`the_test_server_has_the_push_ops`) is in `tests/test_server.rs`: it needs the harness app of `test-server`.
