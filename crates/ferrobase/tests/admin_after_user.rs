//! The `user` of an `after` hook of `users` for a write through the admin routes (plan small-fixes-6, Task 3): the
//! fixture `tests/fixtures/after_user` has the package `watch`, whose hooks keep `{ op, record, user, authority, origin }`
//! of each write of `users` in KV, and a public route that reads them. The roles are those of TinyCld (`owner` and
//! `admin` are managers). A write of a manager or of a superuser (also by an API token) through R43 and R44 gives the
//! hook that signed-in user; a write of the CLI gives `null`. Each one has the authority `full` and the origin `server`.
//!
//! Test rules: no sleep. The wait for the hooks is a loop of requests, with `HANG_GUARD` as its failure path only.
#![cfg(unix)]
use crate::common;

use std::{collections::BTreeSet, path::Path, time::Instant};

use common::{Server, auth_json, seed::write_private, serve_command, start_command};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/after_user");
const PASSWORD: &str = "a long password of a test user\n";

/// A copy of the fixture with a link to the example's `node_modules`.
fn fixture_app() -> tempfile::TempDir {
    let app = ferrobase_testlog::private_tempdir();
    common::copy_dir(Path::new(FIXTURE), app.path());
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
    std::os::unix::fs::symlink(modules, app.path().join("node_modules")).unwrap();
    app
}

/// A data directory with the roles of TinyCld: `owner` and `admin` are managers, `owner` is the first role.
fn data_dir() -> tempfile::TempDir {
    let data = ferrobase_testlog::private_tempdir();
    let roles = "roles = [\"owner\", \"admin\", \"member\", \"guest\"]\nmanagerRoles = [\"owner\", \"admin\"]\nfirstRole = \"owner\"\n";
    write_private(&data.path().join("ferrobase.toml"), &format!("[auth]\n{roles}"));
    data
}

/// The result of `auth <args> --json`, which must pass.
fn ok(data: &Path, args: &[&str], stdin: &str) -> Value {
    let answer = auth_json(data, args, stdin);
    assert_eq!(answer["ok"], true, "auth {args:?}: {answer}");
    answer["result"].clone()
}

/// `auth create-user` of `<name>@example.test` with `role` and a password; `more` adds flags. Returns the id.
fn create(data: &Path, name: &str, role: &str, more: &[&str]) -> String {
    let email = format!("{name}@example.test");
    let mut args = vec!["create-user", "--email", &email, "--role", role, "--password-stdin"];
    args.extend_from_slice(more);
    ok(data, &args, PASSWORD)["user"]["id"].as_str().unwrap().to_string()
}

/// The status and the JSON body of a request with the bearer `token`.
fn call(server: &Server, method: &str, path: &str, token: &str, body: Option<&Value>) -> (u16, Value) {
    let request = ureq::request(method, &format!("{}{path}", server.url))
        .set("Content-Type", "application/json")
        .set("Authorization", &format!("Bearer {token}"));
    let sent = match body {
        Some(body) => request.send_string(&body.to_string()),
        None => request.call(),
    };
    let (status, text) = match sent {
        Ok(answer) => (answer.status(), answer.into_string().unwrap()),
        Err(ureq::Error::Status(status, answer)) => (status, answer.into_string().unwrap()),
        Err(error) => panic!("no answer to {method} {path}: {error}"),
    };
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// The rows that the hooks kept, once a row of each id of `records` is there.
fn seen_once(server: &Server, records: &BTreeSet<String>) -> Vec<Value> {
    let started = Instant::now();
    loop {
        let text = ureq::get(&format!("{}/api/watch/seen", server.url)).call().unwrap().into_string().unwrap();
        let rows: Vec<Value> = serde_json::from_str(&text).unwrap();
        let found: BTreeSet<String> = rows.iter().filter_map(|row| row["record"].as_str().map(str::to_string)).collect();
        if records.is_subset(&found) {
            return rows;
        }
        assert!(started.elapsed() < HANG_GUARD, "no hook row of each of {records:?}: {rows:?}");
    }
}

/// The set of `(op, user, authority, origin)` of the rows of `record`.
fn saw(rows: &[Value], record: &str) -> BTreeSet<String> {
    rows.iter()
        .filter(|row| row["record"] == record)
        .map(|row| json!([row["op"], row["user"], row["authority"], row["origin"]]).to_string())
        .collect()
}

fn one(op: &str, user: &Value) -> BTreeSet<String> {
    [json!([op, user, "full", "server"]).to_string()].into()
}

/// A signed-in owner (a manager) changes and deletes a member through R43 and R44: the hooks get the owner, with the
/// session of the request. A superuser by an API token (scopes `read` and `admin`) changes a member through R43: the hook gets the
/// superuser. The CLI changes a member through the control socket: the hook gets `null`. Each has the authority `full`
/// and the origin `server`.
#[test]
fn an_after_hook_of_an_admin_route_write_gets_the_signed_in_user() {
    let app = fixture_app();
    let data = data_dir();
    let root = create(data.path(), "root", "admin", &["--superuser"]);
    let owner = create(data.path(), "owner", "owner", &[]);
    let [m1, m2, m3, m4] = ["m1", "m2", "m3", "m4"].map(|name| create(data.path(), name, "member", &[]));
    let server = start_command(&mut serve_command(app.path(), data.path()));
    let owner_token = ok(data.path(), &["token", "--user", "owner@example.test"], "")["accessToken"].as_str().unwrap().to_string();
    // R43 answers data, so it needs `read` beside `admin` (spec 12.7 of 1c).
    let api = ["api-token", "create", "--user", "root@example.test", "--expires-in-days", "1", "--scope", "read", "--scope", "admin"];
    let root_token = ok(data.path(), &api, "")["token"].as_str().unwrap().to_string();

    let (status, body) = call(&server, "PATCH", &format!("/api/auth/admin/users/{m1}"), &owner_token, Some(&json!({"name": "Renamed"})));
    assert_eq!(status, 200, "{body}");
    let (status, body) = call(&server, "DELETE", &format!("/api/auth/admin/users/{m2}"), &owner_token, None);
    assert_eq!(status, 204, "{body}");
    let (status, body) = call(&server, "PATCH", &format!("/api/auth/admin/users/{m3}"), &root_token, Some(&json!({"name": "By token"})));
    assert_eq!(status, 200, "{body}");
    ok(data.path(), &["set-role", "--user", "m4@example.test", "--role", "guest"], "");

    let records: BTreeSet<String> = [&m1, &m2, &m3, &m4].into_iter().cloned().collect();
    let rows = seen_once(&server, &records);
    let by_owner = json!({"id": owner, "role": "owner", "session": {"kind": "user", "mfa": false}});
    let by_root = json!({"id": root, "role": "admin", "session": {"kind": "api_token", "mfa": false}});
    assert_eq!(saw(&rows, &m1), one("update", &by_owner), "R43 of the owner: {rows:?}");
    assert_eq!(saw(&rows, &m2), one("update", &by_owner), "R44 of the owner (a delete is an update of the row): {rows:?}");
    assert_eq!(saw(&rows, &m3), one("update", &by_root), "R43 of the superuser's API token: {rows:?}");
    assert_eq!(saw(&rows, &m4), one("update", &Value::Null), "the CLI: {rows:?}");
}
