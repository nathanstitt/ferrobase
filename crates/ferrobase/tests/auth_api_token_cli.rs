//! `ferrobase auth api-token create|list|revoke` with the real binary (remote-cli Task 10, ruling 18, spec 2b): the
//! operator makes the first API token with no app screen, beside a server through its control socket or directly with
//! no server. The token text goes only to the answer; a test prints the status and the error, never the text.
use crate::common;

use std::{
    io::Write as _,
    os::unix::fs::MetadataExt as _,
    path::Path,
    process::{Command, Output, Stdio},
};

use common::{EXAMPLE, ferrobase, start_app};
use serde_json::{Value, json};

const PASSWORD: &str = "a long password of a cli user";

/// One day in milliseconds.
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// `ferrobase auth <args> --data <data> --public-url <url>`, with `stdin` as its standard input.
fn auth(data: &Path, args: &[&str], stdin: &str) -> Output {
    let mut command: Command = ferrobase(&["auth"]);
    command.args(args).args(["--data", data.to_str().expect("a path"), "--public-url", common::PUBLIC_URL]);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("the command");
    child.stdin.take().expect("stdin").write_all(stdin.as_bytes()).expect("the input");
    child.wait_with_output().expect("the output")
}

/// The JSON answer of `auth <args> --json`, with its exit code.
fn answer(data: &Path, args: &[&str]) -> (Option<i32>, Value) {
    let output = auth(data, &[args, &["--json"][..]].concat(), "");
    let answer = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("auth {}: no JSON answer, exit {:?}", args[0], output.status.code()));
    (output.status.code(), answer)
}

/// The result of `auth <args> --json` that succeeded. A failure prints the error only.
fn ok(data: &Path, args: &[&str]) -> Value {
    let (code, answer) = answer(data, args);
    assert_eq!((code, &answer["ok"]), (Some(0), &Value::Bool(true)), "auth {}: {}", args[0], answer["error"]);
    answer["result"].clone()
}

/// The error code of `auth <args> --json` that failed with exit code 1.
fn failed(data: &Path, args: &[&str]) -> String {
    let (code, answer) = answer(data, args);
    assert_eq!((code, &answer["ok"]), (Some(1), &Value::Bool(false)), "auth {}: the command passed", args[0]);
    answer["error"]["code"].as_str().expect("a code").to_string()
}

/// A user with a password; `superuser` gives the flag. Returns the id.
fn create(data: &Path, email: &str, superuser: bool) -> String {
    let mut args = vec!["create-user", "--email", email, "--role", "member", "--password-stdin", "--json"];
    if superuser {
        args.push("--superuser");
    }
    let output = auth(data, &args, &format!("{PASSWORD}\n"));
    assert_eq!(output.status.code(), Some(0), "create-user: {}", String::from_utf8_lossy(&output.stderr));
    let answer: Value = serde_json::from_slice(&output.stdout).expect("JSON");
    answer["result"]["user"]["id"].as_str().expect("an id").to_string()
}

/// The status of `GET /api/auth/me` with the bearer `token`.
fn me_status(url: &str, token: &str) -> u16 {
    match ureq::get(&format!("{url}/api/auth/me")).set("Authorization", &format!("Bearer {token}")).call() {
        Ok(response) => response.status(),
        Err(ureq::Error::Status(status, _)) => status,
        Err(error) => panic!("/api/auth/me: {error}"),
    }
}

/// `api-token create --user <user> --expires-in-days <days>` with one `--scope` for each of `scopes`.
fn create_args<'a>(user: &'a str, scopes: &[&'a str], days: &'a str) -> Vec<&'a str> {
    let mut args = vec!["api-token", "create", "--user", user, "--expires-in-days", days];
    for scope in scopes {
        args.extend(["--scope", scope]);
    }
    args
}

/// The token text and the id of a new token.
fn made(result: &Value) -> (String, String) {
    (result["token"].as_str().expect("the token text").to_string(), result["id"].as_str().expect("an id").to_string())
}

/// The ids of an answer of `api-token list`; each row has no secret.
fn listed(result: &Value) -> Vec<String> {
    let rows = result["tokens"].as_array().unwrap_or_else(|| panic!("a list: {result}"));
    let mut ids = Vec::new();
    for row in rows {
        let mut keys: Vec<&str> = row.as_object().map(|row| row.keys().map(String::as_str).collect()).unwrap_or_default();
        keys.sort_unstable();
        assert_eq!(keys, ["createdAt", "expiresAt", "id", "lastUsedAt", "name", "scopes"], "no secret in a row");
        ids.push(row["id"].as_str().expect("an id").to_string());
    }
    ids.sort();
    ids
}

