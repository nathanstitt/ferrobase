//! The seat rule of an app in the binary (gap G62, task T4): the fixture `tests/fixtures/seat` has the package `seats`,
//! whose `hooks.beforeSeat` refuses a write that gives one more seat (a user that is not a guest) than its setting `cap`
//! (3), with the message `no free seat for <kind>`. `ferrobase seed` makes the data directory; `serve` and the auth CLI
//! run on it. No test sleeps or bounds a time: each wait is on an answer or on the end of a process.
#![cfg(unix)]
use crate::common;

use std::{collections::BTreeSet, path::Path, process::Output};

use common::{
    PUBLIC_URL, Server, ferrobase, guarded_output,
    seed::{db_of, report_of, run, stderr_of, table, write_private},
    serve_command, start_command,
};
use ferrobase_sync::test_support::test_id;
use serde_json::{Value, json};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/seat");
const SERVER: &str = "packages/seats/server/index.ts";
/// The line of the direct CLI (no server) before a seat-granting op of an app with a seat rule.
const NOT_CHECKED: &str = "seat rule not checked: server not running";

/// A copy of the fixture with a link to the example's `node_modules`.
fn fixture_app() -> tempfile::TempDir {
    let app = ferrobase_testlog::private_tempdir();
    common::copy_dir(Path::new(FIXTURE), app.path());
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
    std::os::unix::fs::symlink(modules, app.path().join("node_modules")).unwrap();
    app
}

/// A data directory whose configuration file gives the roles `admin`, `member` and `guest`: `serve`, `seed` and the
/// direct CLI read it.
fn data_dir() -> tempfile::TempDir {
    let data = ferrobase_testlog::private_tempdir();
    write_private(&data.path().join("ferrobase.toml"), "[auth]\nroles = [\"admin\", \"member\", \"guest\"]\n");
    data
}

/// `ferrobase seed --data <data> --app <app> --env <env> --json --test-held-limits`.
fn seed(app: &Path, data: &Path, env: &str) -> Output {
    let mut command = ferrobase(&["seed", "--data", data.to_str().unwrap(), "--app", app.to_str().unwrap(), "--env", env, "--json"]);
    command.arg("--test-held-limits").env("FERROBASE_HTTP_PUBLIC_URL", PUBLIC_URL);
    run(&mut command)
}

/// `ferrobase auth <args> --data <data> --public-url <PUBLIC_URL>`: through the socket of a running server, else directly.
/// Its stdin is a password (for `--password-stdin`), from a private file.
fn auth(data: &Path, args: &[&str]) -> Output {
    let dir = ferrobase_testlog::private_tempdir();
    let password = dir.path().join("password");
    write_private(&password, "a long password of a test user\n");
    let mut command = ferrobase(&["auth"]);
    command.args(args).args(["--data", data.to_str().unwrap(), "--public-url", PUBLIC_URL]);
    guarded_output(command.stdin(std::fs::File::open(&password).unwrap()))
}

/// The JSON answer of `auth <args> --json`, and its stderr.
fn auth_answer(data: &Path, args: &[&str]) -> (Value, String) {
    let mut all = args.to_vec();
    all.push("--json");
    let output = auth(data, &all);
    let answer = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("auth {args:?}: no JSON answer: {}", String::from_utf8_lossy(&output.stdout)));
    (answer, stderr_of(&output))
}

/// The count of the lines `NOT_CHECKED` in `stderr`.
fn not_checked_lines(stderr: &str) -> usize {
    stderr.lines().filter(|line| *line == NOT_CHECKED).count()
}

/// `auth create-user` of `email` with `role` as an invite, and more arguments.
fn create_args<'a>(email: &'a str, role: &'a str, more: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["create-user", "--email", email, "--role", role, "--invite"];
    args.extend_from_slice(more);
    args
}

/// `auth create-user` of the superuser `root@example.test` (role `admin`), with a password: a superuser gets no invite.
const ROOT: [&str; 7] = ["create-user", "--email", "root@example.test", "--role", "admin", "--superuser", "--password-stdin"];

