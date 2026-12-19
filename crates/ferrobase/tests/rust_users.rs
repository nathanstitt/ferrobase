//! The users handle of a Rust package on a real binary (plan mail-1b, Task 4): the routes `users/disable` and
//! `users/admins` of the test package `fbtest` call `cx.users()` on `ferrobase-test serve`. A disable writes the event
//! `user.disabled` with the actor `package:fbtest` and the reason; a second disable changes nothing; the last owner is
//! kept; the list of the admins is the enabled managers by id. The tests of each rule are in
//! `crates/ferrobase-auth/tests/package_users.rs`.
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::io::Write as _;
use std::path::Path;
use std::process::Stdio;

use common::{PUBLIC_URL, Server, example_copy, ferrobase, ferrobase_test, private_dir, start_command};
use serde_json::{Value, json};

const PASSWORD: &str = "a long password of a cli user";
const REASON: &str = "five hard bounces";

/// The app of the example with `fbtest` installed.
fn fbtest_app() -> tempfile::TempDir {
    let app = example_copy();
    let file = app.path().join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).expect("package.json")).expect("JSON");
    package["ferrobase"]["packages"] = json!(["fbtest"]);
    std::fs::write(file, package.to_string()).expect("package.json");
    app
}

/// `ferrobase-test serve` with `fbtest` active and TinyCld's roles: `owner, admin, member`, the managers `owner, admin`
/// and the owner role `owner`.
fn start(app: &Path, data: &Path) -> Server {
    let (app, data) = (app.to_str().expect("a path"), data.to_str().expect("a path"));
    let mut command = ferrobase_test(&["serve", "--app", app, "--data", data, "--port", "0", "--public-url", PUBLIC_URL]);
    command.args(["--set", "auth.roles=owner,admin,member", "--set", "auth.managerRoles=owner,admin", "--set", "auth.firstRole=owner"]);
    start_command(command.env("FERROBASE_PKG_FBTEST_TOKEN", "t1"))
}

/// The id of a new user with `role`, made with `ferrobase auth create-user` through the socket of the server.
fn create(data: &Path, email: &str, role: &str) -> String {
    let mut command = ferrobase(&["auth"]);
    command.args(["create-user", "--email", email, "--role", role, "--password-stdin", "--json"]);
    command.args(["--data", data.to_str().expect("a path"), "--public-url", PUBLIC_URL]);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("the command");
    child.stdin.take().expect("stdin").write_all(format!("{PASSWORD}\n").as_bytes()).expect("the input");
    let output = child.wait_with_output().expect("the output");
    let answer: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("not one JSON line; stderr {}", String::from_utf8_lossy(&output.stderr)));
    assert_eq!(answer["ok"], true, "{answer}");
    answer["result"]["user"]["id"].as_str().expect("an id").to_string()
}

/// The status and the JSON body of `<method> <path>` with `body`.
fn call(server: &Server, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
    let request = ureq::request(method, &format!("{}{path}", server.url));
    let sent = match body {
        Some(body) => request.set("Content-Type", "application/json").send_string(&body.to_string()),
        None => request.call(),
    };
    let response = match sent {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("the request did not reach the server: {error}"),
    };
    let status = response.status();
    let text = response.into_string().expect("the body");
    (status, serde_json::from_str(&text).expect("a JSON body"))
}

fn disable(server: &Server, user: &str) -> (u16, Value) {
    call(server, "POST", "/api/fbtest/users/disable", Some(&json!({ "user": user, "reason": REASON })))
}

/// The rows `(actor, detail)` of the events `user.disabled` of `user`.
fn disable_events(data: &Path, user: &str) -> Vec<(Option<String>, Value)> {
    let conn = ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("the database");
    conn.prepare("SELECT actor, detail FROM _auth_events WHERE event = 'user.disabled' AND user = ?1 ORDER BY id")
        .expect("the statement")
        .query_map([user], |row| Ok((row.get(0)?, row.get::<_, String>(1)?)))
        .expect("the rows")
        .map(|row| {
            let (actor, detail) = row.expect("a row");
            (actor, serde_json::from_str(&detail).expect("a JSON detail"))
        })
        .collect()
}

/// H1 `the_handle_disables_and_lists_admins`: the route disables bob (`true`, one event with the actor `package:fbtest`
/// and the reason), a second disable is `false` with no second event, the one owner is `last_owner` (409), and the admins
/// are the enabled owner and admin, by id.
#[test]
fn the_handle_disables_and_lists_admins() {
    let (app, data) = (fbtest_app(), private_dir());
    let server = start(app.path(), data.path());
    let owner = create(data.path(), "owner@example.test", "owner");
    let admin = create(data.path(), "admin@example.test", "admin");
    let bob = create(data.path(), "bob@example.test", "member");

    assert_eq!(disable(&server, &bob), (200, json!({ "disabled": true })));
    let events = disable_events(data.path(), &bob);
    assert_eq!(events, vec![(Some("package:fbtest".to_string()), json!({ "reason": REASON }))]);
    assert_eq!(disable(&server, &bob), (200, json!({ "disabled": false })), "a second disable changes nothing");
    assert_eq!(disable_events(data.path(), &bob).len(), 1, "no second event");

    let (status, body) = disable(&server, &owner);
    assert_eq!((status, body["error"]["code"].as_str()), (409, Some("last_owner")), "{body}");
    assert!(disable_events(data.path(), &owner).is_empty(), "a refusal writes no event");

    let (status, body) = call(&server, "GET", "/api/fbtest/users/admins", None);
    assert_eq!(status, 200, "{body}");
    let mut expected = vec![owner, admin];
    expected.sort();
    assert_eq!(body, json!({ "admins": expected }));
}
