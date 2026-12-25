//! The `user` of an `after` hook of `users` for a write through the admin routes (plan small-fixes-6, Task 3): the
//! fixture `tests/fixtures/after_user` has the package `watch`, whose hooks keep `{ op, record, user, authority, origin }`
//! of each write of `users` in KV, and a public route that reads them. Its `package.json` gives the roles of TinyCld
//! (`owner` and `admin` are managers). A write of a manager or of a superuser (also by an API token) through R40, R43
//! and R44 gives the hook that signed-in user; a write of the CLI gives `null`. Each one has the authority `full`, and
//! the origin `server`, but each user delete (R44, `auth.admin.remove`, R57, the CLI) has the origin `offboard`.
//!
//! Test rules: no sleep, no time bound. The server is `ferrobase test-server`: `/_test/settled` answers when each
//! `after` hook of the writes before it ended, so the test reads the exact set of the hook rows.
#![cfg(unix)]
use crate::common;

use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Stdio},
};

use common::{control_post, ferrobase, wait_guarded};
use ferrobase_sync::test_support::test_id;
use serde_json::{Value, json};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/after_user");
/// The public URL of `test-server`: its own address (with no port).
const PUBLIC_URL: &str = "http://127.0.0.1";

/// A copy of the fixture with a link to the example's `node_modules`.
fn fixture_app() -> tempfile::TempDir {
    let app = ferrobase_testlog::private_tempdir();
    common::copy_dir(Path::new(FIXTURE), app.path());
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
    std::os::unix::fs::symlink(modules, app.path().join("node_modules")).unwrap();
    app
}

/// A running `ferrobase test-server`: the end of its stdin stops it.
struct TestServer {
    child: Child,
    stdin: Option<ChildStdin>,
    /// Kept open: a dropped reader closes the pipe, and a later write of the server to stdout fails (`EPIPE`).
    _stdout: BufReader<ChildStdout>,
    url: String,
    /// The ready line: its control token goes with each request to a control route.
    ready: Value,
    data: PathBuf,
}

impl TestServer {
    /// `test-server` on `app`, with its temporary data directory in `tmp`.
    fn start(app: &Path, tmp: &Path) -> TestServer {
        let mut child = ferrobase(&["test-server", "--app", app.to_str().unwrap()])
            .env("TMPDIR", tmp)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let mut line = String::new();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        stdout.read_line(&mut line).unwrap();
        let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
        let url = ready["url"].as_str().unwrap().to_string();
        // Only the data directory of the server has this prefix (`src/test_server.rs`); other entries of `tmp` are not it.
        let data = std::fs::read_dir(tmp)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with("ferrobase-test-server-")))
            .expect("the data directory");
        TestServer { child, stdin, _stdout: stdout, url, ready, data }
    }

    /// A `POST` of the control route `path` (with the control token) and its JSON answer.
    fn post(&self, path: &str, body: &Value) -> Value {
        let answer = control_post(&self.url, &self.ready, path).send_string(&body.to_string());
        serde_json::from_str(&answer.unwrap_or_else(|error| panic!("{path}: {error}")).into_string().unwrap()).unwrap()
    }

    /// A new user of `role` (`/_test/user`): its id and an access token of a new session.
    fn user(&self, role: &str, superuser: bool) -> (String, String) {
        let made = self.post("/_test/user", &json!({"role": role, "superuser": superuser}));
        (made["id"].as_str().unwrap().to_string(), made["token"].as_str().unwrap().to_string())
    }

    /// The rows that the hooks kept, after each `after` hook of the writes so far ended: the KV key of each (one for
    /// each run) and its `[op, record, user, authority, origin]`.
    fn seen(&self) -> BTreeMap<String, String> {
        // No `after` run failed (g88: the answer counts the failed runs and attempts).
        assert_eq!(self.post("/_test/settled", &json!({})), json!({"afterFailed": 0, "afterAttemptsFailed": 0}));
        let text = ureq::get(&format!("{}/api/watch/seen", self.url)).call().unwrap().into_string().unwrap();
        let rows: Vec<Value> = serde_json::from_str(&text).unwrap();
        let kept = |row: &Value| json!([row["op"], row["record"], row["user"], row["authority"], row["origin"]]).to_string();
        rows.iter().map(|row| (row["key"].as_str().unwrap().to_string(), kept(row))).collect()
    }

    /// The status and the JSON body of a request with the bearer `token`.
    fn call(&self, method: &str, path: &str, token: &str, body: Option<&Value>) -> (u16, Value) {
        let request = ureq::request(method, &format!("{}{path}", self.url))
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

    /// The result of `ferrobase auth <args> --json` through the control socket of the server; it must pass.
    fn cli(&self, args: &[&str]) -> Value {
        let mut command = ferrobase(&["auth"]);
        command.args(args).args(["--data", self.data.to_str().unwrap(), "--public-url", PUBLIC_URL, "--json"]);
        let output = common::guarded_output(command.stdin(Stdio::null()));
        let answer: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|_| panic!("auth {args:?}: no JSON answer: {}", String::from_utf8_lossy(&output.stderr)));
        assert_eq!(answer["ok"], true, "auth {args:?}: {answer}");
        answer["result"].clone()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        drop(self.stdin.take());
        if let Err(message) = wait_guarded(&mut self.child)
            && !std::thread::panicking()
        {
            panic!("{message}");
        }
    }
}