/// The status and the JSON body of a request to the server.
fn call(server: &Server, method: &str, path: &str, token: Option<&str>, body: &Value) -> (u16, Value) {
    let mut request = ureq::request(method, &format!("{}{path}", server.url)).set("Content-Type", "application/json");
    if let Some(token) = token {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    let (status, text) = match request.send_string(&body.to_string()) {
        Ok(answer) => (answer.status(), answer.into_string().unwrap()),
        Err(ureq::Error::Status(status, answer)) => (status, answer.into_string().unwrap()),
        Err(error) => panic!("no answer to {method} {path}: {error}"),
    };
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// R40 of `name` with `role`.
fn invite(server: &Server, token: &str, name: &str, role: &str) -> (u16, Value) {
    let body = json!({"id": test_id(name), "email": format!("{name}@example.test"), "role": role});
    call(server, "POST", "/api/auth/admin/users", Some(token), &body)
}

/// R43 of the user `name`.
fn patch(server: &Server, token: &str, name: &str, value: &Value) -> (u16, Value) {
    call(server, "PATCH", &format!("/api/auth/admin/users/{}", test_id(name)), Some(token), value)
}

/// The route of the fixture: `db.update('users', <name>, { role })` in server code.
fn route_role(server: &Server, name: &str, role: &str) -> Value {
    let (status, body) = call(server, "POST", "/api/seats/role", None, &json!({"id": test_id(name), "role": role}));
    assert_eq!(status, 200, "{body}");
    body
}

/// The status, the code and the message of a refused answer.
fn refusal((status, body): (u16, Value)) -> (u16, String, String) {
    let text = |key: &str| body["error"][key].as_str().unwrap_or_default().to_string();
    (status, text("code"), text("message"))
}

fn seat_refused(kind: &str) -> (u16, String, String) {
    (402, "seat_refused".to_string(), format!("no free seat for {kind}"))
}

/// The rows of `users`, `_credentials`, `_auth_tokens` and `_auth_events` of the database of `data`, each as the text of
/// its values. Each statement is static.
fn snapshot(data: &Path) -> BTreeSet<String> {
    let conn = ferrobase_data::connection::open_with_flags(db_of(data), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut rows = BTreeSet::new();
    for (name, sql) in [
        ("users", "SELECT * FROM users"),
        ("_credentials", "SELECT * FROM _credentials"),
        ("_auth_tokens", "SELECT * FROM _auth_tokens"),
        ("_auth_events", "SELECT * FROM _auth_events"),
    ] {
        let mut statement = conn.prepare(sql).unwrap();
        let columns = statement.column_count();
        let mut found = statement.query([]).unwrap();
        while let Some(row) = found.next().unwrap() {
            let values: Vec<String> = (0..columns).map(|index| format!("{:?}", row.get_ref(index).unwrap())).collect();
            rows.insert(format!("{name}: {}", values.join(", ")));
        }
    }
    rows
}

/// The role of the user `name`.
fn role_of(data: &Path, name: &str) -> String {
    let id = test_id(name);
    let users = table(&db_of(data), "users");
    users.iter().find(|row| row["id"] == id.as_str()).unwrap_or_else(|| panic!("no user {name}"))["role"].as_str().unwrap().to_string()
}

/// The emails of the users that take a seat: live (not deleted, not disabled) and not guests.
fn seated(data: &Path) -> BTreeSet<String> {
    table(&db_of(data), "users")
        .into_iter()
        .filter(|row| row["deleted"] == 0 && row["disabled"] == 0 && row["role"] != "guest")
        .map(|row| row["email"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// The direct CLI (a stopped server) does not run the seat rule: before each seat-granting op of an app whose server code
/// has one, it prints one line that says so, and none before another op. An app with no seat rule gets no line.
#[test]
fn the_direct_cli_warns_that_it_does_not_check_the_seat_rule() {
    let app = fixture_app();
    let data = data_dir();
    report_of(&seed(app.path(), data.path(), "test"));
    let (made, stderr) = auth_answer(data.path(), &ROOT);
    assert_eq!(made["ok"], true, "{made}");
    assert_eq!(not_checked_lines(&stderr), 1, "{stderr}");
    // A second user with a password, so that the superuser flag can come and go (root is the last superuser).
    let (made, stderr) = auth_answer(data.path(), &["create-user", "--email", "sam@example.test", "--role", "guest", "--password-stdin"]);
    assert_eq!(made["ok"], true, "{made}");
    assert_eq!(not_checked_lines(&stderr), 1, "{stderr}");
    let sam = made["result"]["user"]["id"].as_str().unwrap().to_string();
    for (args, lines) in [
        (vec!["set-superuser", "--user", &sam, "--on"], 1),
        (vec!["set-superuser", "--user", &sam, "--off"], 0),
        (vec!["set-role", "--user", &sam, "--role", "member"], 1),
        (vec!["disable", "--user", &sam], 0),
        (vec!["enable", "--user", &sam], 1),
        (vec!["token", "--user", &sam], 0),
    ] {
        let (answer, stderr) = auth_answer(data.path(), &args);
        assert_eq!(answer["ok"], true, "{args:?}: {answer}");
        assert_eq!(not_checked_lines(&stderr), lines, "{args:?}: {stderr}");
    }
    // Over the cap the direct CLI still writes: the line is the only sign.
    for name in ["bob", "cy", "dan"] {
        let email = format!("{name}@example.test");
        let (answer, stderr) = auth_answer(data.path(), &create_args(&email, "member", &[]));
        assert_eq!(answer["ok"], true, "{answer}");
        assert_eq!(not_checked_lines(&stderr), 1, "{stderr}");
    }

    let plain = fixture_app();
    let server = std::fs::read_to_string(plain.path().join(SERVER)).unwrap();
    let start = server.find("hooks.beforeSeat").unwrap();
    let end = server[start..].find("\n})\n").unwrap() + start + 4;
    std::fs::write(plain.path().join(SERVER), format!("{}{}", &server[..start], &server[end..])).unwrap();
    let plain_data = data_dir();
    report_of(&seed(plain.path(), plain_data.path(), "test"));
    let (made, stderr) = auth_answer(plain_data.path(), &ROOT);
    assert_eq!(made["ok"], true, "{made}");
    assert_eq!(not_checked_lines(&stderr), 0, "no seat rule, no line: {stderr}");
}

/// A seed run checks its users with the kind `seed`: under the cap a create passes, over it the run fails with the app's
/// message and the user is not made. The run of `over` is on the database of a run of `test`, so the database stays to
/// be read (a fresh run that fails leaves no database).
#[test]
fn a_seed_run_checks_its_users_with_the_kind_seed() {
    let app = fixture_app();
    let data = data_dir();
    report_of(&seed(app.path(), data.path(), "test"));
    let output = seed(app.path(), data.path(), "over");
    assert_eq!(output.status.code(), Some(1), "a seed of one user too many fails: {}", stderr_of(&output));
    let report: Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("no JSON report: {}", String::from_utf8_lossy(&output.stdout)));
    assert_eq!(report["status"], "error", "{report}");
    let message = report["message"].as_str().unwrap_or_default();
    assert!(message.contains("seat_refused: no free seat for seed"), "the app's message, with the kind seed: {report}");
    let emails: BTreeSet<String> =
        table(&db_of(data.path()), "users").into_iter().map(|row| row["email"].as_str().unwrap_or_default().to_string()).collect();
    let want: BTreeSet<String> = ["ann", "bob", "cy"].map(|name| format!("{name}@example.test")).into_iter().collect();
    assert_eq!(emails, want, "the users under the cap are made; dan is not");
}

/// The seat rule on a running server: R40 and R43 over the cap are `seat_refused` (402) with the app's message and write
/// nothing, under the cap they pass; a role change of server code is checked the same way; the CLI through the socket
/// prints the refusal and exits with 1; of parallel invites with one seat left exactly one passes.
#[test]
fn the_seat_rule_of_a_running_server() {
    let app = fixture_app();
    let data = data_dir();
    report_of(&seed(app.path(), data.path(), "test"));
    let (made, _) = auth_answer(data.path(), &ROOT);
    assert_eq!(made["ok"], true, "{made}");
    let root = made["result"]["user"]["id"].as_str().unwrap().to_string();
    let server = start_command(&mut serve_command(app.path(), data.path()));
    let (token, _) = auth_answer(data.path(), &["token", "--user", &root]);
    let token = token["result"]["accessToken"].as_str().unwrap().to_string();

    // ann (the seed) and root take 2 of the 3 seats.
    let (status, body) = invite(&server, &token, "eve", "member");
    assert_eq!(status, 200, "under the cap: {body}");
    let before = snapshot(data.path());
    assert_eq!(refusal(invite(&server, &token, "fay", "member")), seat_refused("invite"));
    assert_eq!(snapshot(data.path()), before, "a refused invite writes nothing");
    let (status, body) = invite(&server, &token, "gus", "guest");
    assert_eq!(status, 200, "a guest takes no seat: {body}");

    // A role change, by R43 and by server code.
    let before = snapshot(data.path());
    assert_eq!(refusal(patch(&server, &token, "gus", &json!({"role": "member"}))), seat_refused("role"));
    assert_eq!(route_role(&server, "gus", "member"), json!({"code": "seat_refused", "message": "no free seat for role"}));
    assert_eq!(snapshot(data.path()), before, "a refused role change writes nothing");
    let (status, body) = patch(&server, &token, "eve", &json!({"disabled": true}));
    assert_eq!(status, 200, "a disable takes no seat: {body}");
    assert_eq!(route_role(&server, "gus", "member"), json!({"passed": true}), "under the cap server code passes");
    assert_eq!(role_of(data.path(), "gus"), "member");

    // An enable over the cap.
    let before = snapshot(data.path());
    assert_eq!(refusal(patch(&server, &token, "eve", &json!({"disabled": false}))), seat_refused("enable"));
    assert_eq!(snapshot(data.path()), before, "a refused enable writes nothing");

    // The CLI through the socket of the running server: the refusal, exit 1, and no line of the direct path.
    let output = auth(data.path(), &create_args("hal@example.test", "member", &[]));
    let stderr = stderr_of(&output);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.lines().any(|line| line == "error: seat_refused: no free seat for invite"), "{stderr}");
    assert_eq!(not_checked_lines(&stderr), 0, "{stderr}");

    // One seat left (gus back to a guest), four invites at once: exactly one passes.
    assert_eq!(route_role(&server, "gus", "guest"), json!({"passed": true}));
    let names = ["p0", "p1", "p2", "p3"];
    let statuses: Vec<u16> = std::thread::scope(|scope| {
        let sent: Vec<_> =
            names.iter().map(|name| ferrobase_log::spawn_scoped(scope, || invite(&server, &token, name, "member").0)).collect();
        sent.into_iter().map(|handle| handle.join().unwrap()).collect()
    });
    assert_eq!(statuses.iter().filter(|status| **status == 200).count(), 1, "{statuses:?}");
    assert_eq!(statuses.iter().filter(|status| **status == 402).count(), 3, "{statuses:?}");
    assert_eq!(seated(data.path()).len(), 3, "{:?}", seated(data.path()));
}