/// A1: a token made beside a server works on `/api/auth/me`, and `auth events` has `api_token.created` with the actor
/// `cli`, the uid of the operator and no session. Without `--json` the command prints the token text alone.
#[test]
fn a_made_token_works() {
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app(Path::new(EXAMPLE), data.path());
    let id = create(data.path(), "u@example.test", false);
    let (token, token_id) = made(&ok(data.path(), &create_args("u@example.test", &["read"], "30")));
    assert_eq!(me_status(&server.url, &token), 200, "the new token");
    let events = ok(data.path(), &["events", "--event", "api_token.created"]);
    let events = events["events"].as_array().expect("events");
    assert_eq!(events.len(), 1, "one event");
    let event = &events[0];
    assert_eq!((event["user"].as_str(), event["actor"].as_str()), (Some(id.as_str()), Some("cli")));
    assert_eq!(event["apiToken"].as_str(), Some(token_id.as_str()));
    assert!(event["session"].is_null(), "the operator has no session");
    let uid = std::fs::metadata(data.path()).expect("the data directory").uid();
    assert_eq!(event["detail"]["uid"].as_u64(), Some(u64::from(uid)), "the uid of the operator");
    assert!(!event.to_string().contains(&token), "no token text in the event");
    let plain = auth(data.path(), &create_args(&id, &["read"], "1"), "");
    assert_eq!(plain.status.code(), Some(0), "plain output");
    let text = String::from_utf8(plain.stdout).expect("text");
    assert_eq!(text.lines().count(), 1, "the token text alone");
    assert_eq!(me_status(&server.url, text.trim()), 200, "the printed token");
}

/// A2: a member target with `--scope admin` is `invalid_scope` and gets no token; a superuser target gets one.
#[test]
fn admin_needs_a_superuser() {
    let data = ferrobase_testlog::private_tempdir();
    create(data.path(), "member@example.test", false);
    create(data.path(), "root@example.test", true);
    let refused = failed(data.path(), &create_args("member@example.test", &["read", "admin"], "30"));
    assert_eq!(refused, "invalid_scope");
    assert!(listed(&ok(data.path(), &["api-token", "list", "--user", "member@example.test"])).is_empty(), "no token was made");
    let result = ok(data.path(), &create_args("root@example.test", &["read", "admin"], "30"));
    assert_eq!(result["scopes"], json!(["read", "admin"]), "the superuser gets admin");
}

/// A3: the end date is required (no flag is a usage error, exit 2) and is 1 to 180 days (0 and 181 are
/// `invalid_request`); 180 passes, and the token ends 180 days after its start.
#[test]
fn the_end_date_is_required_and_bounded() {
    let data = ferrobase_testlog::private_tempdir();
    create(data.path(), "u@example.test", false);
    let missing = auth(data.path(), &["api-token", "create", "--user", "u@example.test", "--scope", "read", "--json"], "");
    assert_eq!(missing.status.code(), Some(2), "no --expires-in-days");
    for days in ["0", "181"] {
        assert_eq!(failed(data.path(), &create_args("u@example.test", &["read"], days)), "invalid_request", "{days} days");
    }
    assert!(listed(&ok(data.path(), &["api-token", "list", "--user", "u@example.test"])).is_empty(), "no token was made");
    ok(data.path(), &create_args("u@example.test", &["read"], "180"));
    let list = ok(data.path(), &["api-token", "list", "--user", "u@example.test"]);
    let row = &list["tokens"][0];
    let life = row["expiresAt"].as_i64().expect("an end") - row["createdAt"].as_i64().expect("a start");
    assert_eq!(life, 180 * DAY_MS, "180 days");
}

/// A5: `list` shows the tokens with no secret and `revoke --id` makes one 401, with no server (directly) and beside a
/// server (through the socket); `revoke --all` revokes the rest; `revoke` needs exactly one of `--id` and `--all`.
#[test]
fn list_and_revoke() {
    let data = ferrobase_testlog::private_tempdir();
    create(data.path(), "u@example.test", false);
    let list = ["api-token", "list", "--user", "u@example.test"];
    // Directly, with no server.
    let (first, first_id) = made(&ok(data.path(), &create_args("u@example.test", &["read"], "30")));
    let (second, second_id) = made(&ok(data.path(), &create_args("u@example.test", &["read", "write"], "30")));
    let mut both = vec![first_id.clone(), second_id.clone()];
    both.sort();
    assert_eq!(listed(&ok(data.path(), &list)), both, "directly");
    assert_eq!(ok(data.path(), &["api-token", "revoke", "--user", "u@example.test", "--id", &first_id]), json!({"revoked": 1}));
    assert_eq!(listed(&ok(data.path(), &list)), std::slice::from_ref(&second_id), "after the direct revoke");
    // Through the socket of a running server.
    let server = start_app(Path::new(EXAMPLE), data.path());
    assert_eq!(me_status(&server.url, &first), 401, "the directly revoked token");
    assert_eq!(me_status(&server.url, &second), 200, "the twin");
    let (third, third_id) = made(&ok(data.path(), &create_args("u@example.test", &["read"], "30")));
    let mut live = vec![second_id.clone(), third_id.clone()];
    live.sort();
    assert_eq!(listed(&ok(data.path(), &list)), live, "through the socket");
    assert_eq!(ok(data.path(), &["api-token", "revoke", "--user", "u@example.test", "--id", &second_id]), json!({"revoked": 1}));
    assert_eq!(me_status(&server.url, &second), 401, "revoked through the socket");
    assert_eq!(me_status(&server.url, &third), 200, "the twin");
    assert_eq!(ok(data.path(), &["api-token", "revoke", "--user", "u@example.test", "--all"]), json!({"revoked": 1}));
    assert_eq!(me_status(&server.url, &third), 401, "revoked by --all");
    assert!(listed(&ok(data.path(), &list)).is_empty(), "no token is left");
    for args in [
        &["api-token", "revoke", "--user", "u@example.test", "--json"][..],
        &["api-token", "revoke", "--user", "u@example.test", "--id", &third_id, "--all", "--json"][..],
    ] {
        assert_eq!(auth(data.path(), args, "").status.code(), Some(2), "{args:?}");
    }
}