/// One expected hook row: `op` of the user `record`, seen with `user`, the authority `full` and `origin`.
fn row(op: &str, record: &str, user: &Value, origin: &str) -> String {
    json!([op, record, user, "full", origin]).to_string()
}

/// A signed-in owner (a manager) creates, changes and deletes members through R40, R43 and R44: the hooks get the
/// owner, with the session of the request. A superuser by an API token (scopes `read` and `admin`) changes a member
/// through R43: the hook gets the superuser. The CLI changes a member through the control socket: the hook gets
/// `null`. Each has the authority `full` and the origin `server`, but the R44 delete has the origin `offboard`, and the
/// writes add no other hook row.
#[test]
fn an_after_hook_of_an_admin_route_write_gets_the_signed_in_user() {
    let (app, tmp) = (fixture_app(), ferrobase_testlog::private_tempdir());
    let server = TestServer::start(app.path(), tmp.path());
    let (owner, owner_token) = server.user("owner", false);
    let (root, _) = server.user("admin", true);
    let [m1, m2, m3, m4] = ["member"; 4].map(|role| server.user(role, false).0);
    // R43 answers data, so it needs `read` beside `admin` (spec 12.7 of 1c).
    let api = ["api-token", "create", "--user", root.as_str(), "--expires-in-days", "1", "--scope", "read", "--scope", "admin"];
    let root_token = server.cli(&api)["token"].as_str().unwrap().to_string();
    let before = server.seen();

    let m5 = test_id("m5");
    let invite = json!({"id": m5, "email": "m5@example.test", "role": "member", "sendMail": false});
    let (status, body) = server.call("POST", "/api/auth/admin/users", &owner_token, Some(&invite));
    assert_eq!(status, 200, "R40: {body}");
    let (status, body) = server.call("PATCH", &format!("/api/auth/admin/users/{m1}"), &owner_token, Some(&json!({"name": "Renamed"})));
    assert_eq!(status, 200, "R43: {body}");
    let (status, body) = server.call("DELETE", &format!("/api/auth/admin/users/{m2}"), &owner_token, None);
    // R44 answers the counts of the offboard (plan offboard, D4).
    assert_eq!(status, 200, "R44: {body}");
    let (status, body) = server.call("PATCH", &format!("/api/auth/admin/users/{m3}"), &root_token, Some(&json!({"name": "By token"})));
    assert_eq!(status, 200, "R43 by an API token: {body}");
    server.cli(&["set-role", "--user", &m4, "--role", "guest"]);

    // Each run of a hook is one row: a sorted list, so a run that came twice shows.
    let mut added: Vec<String> = server.seen().into_iter().filter(|(key, _)| !before.contains_key(key)).map(|(_, row)| row).collect();
    added.sort();
    // A session that no package started has the package and the reason null.
    let session = |kind: &str| json!({"kind": kind, "mfa": false, "package": null, "reason": null});
    let by_owner = json!({"id": owner, "role": "owner", "session": session("user")});
    let by_root = json!({"id": root, "role": "admin", "session": session("api_token")});
    let mut want = vec![
        row("create", &m5, &by_owner, "server"),
        row("update", &m1, &by_owner, "server"),
        // A delete keeps the row in the state "deleted" (spec 6a): an update, of the offboard write.
        row("update", &m2, &by_owner, "offboard"),
        row("update", &m3, &by_root, "server"),
        row("update", &m4, &Value::Null, "server"),
    ];
    want.sort();
    assert_eq!(added, want);
}

/// Each other path of a user delete shares the commit of R44: `auth.admin.remove` of server code (a route of the
/// owner), R57 (`DELETE /api/auth/me`) and the CLI `delete-user`. The hook of each deleted row gets the origin
/// `offboard`, with `user` null.
#[test]
fn an_after_hook_of_each_other_user_delete_gets_the_origin_offboard() {
    let (app, tmp) = (fixture_app(), ferrobase_testlog::private_tempdir());
    let server = TestServer::start(app.path(), tmp.path());
    let (_, owner_token) = server.user("owner", false);
    let (m1, _) = server.user("member", false);
    let (m2, m2_token) = server.user("member", false);
    let (m3, _) = server.user("member", false);
    let before = server.seen();

    let (status, body) = server.call("POST", "/api/watch/remove", &owner_token, Some(&json!({"id": m1})));
    assert_eq!(status, 200, "auth.admin.remove: {body}");
    let (status, body) = server.call("DELETE", "/api/auth/me", &m2_token, None);
    assert_eq!(status, 200, "R57: {body}");
    server.cli(&["delete-user", "--user", &m3]);

    let mut added: Vec<String> = server.seen().into_iter().filter(|(key, _)| !before.contains_key(key)).map(|(_, row)| row).collect();
    added.sort();
    let mut want = [&m1, &m2, &m3].map(|id| row("update", id, &Value::Null, "offboard")).to_vec();
    want.sort();
    assert_eq!(added, want);
}
