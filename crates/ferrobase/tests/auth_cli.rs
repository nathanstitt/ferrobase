//! `ferrobase auth` with the real binary (spec 26): with no server it takes the lock and works directly; beside a
//! server it goes through the control socket; with the lock held and no socket it writes nothing.
use crate::common;

use std::{
    io::Write as _,
    path::Path,
    process::{Command, Output, Stdio},
};

use common::{EXAMPLE, example_copy, exit_output, ferrobase, start_app};
use serde_json::{Value, json};

/// The public URL of the direct path: the one of the test servers.
const PUBLIC_URL: &str = common::PUBLIC_URL;

/// `ferrobase auth <args> --data <data> --public-url <url>`, with `stdin` as its standard input.
fn auth(data: &Path, args: &[&str], stdin: &str) -> Output {
    let mut command: Command = ferrobase(&["auth"]);
    command.args(args).args(["--data", data.to_str().expect("a path"), "--public-url", PUBLIC_URL]);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("the command");
    child.stdin.take().expect("stdin").write_all(stdin.as_bytes()).expect("the input");
    child.wait_with_output().expect("the output")
}

/// The JSON line of a command with `--json`.
fn json_of(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "not one JSON line: stdout {:?} stderr {:?}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

/// The result of a command with `--json` that succeeded.
fn ok(output: &Output) -> Value {
    assert_eq!(output.status.code(), Some(0), "stderr {:?}", String::from_utf8_lossy(&output.stderr));
    let answer = json_of(output);
    assert_eq!(answer["ok"], true, "{answer}");
    answer["result"].clone()
}

/// The error code of a command with `--json` that failed: exit code 1 and the JSON of the socket.
fn failed(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(1), "stderr {:?}", String::from_utf8_lossy(&output.stderr));
    let answer = json_of(output);
    assert_eq!(answer["ok"], false, "{answer}");
    answer["error"]["code"].as_str().expect("a code").to_string()
}

const PASSWORD: &str = "a long password of a cli user";

fn create(data: &Path, email: &str, role: &str) -> Value {
    ok(&auth(data, &["create-user", "--email", email, "--role", role, "--password-stdin", "--json"], &format!("{PASSWORD}\n")))
}

/// A read-only connection to the database of `data`.
fn read_db(data: &Path) -> rusqlite::Connection {
    ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("the database")
}

/// Writes a link of `user` to the `github` provider `provider`, with the subject `subject`. The test cannot run a
/// provider flow against the binary, so it writes the row as a provider sign-in would.
fn link_github(data: &Path, user: &str, provider: &str, subject: &str) {
    let conn = ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
        .expect("the database");
    conn.execute(
        "INSERT INTO _oauth_identities (issuer, subject, provider, user, created_at) VALUES ('https://github.com', ?1, ?2, ?3, 1)",
        [subject, provider, user],
    )
    .expect("the link");
}

/// The bytes of each file of the database directory.
fn database_bytes(data: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(data.join("db"))
        .expect("the database directory")
        .map(|entry| {
            let entry = entry.expect("an entry");
            (entry.file_name().to_string_lossy().into_owned(), std::fs::read(entry.path()).expect("the file"))
        })
        .collect();
    files.sort();
    files
}

/// `POST` of `body` as JSON; the status and the body.
fn post(url: &str, body: &Value) -> (u16, Value) {
    let answer = ureq::post(url).set("Content-Type", "application/json").send_string(&body.to_string());
    let response = match answer {
        Ok(response) => response,
        Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("{url}: {error}"),
    };
    let status = response.status();
    (status, serde_json::from_str(&response.into_string().expect("a body")).expect("JSON"))
}

/// `GET` with a bearer; the status and the body.
fn get_with(url: &str, token: &str) -> (u16, Value) {
    let response = match ureq::get(url).set("Authorization", &format!("Bearer {token}")).call() {
        Ok(response) => response,
        Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("{url}: {error}"),
    };
    let status = response.status();
    (status, serde_json::from_str(&response.into_string().expect("a body")).expect("JSON"))
}

/// The id of a new app password (R54) of the session `access`. The body of the answer holds the text: no message
/// gives it.
fn new_app_password(url: &str, access: &str, name: &str) -> String {
    let answer = ureq::post(&format!("{url}/api/auth/app-passwords"))
        .set("Content-Type", "application/json")
        .set("Authorization", &format!("Bearer {access}"))
        .send_string(&json!({"name": name}).to_string());
    let response = match answer {
        Ok(response) => response,
        Err(ureq::Error::Status(status, _)) => panic!("R54 answers {status}"),
        Err(error) => panic!("R54: {error}"),
    };
    let body: Value = serde_json::from_str(&response.into_string().expect("a body")).expect("JSON");
    body["id"].as_str().unwrap_or_else(|| panic!("the answer of R54 has no id")).to_string()
}

/// The ids of the rows of an answer of `app-password list`.
fn listed_ids(result: &Value) -> Vec<String> {
    let rows = result["appPasswords"].as_array().unwrap_or_else(|| panic!("a list: {result}"));
    rows.iter().filter_map(|row| row["id"].as_str().map(ToString::to_string)).collect()
}

/// The count of the app password secrets of the database of `data` that have a time of revoke.
fn revoked_secrets(data: &Path) -> i64 {
    read_db(data)
        .query_row("SELECT count(*) FROM _api_tokens WHERE kind = 'app_password' AND revoked_at > 0", [], |row| row.get(0))
        .expect("a count")
}

/// R7 (plan dav-1a, Task 3, ruling 13): `auth app-password list` beside a server and with no server gives the rows of
/// the user, oldest first, with no secret; `revoke --id` and `revoke --all` give `{"revoked": n}` and revoke the
/// secrets; `revoke` with neither flag, or with both, exits 2.
#[test]
fn app_password_cli_lists_and_revokes() {
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app(Path::new(EXAMPLE), data.path());
    create(data.path(), "alice@example.test", "member");
    let (status, body) = post(&format!("{}/api/auth/sign-in", server.url), &json!({"name": "alice@example.test", "password": PASSWORD}));
    assert_eq!(status, 200, "{body}");
    let access = body["accessToken"].as_str().expect("accessToken").to_string();
    let first = new_app_password(&server.url, &access, "a phone");
    let second = new_app_password(&server.url, &access, "a laptop");
    let list = ["app-password", "list", "--user", "alice@example.test", "--json"];
    let beside = auth(data.path(), &list, "");
    assert!(!String::from_utf8_lossy(&beside.stdout).contains("hash"), "no secret in the list");
    // Two creates can have the same millisecond: the order is the test of R3, here the set of ids.
    let mut ids = listed_ids(&ok(&beside));
    ids.sort();
    let mut made = vec![first.clone(), second.clone()];
    made.sort();
    assert_eq!(ids, made, "beside a server");
    let one = ok(&auth(data.path(), &["app-password", "revoke", "--user", "alice@example.test", "--id", &first, "--json"], ""));
    assert_eq!(one, json!({"revoked": 1}));
    drop(server);
    assert_eq!(listed_ids(&ok(&auth(data.path(), &list, ""))), std::slice::from_ref(&second), "with no server");
    let each = ok(&auth(data.path(), &["app-password", "revoke", "--user", "alice@example.test", "--all", "--json"], ""));
    assert_eq!(each, json!({"revoked": 1}));
    assert!(listed_ids(&ok(&auth(data.path(), &list, ""))).is_empty(), "no row is left");
    assert_eq!(revoked_secrets(data.path()), 2, "each secret has the time of its revoke");
    for args in [
        &["app-password", "revoke", "--user", "alice@example.test", "--json"][..],
        &["app-password", "revoke", "--user", "alice@example.test", "--id", &second, "--all", "--json"][..],
    ] {
        assert_eq!(auth(data.path(), args, "").status.code(), Some(2), "{args:?}");
    }
}

/// With no server, a write has the cap of the configuration (`writes.maxChangeBytes`), not the default: the disable of
/// a user with a 1 MiB name is over a cap of 1 MiB.
#[test]
fn the_direct_path_takes_the_configured_change_cap() {
    let data = ferrobase_testlog::private_tempdir();
    create(data.path(), "alice@example.test", "member");
    {
        // Raw SQL: no CLI command makes a user of this size.
        let conn =
            ferrobase_data::connection::open_with_flags(data.path().join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
                .expect("the database");
        conn.execute("UPDATE users SET name = ?1", ["x".repeat(1024 * 1024)]).expect("the name");
    }
    let mut command = ferrobase(&["auth", "disable", "--user", "alice@example.test", "--json"]);
    command.args(["--data", data.path().to_str().expect("a path"), "--public-url", PUBLIC_URL]);
    let output = command.env("FERROBASE_WRITES_MAX_CHANGE_BYTES", "1048576").output().expect("the command");
    assert_eq!(failed(&output), "write_too_large");
    let disabled: bool = read_db(data.path()).query_row("SELECT disabled FROM users", [], |row| row.get(0)).expect("alice");
    assert!(!disabled, "nothing of the write is stored");
}

/// Spec 26.1 and spec 28 `cli_without_server`: `create-user`, `disable` and `settings set` with no server. The rows
/// have `_seq` and a tombstone as a system write gives; the events have the actor `cli`; a server that starts then
/// serves the result. `delete-user` needs the server (plan offboard, F7): with none it is `offboard_unavailable`, and
/// the user stays.
#[test]
fn cli_without_server() {
    let data = ferrobase_testlog::private_tempdir();
    let alice = create(data.path(), "alice@example.test", "member");
    let carol = create(data.path(), "carol@example.test", "member");
    let bob = create(data.path(), "bob@example.test", "member");
    let alice_id = alice["user"]["id"].as_str().expect("id").to_string();
    let bob_id = bob["user"]["id"].as_str().expect("id").to_string();
    assert_eq!(carol["created"], true);
    ok(&auth(data.path(), &["disable", "--user", "alice@example.test", "--json"], ""));
    assert_eq!(failed(&auth(data.path(), &["delete-user", "--user", &bob_id, "--json"], "")), "offboard_unavailable");
    // `--app` gives the settings of the app's package.json on the direct path.
    let app = example_copy();
    ok(&auth(data.path(), &["settings", "set", "requireMfa", "true", "--json", "--app", app.path().to_str().expect("a path")], ""));
    {
        let db = read_db(data.path());
        let (seq, disabled): (i64, bool) = db
            .query_row("SELECT _seq, disabled FROM users WHERE id = ?1", [&alice_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("alice");
        assert!(seq > 0, "the system write gave the row a _seq");
        assert!(disabled);
        // The refused delete changed nothing.
        let kept: (bool, bool, Option<String>) = db
            .query_row("SELECT deleted, disabled, email FROM users WHERE id = ?1", [&bob_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .expect("bob stays");
        assert_eq!(kept, (false, false, Some("bob@example.test".to_string())), "bob is live");
        let actors: Vec<(String, Option<String>)> = db
            .prepare("SELECT event, actor FROM _auth_events ORDER BY id")
            .expect("events")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("events")
            .collect::<rusqlite::Result<_>>()
            .expect("events");
        for name in ["password.set", "user.disabled", "mfa.required_changed"] {
            let rows: Vec<_> = actors.iter().filter(|(event, _)| event == name).collect();
            assert!(!rows.is_empty(), "{name}: {actors:?}");
            assert!(rows.iter().all(|(_, actor)| actor.as_deref() == Some("cli")), "{name}: {actors:?}");
        }
        assert!(actors.iter().all(|(event, _)| event != "user.deleted"), "no delete: {actors:?}");
    }
    let server = start_app(app.path(), data.path());
    assert!(data.path().join("control.sock").exists(), "the server made the control socket");
    // The positive control: beside the server, the same delete runs.
    ok(&auth(data.path(), &["delete-user", "--user", &bob_id, "--json"], ""));
    let deleted: bool =
        read_db(data.path()).query_row("SELECT deleted FROM users WHERE id = ?1", [&bob_id], |row| row.get(0)).expect("bob");
    assert!(deleted, "the delete is the state deleted");
    let (status, body) = post(&format!("{}/api/auth/sign-in", server.url), &json!({"name": "carol@example.test", "password": PASSWORD}));
    assert_eq!(status, 200, "{body}");
    // The org setting of the CLI: carol has no enrolment, so she must enrol (spec 19.1, rule 2).
    assert_eq!(body["pending"]["purpose"], "mfa_enrol", "{body}");
    let (status, body) = post(&format!("{}/api/auth/sign-in", server.url), &json!({"name": "alice@example.test", "password": PASSWORD}));
    assert_eq!((status, body["error"]["code"].as_str()), (403, Some("user_disabled")));
}

/// Spec 26.3 `cli_settings` (plan Task 25), both paths: `auth settings set` and `settings get` with no server, then
/// beside a server through the control socket; each change has effect at the next sign-in and writes the event
/// `mfa.required_changed` with the actor `cli`.
#[test]
fn cli_settings() {
    let data = ferrobase_testlog::private_tempdir();
    create(data.path(), "alice@example.test", "member");
    assert_eq!(ok(&auth(data.path(), &["settings", "get", "--json"], "")), json!({"requireMfa": false}));
    assert_eq!(
        ok(&auth(data.path(), &["settings", "set", "requireMfa", "true", "--json"], "")),
        json!({"key": "requireMfa", "value": true})
    );
    assert_eq!(ok(&auth(data.path(), &["settings", "get", "--json"], "")), json!({"requireMfa": true}), "the direct path");
    assert_eq!(failed(&auth(data.path(), &["settings", "set", "requireMfa", "yes", "--json"], "")), "invalid_request");
    let server = start_app(Path::new(EXAMPLE), data.path());
    let sign_in = || post(&format!("{}/api/auth/sign-in", server.url), &json!({"name": "alice@example.test", "password": PASSWORD}));
    let (status, body) = sign_in();
    assert_eq!((status, &body["pending"]["purpose"]), (200, &json!("mfa_enrol")), "{body}");
    assert_eq!(ok(&auth(data.path(), &["settings", "get", "--json"], "")), json!({"requireMfa": true}), "through the socket");
    assert_eq!(
        ok(&auth(data.path(), &["settings", "set", "requireMfa", "false", "--json"], "")),
        json!({"key": "requireMfa", "value": false})
    );
    assert_eq!(ok(&auth(data.path(), &["settings", "get", "--json"], "")), json!({"requireMfa": false}));
    let (status, body) = sign_in();
    assert_eq!(status, 200, "{body}");
    assert!(body["accessToken"].is_string(), "a session once the setting is off: {body}");
    let events = ok(&auth(data.path(), &["events", "--event", "mfa.required_changed", "--json"], ""));
    let rows = events["events"].as_array().expect("events");
    assert_eq!(rows.len(), 2, "{events}");
    assert!(rows.iter().all(|row| row["actor"] == "cli"), "{events}");
}

/// Spec 26.1 and spec 28 `cli_lock_held_no_socket`: a process holds the lock and has no socket; the command exits 1
/// with `server_unreachable`, and the database file is unchanged.
#[test]
fn cli_lock_held_no_socket() {
    let data = ferrobase_testlog::private_tempdir();
    create(data.path(), "alice@example.test", "member");
    let before = database_bytes(data.path());
    assert!(!before.is_empty());
    let lock = std::fs::OpenOptions::new().write(true).open(data.path().join("lock")).expect("the lock file");
    lock.try_lock().expect("the lock");
    let output = auth(data.path(), &["disable", "--user", "alice@example.test", "--json"], "");
    assert_eq!(failed(&output), "server_unreachable");
    assert_eq!(database_bytes(data.path()), before, "the database is unchanged");
    // The positive control: with the lock free, the same command works.
    drop(lock);
    ok(&auth(data.path(), &["disable", "--user", "alice@example.test", "--json"], ""));
}

/// A data directory whose restore was cut in its switch has no database to trust: an auth command with no server must
/// stop at the database open, name the set of the marker, and make no `db/`.
#[test]
fn cli_refuses_a_data_directory_with_a_cut_restore() {
    use ferrobase_data::restore_marker::{CutRestore, RESTORE_MARKER};
    let data = ferrobase_testlog::private_tempdir();
    let set = "20251214T030000Z-manual-00000000";
    std::fs::create_dir_all(data.path().join("restore")).expect("the restore directory");
    std::fs::write(data.path().join(RESTORE_MARKER), CutRestore::render(set, true, false)).expect("the marker");
    let output = auth(
        data.path(),
        &["create-user", "--email", "alice@example.test", "--role", "member", "--password-stdin", "--json"],
        &format!("{PASSWORD}\n"),
    );
    assert_ne!(output.status.code(), Some(0), "the command must fail");
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(text.contains(set) && text.contains("--replace"), "{text}");
    assert!(!data.path().join("db").exists(), "the refused command made the database directory");
}

/// The bytes of the database file and of its WAL (an empty WAL and none are the same state: a read-only open leaves an
/// empty one).
fn database_and_wal(data: &Path) -> (Vec<u8>, Option<Vec<u8>>) {
    let wal = std::fs::read(data.join("db/data.sqlite-wal")).ok().filter(|bytes| !bytes.is_empty());
    (std::fs::read(data.join("db/data.sqlite")).expect("the database"), wal)
}

/// A data directory that an older Ferrobase made (its built-in package was named `core`): an auth command with no server
/// stops with `ledger_old_builtin_name` before the database opens, and no byte of the database changes.
#[test]
fn cli_refuses_an_old_data_directory_and_changes_nothing() {
    let data = ferrobase_testlog::private_tempdir();
    create(data.path(), "alice@example.test", "member");
    let conn = ferrobase_data::connection::open_with_flags(data.path().join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
        .expect("the database");
    conn.execute("UPDATE _migrations SET package = 'core' WHERE package = 'ferrobase'", []).expect("the old ledger");
    drop(conn);
    let before = database_and_wal(data.path());
    let output = auth(data.path(), &["disable", "--user", "alice@example.test", "--json"], "");
    assert_ne!(output.status.code(), Some(0), "the command must fail");
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(text.contains("ledger_old_builtin_name"), "{text}");
    assert!(database_and_wal(data.path()) == before, "the refused command changed the database");
}

/// Spec 26.3 (N7): `create-user` with the same values is success; other values are an error with no change.
#[test]
fn cli_create_user_is_idempotent() {
    let data = ferrobase_testlog::private_tempdir();
    let first = create(data.path(), "alice@example.test", "member");
    assert_eq!(first["created"], true);
    let again = create(data.path(), "Alice@Example.TEST", "member");
    assert_eq!(again["created"], false);
    assert_eq!(again["user"]["id"], first["user"]["id"]);
    // The only role of the default settings is `member`, so the other values are another name.
    let other = auth(
        data.path(),
        &["create-user", "--email", "alice@example.test", "--role", "member", "--name", "Another", "--password-stdin", "--json"],
        PASSWORD,
    );
    assert_eq!(failed(&other), "conflict");
    let role: String = read_db(data.path()).query_row("SELECT role FROM users", [], |row| row.get(0)).expect("the role");
    assert_eq!(role, "member", "no change");
}

/// Spec 26.3 and plan Task 21 `cli_create_user_invite`: `create-user --invite` makes a user with no password and prints
/// an invite token, on both paths. With no server the command works directly; beside a server it goes through the
/// socket, and the token works on R19 and R20 of that server. Again for a user who has not accepted: a new token.
#[test]
fn cli_create_user_invite() {
    let data = ferrobase_testlog::private_tempdir();
    let invite = |email: &str, json: bool| {
        let mut args = vec!["create-user", "--email", email, "--role", "member", "--invite"];
        if json {
            args.push("--json");
        }
        auth(data.path(), &args, "")
    };
    // No server: the direct path.
    let direct = ok(&invite("direct@example.test", true));
    assert_eq!(direct["created"], true);
    let first = direct["invite"]["token"].as_str().expect("a token").to_string();
    assert!(first.starts_with("fb_invite_"), "{direct}");
    let password: Option<String> =
        read_db(data.path()).query_row("SELECT password FROM _credentials", [], |row| row.get(0)).expect("the credentials");
    assert_eq!(password, None, "an invited user has no password");
    // Without --json the command prints the token on its own line.
    let plain = invite("direct@example.test", false);
    assert_eq!(plain.status.code(), Some(0), "{}", String::from_utf8_lossy(&plain.stderr));
    let text = String::from_utf8(plain.stdout).expect("text");
    let second = text.lines().find_map(|line| line.strip_prefix("invite token: ")).expect("the token line").to_string();
    assert_ne!(first, second, "a new token for a user who has not accepted");
    // Beside a server: through the socket.
    let server = start_app(Path::new(EXAMPLE), data.path());
    let beside = ok(&invite("beside@example.test", true));
    let token = beside["invite"]["token"].as_str().expect("a token").to_string();
    let (status, view) = post(&format!("{}/api/auth/invite/inspect", server.url), &json!({"token": token}));
    assert_eq!(status, 200, "{view}");
    assert_eq!(view["email"], "beside@example.test");
    let (status, old) = post(&format!("{}/api/auth/invite/inspect", server.url), &json!({"token": first}));
    assert_eq!((status, old["error"]["code"].clone()), (400, json!("invalid_token")), "the replaced token: {old}");
    let accept = json!({"token": second, "name": "Direct", "password": PASSWORD});
    let (status, session) = post(&format!("{}/api/auth/invite/accept", server.url), &accept);
    assert_eq!(status, 200, "{session}");
    assert_eq!(session["user"]["email"], "direct@example.test");
}

/// Spec 16.2 and plan Task 21 `setup_token_on_stderr`: while no superuser exists, `serve` writes the setup token to
/// stderr on its own line, and on no line of the log output, also with the most verbose log filter. The token makes the
/// first superuser through R21.
#[test]
fn setup_token_on_stderr() {
    let data = ferrobase_testlog::private_tempdir();
    let mut child = common::serve_command(Path::new(EXAMPLE), data.path())
        .env("RUST_LOG", "trace")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("serve");
    let stderr = child.stderr.take().expect("stderr");
    let lines = ferrobase_log::spawn_thread(move || {
        std::io::BufRead::lines(std::io::BufReader::new(stderr)).map_while(Result::ok).collect::<Vec<_>>()
    });
    let mut ready = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(child.stdout.take().expect("stdout")), &mut ready).expect("a line");
    assert!(ready.contains("\"ready\""), "{ready}");
    // Only `ferrobase test-server` gives the token on stdout (plan test-e2e, ruling 5).
    assert!(!ready.contains("setupToken"), "serve has no setup token in its ready line: {ready}");
    // The line is written before the ready line: it is in the pipe now. The server stops, and stderr ends.
    let stopped = Command::new("/bin/kill").args(["-TERM", &child.id().to_string()]).status().expect("kill");
    assert!(stopped.success());
    let exit = child.wait().expect("the exit");
    let lines = lines.join().expect("the stderr lines");
    assert!(exit.success(), "{exit:?}: {lines:?}");
    assert!(!lines.is_empty());
    let prefix = ferrobase_auth::setup::SETUP_LINE_PREFIX;
    let setup: Vec<&String> = lines.iter().filter(|line| line.starts_with(prefix)).collect();
    assert_eq!(setup.len(), 1, "one setup line: {lines:?}");
    let token = setup[0].strip_prefix(prefix).expect("the prefix").to_string();
    assert!(token.starts_with("fb_setup_"), "{token}");
    let with_token = lines.iter().filter(|line| line.contains(&token["fb_setup_".len()..])).count();
    assert_eq!(with_token, 1, "the token is on the setup line only, never in the log output");
    assert!(lines.iter().any(|line| line.contains("TRACE") || line.contains("DEBUG")), "the log output was verbose");
    // The token is the server's: a new start of the same data makes the first superuser with a new token, and the old
    // one is refused there.
    let mut again =
        common::serve_command(Path::new(EXAMPLE), data.path()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("serve");
    let stderr = again.stderr.take().expect("stderr");
    let mut stderr = std::io::BufReader::new(stderr);
    let mut line = String::new();
    let new = loop {
        line.clear();
        assert!(std::io::BufRead::read_line(&mut stderr, &mut line).expect("a line") > 0, "no setup line");
        if let Some(rest) = line.trim_end().strip_prefix(prefix) {
            break rest.to_string();
        }
    };
    assert_ne!(new, token, "a new token at each start");
    // The rest of stderr is read on its own thread, so that the server never waits for a full pipe.
    ferrobase_log::spawn_thread(move || std::io::copy(&mut stderr, &mut std::io::sink()));
    let mut ready = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(again.stdout.take().expect("stdout")), &mut ready).expect("a line");
    let url = serde_json::from_str::<Value>(&ready).expect("the ready line")["url"].as_str().expect("url").to_string();
    let body = |token: &str| json!({"token": token, "id": ferrobase_sync::test_support::test_id("owner"), "email": "owner@example.test", "name": "Owner", "password": PASSWORD});
    let (status, old) = post(&format!("{url}/api/auth/setup"), &body(&token));
    assert_eq!((status, old["error"]["code"].clone()), (400, json!("invalid_token")), "{old}");
    let (status, session) = post(&format!("{url}/api/auth/setup"), &body(&new));
    assert_eq!(status, 200, "{session}");
    assert_eq!(session["user"]["superuser"], true);
    let _ = again.kill();
    let _ = again.wait();
}

/// Spec 26.3: a secret comes from stdin, never from an argument: `--password x` is a usage error.
#[test]
fn cli_password_from_stdin_only() {
    let data = ferrobase_testlog::private_tempdir();
    let output = auth(data.path(), &["create-user", "--email", "a@example.test", "--role", "member", "--password", PASSWORD], "");
    assert_eq!(output.status.code(), Some(2), "a usage error: {}", String::from_utf8_lossy(&output.stderr));
    assert!(!data.path().join("db").exists(), "nothing was written");
    let data_arg = data.path().to_str().expect("a path");
    let output = exit_output(&mut ferrobase(&["auth", "set-password", "--data", data_arg, "--user", "a@example.test", PASSWORD]));
    assert_eq!(output.status.code(), Some(2), "a password as an argument");
    // The positive control: the same command with the password on stdin works.
    create(data.path(), "a@example.test", "member");
    let output =
        auth(data.path(), &["set-password", "--user", "a@example.test", "--password-stdin", "--json"], "another long password here\n");
    assert_eq!(ok(&output)["sessionsEnded"], 0);
}

/// Spec 26.3: `--password-hash-stdin` takes an Argon2id PHC text; the user signs in with its password.
#[tokio::test(flavor = "multi_thread")]
async fn cli_password_hash_stdin() {
    let data = ferrobase_testlog::private_tempdir();
    let layers = ferrobase_config::Layers {
        flags: vec![("http.publicUrl".into(), PUBLIC_URL.into())],
        flag_names: ferrobase_auth::settings::AuthSettings::flag_names(),
        ..Default::default()
    };
    let settings = ferrobase_auth::settings::AuthSettings::load(&layers, &ferrobase_auth::settings::AuthSettings::test_registry())
        .expect("the settings");
    let hasher = ferrobase_auth::password::Hasher::new(&settings).expect("a hasher");
    let phc = hasher.hash(PASSWORD).await.expect("a hash");
    let created = ok(&auth(
        data.path(),
        &["create-user", "--email", "imported@example.test", "--role", "member", "--password-hash-stdin", "--json"],
        &format!("{phc}\n"),
    ));
    assert_eq!(created["created"], true);
    let refused = auth(
        data.path(),
        &["create-user", "--email", "bcrypt@example.test", "--role", "member", "--password-hash-stdin", "--json"],
        "$2b$12$R9h/cIPz0gi.URNNX3kh2OPST9/PgBkqquzi.Ss7KIUgO2t0jWMUW\n",
    );
    assert_eq!(failed(&refused), "invalid_request");
    let server = start_app(Path::new(EXAMPLE), data.path());
    let (status, body) = post(&format!("{}/api/auth/sign-in", server.url), &json!({"name": "imported@example.test", "password": PASSWORD}));
    assert_eq!(status, 200, "{body}");
}

/// Spec 26.3 and plan Task 32 `cli_provider`, both paths: `provider set` with `--client-secret-stdin` and with
/// `--client-secret-file`, `provider list`, `provider remove`. No output holds the secret, and `--client-secret x` is a
/// usage error that writes nothing.
#[test]
fn cli_provider() {
    let data = ferrobase_testlog::private_tempdir();
    let data_arg = data.path().to_str().expect("a path").to_string();
    let output = exit_output(&mut ferrobase(&[
        "auth",
        "provider",
        "set",
        "gh",
        "--data",
        &data_arg,
        "--kind",
        "github",
        "--client-id",
        "c1",
        "--client-secret",
        "MARKarg",
    ]));
    assert_eq!(output.status.code(), Some(2), "a secret as an argument: {}", String::from_utf8_lossy(&output.stderr));
    assert!(!data.path().join("db").exists(), "nothing was written");
    let secret_file = tempfile::NamedTempFile::new().expect("a file");
    std::fs::write(secret_file.path(), "MARKfile-secret\n").expect("the secret file");
    let file_arg = secret_file.path().to_str().expect("a path").to_string();
    let check = |data: &Path, path: &str| {
        let set = ok(&auth(
            data,
            &["provider", "set", "gh", "--kind", "github", "--client-id", "c1", "--name", "GitHub", "--client-secret-stdin", "--json"],
            "MARKstdin-secret\n",
        ));
        assert_eq!(
            (set["id"].as_str(), set["kind"].as_str(), set["name"].as_str()),
            (Some("gh"), Some("github"), Some("GitHub")),
            "{path}"
        );
        let set = ok(&auth(
            data,
            &["provider", "set", "gh2", "--kind", "github", "--client-id", "c2", "--client-secret-file", &file_arg, "--json"],
            "",
        ));
        assert_eq!(set["clientId"], "c2", "{path}");
        // Review 32, item 1: `--disabled` and `--enabled`; a set with neither keeps the stored state.
        let secret = ["--client-secret-file", file_arg.as_str(), "--json"];
        let with = |more: &[&str]| -> Vec<String> {
            ["provider", "set", "gh2", "--kind", "github", "--client-id", "c2"]
                .iter()
                .chain(more)
                .chain(&secret)
                .map(ToString::to_string)
                .collect()
        };
        let run = |args: Vec<String>| ok(&auth(data, &args.iter().map(String::as_str).collect::<Vec<_>>(), ""));
        assert_eq!(run(with(&["--disabled"]))["enabled"], false, "{path}");
        assert_eq!(run(with(&[]))["enabled"], false, "{path}: a new secret keeps it off");
        assert_eq!(run(with(&["--enabled"]))["enabled"], true, "{path}");
        // Review 34, item 2: gh2 becomes the only sign-in method of an invited user (no password).
        let email = format!("linked-{}@example.test", path.replace(' ', "-"));
        let invited = ok(&auth(data, &["create-user", "--email", &email, "--role", "member", "--invite", "--json"], ""));
        link_github(data, invited["user"]["id"].as_str().expect("an id"), "gh2", &email);
        // Review 33, item 1: a disable that ends an only method needs `provider set --force`.
        let refused = |args: Vec<String>| failed(&auth(data, &args.iter().map(String::as_str).collect::<Vec<_>>(), ""));
        assert_eq!(refused(with(&["--disabled"])), "last_sign_in_method", "{path}");
        assert_eq!(run(with(&["--disabled", "--force"]))["enabled"], false, "{path}");
        assert_eq!(run(with(&["--enabled"]))["enabled"], true, "{path}");
        let listed = ok(&auth(data, &["provider", "list", "--json"], ""));
        let ids: Vec<&str> = listed["providers"].as_array().expect("providers").iter().map(|p| p["id"].as_str().expect("id")).collect();
        assert_eq!(ids, ["gh", "gh2"], "{path}");
        assert!(!listed.to_string().contains("MARK"), "{path}: {listed}");
        assert_eq!(ok(&auth(data, &["provider", "remove", "gh", "--json"], "")), json!({}), "{path}");
        assert_eq!(failed(&auth(data, &["provider", "remove", "gh", "--json"], "")), "not_found", "{path}");
        // gh2 is the only sign-in method of the invited user: a remove needs `--force` (the ruling after Task 32).
        assert_eq!(failed(&auth(data, &["provider", "remove", "gh2", "--json"], "")), "last_sign_in_method", "{path}");
        assert_eq!(ok(&auth(data, &["provider", "remove", "gh2", "--force", "--json"], "")), json!({}), "{path}");
        let empty = ok(&auth(data, &["provider", "list", "--json"], ""));
        assert_eq!(empty["providers"], json!([]), "{path}");
    };
    check(data.path(), "the direct path");
    let bytes: Vec<u8> = database_bytes(data.path()).into_iter().flat_map(|(_, bytes)| bytes).collect();
    assert!(!bytes.windows(4).any(|window| window == b"MARK"), "a secret in the database file");
    let server = start_app(Path::new(EXAMPLE), data.path());
    check(data.path(), "the control socket");
    drop(server);
}

/// Spec 26.3 and plan Task 11 `cli_token_beside_server`: `auth token --user` beside a running `serve` goes through the
/// socket and gives a token that `GET /api/auth/me` accepts.
#[test]
fn cli_token_beside_server() {
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app(Path::new(EXAMPLE), data.path());
    let created = create(data.path(), "alice@example.test", "member");
    let id = created["user"]["id"].as_str().expect("id").to_string();
    let token = ok(&auth(data.path(), &["token", "--user", "alice@example.test", "--json"], ""));
    let (status, me) = get_with(&format!("{}/api/auth/me", server.url), token["accessToken"].as_str().expect("accessToken"));
    assert_eq!(status, 200, "{me}");
    assert_eq!(me["user"]["id"], id.as_str());
    assert_eq!(me["session"]["kind"], "user");
    // Without --json the command prints the access token alone.
    let plain = auth(data.path(), &["token", "--user", &id], "");
    assert_eq!(plain.status.code(), Some(0));
    let text = String::from_utf8(plain.stdout).expect("text");
    let (status, _) = get_with(&format!("http://127.0.0.1:{}/api/auth/me", server.port()), text.trim());
    assert_eq!(status, 200);
}

/// Plan offboard, D4 and rulings C1, C2, C5: `delete-user` beside a server takes `--transfer-to` (an email, which the
/// op resolves), `--options` and `--dry-run`, and prints the counts. A dry run changes nothing; an unknown target is
/// `transfer_target_invalid`; `--options` that are no JSON object are refused.
#[test]
fn the_socket_op_and_the_cli_take_transfer_to() {
    let data = ferrobase_testlog::private_tempdir();
    let _server = start_app(Path::new(EXAMPLE), data.path());
    let leaver = create(data.path(), "leaver@example.test", "member")["user"]["id"].as_str().expect("id").to_string();
    create(data.path(), "heir@example.test", "member");
    let deleted = |id: &str| -> bool {
        read_db(data.path()).query_row("SELECT deleted FROM users WHERE id = ?1", [id], |row| row.get(0)).expect("a user")
    };
    let base = ["delete-user", "--user", "leaver@example.test", "--transfer-to", "heir@example.test", "--json"];
    let dry = ok(&auth(data.path(), &[&base[..], &["--dry-run", "--options", r#"{"keep":true}"#]].concat(), ""));
    assert_eq!(dry, json!({"reassigned": {}, "packages": {}, "dryRun": true}));
    assert!(!deleted(&leaver), "the dry run changed nothing");
    let unknown = ["delete-user", "--user", "leaver@example.test", "--transfer-to", "nobody@example.test", "--json"];
    assert_eq!(failed(&auth(data.path(), &unknown, "")), "transfer_target_invalid");
    assert_eq!(failed(&auth(data.path(), &[&base[..], &["--options", "[1]"]].concat(), "")), "invalid_request");
    assert!(!deleted(&leaver));
    assert_eq!(ok(&auth(data.path(), &base, "")), json!({"reassigned": {}, "packages": {}, "dryRun": false}));
    assert!(deleted(&leaver));
    let events = ok(&auth(data.path(), &["events", "--event", "user.deleted", "--json"], ""));
    let detail = &events["events"][0]["detail"];
    assert_eq!(detail["transfer_to"].as_str().map(str::len), Some(26), "the id of the heir: {events}");
}

/// An enrolment of the user `id` with 10 recovery codes, written with no server (a test fixture: the values are not a
/// real secret or hash; `reset-mfa` only deletes them).
fn enrol_rows(data: &Path, id: &str) {
    let conn = ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
        .expect("the database");
    conn.execute("INSERT INTO _totp (user, secret, last_step, confirmed_at) VALUES (?1, x'00', NULL, 1)", [id]).expect("the TOTP row");
    for index in 0..10 {
        conn.execute("INSERT INTO _recovery_codes (user, idx, hash) VALUES (?1, ?2, 'x')", rusqlite::params![id, index])
            .expect("a recovery code");
    }
}

/// The TOTP rows and the recovery codes of the user `id`.
fn mfa_rows(data: &Path, id: &str) -> (i64, i64) {
    let conn = read_db(data);
    let count = |sql: &str| conn.query_row(sql, [id], |row| row.get(0)).expect("a count");
    (count("SELECT count(*) FROM _totp WHERE user = ?1"), count("SELECT count(*) FROM _recovery_codes WHERE user = ?1"))
}

/// Spec 26.3 `reset-mfa` and 28 `cli_reset_mfa`, on both paths: with no server, and through the control socket. Each
/// deletes the TOTP row and the recovery codes and ends the sessions (`sessionsEnded`), with the event `mfa.reset` of
/// the actor `cli`. After it, a sign-in gives a session with no pending step.
#[test]
fn cli_reset_mfa() {
    let data = ferrobase_testlog::private_tempdir();
    let created = create(data.path(), "alice@example.test", "member");
    let id = created["user"]["id"].as_str().expect("id").to_string();
    enrol_rows(data.path(), &id);
    ok(&auth(data.path(), &["token", "--user", "alice@example.test", "--json"], ""));
    assert_eq!(mfa_rows(data.path(), &id), (1, 10));
    assert_eq!(ok(&auth(data.path(), &["reset-mfa", "--user", "alice@example.test", "--json"], "")), json!({"sessionsEnded": 1}));
    assert_eq!(mfa_rows(data.path(), &id), (0, 0), "the direct path");
    enrol_rows(data.path(), &id);
    let server = start_app(Path::new(EXAMPLE), data.path());
    let (status, body) = post(&format!("{}/api/auth/sign-in", server.url), &json!({"name": "alice@example.test", "password": PASSWORD}));
    assert_eq!((status, &body["pending"]["purpose"]), (200, &json!("mfa_verify")), "the enrolment holds: {body}");
    ok(&auth(data.path(), &["token", "--user", &id, "--json"], ""));
    assert_eq!(ok(&auth(data.path(), &["reset-mfa", "--user", &id, "--json"], "")), json!({"sessionsEnded": 1}));
    assert_eq!(mfa_rows(data.path(), &id), (0, 0), "through the socket");
    let (status, body) = post(&format!("{}/api/auth/sign-in", server.url), &json!({"name": "alice@example.test", "password": PASSWORD}));
    assert_eq!(status, 200, "{body}");
    assert!(body["accessToken"].is_string(), "a session after the reset: {body}");
    let events = ok(&auth(data.path(), &["events", "--event", "mfa.reset", "--json"], ""));
    let rows = events["events"].as_array().expect("events");
    assert_eq!(rows.len(), 2, "{events}");
    assert!(rows.iter().all(|row| row["actor"] == "cli" && row["user"] == id.as_str()), "{events}");
    assert_eq!(failed(&auth(data.path(), &["reset-mfa", "--user", "nobody@example.test", "--json"], "")), "not_found");
}

/// Plan Task 13: `serve` checks a `hello` token with its auth service. The access token of `auth token` opens a
/// socket with the user and the role in `ready`; a token that does not verify is `invalid_token` and closes with 4002.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_takes_a_token_in_hello() {
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app(Path::new(EXAMPLE), data.path());
    let created = create(data.path(), "alice@example.test", "member");
    let id = created["user"]["id"].as_str().expect("id").to_string();
    let token = ok(&auth(data.path(), &["token", "--user", "alice@example.test", "--json"], ""));
    let access = token["accessToken"].as_str().expect("accessToken");
    let (_client, ready) = ferrobase_sync::test_support::Client::connect_with_token(server.port(), access).await;
    assert_eq!(ready["user"], json!({"id": id, "role": "member"}), "{ready}");
    assert_eq!(ready["auth"], json!({"kind": "user", "mfa": false, "scopes": null, "package": null, "reason": null}), "{ready}");
    let (mut client, refused) = ferrobase_sync::test_support::Client::hello_with_token(server.port(), "not-a-token").await;
    assert_eq!(refused["code"], "invalid_token", "{refused}");
    assert_eq!(client.close_code().await, Some(4002));
}

/// Spec 28 `control_disable_closes_sockets_and_audits` (plan Task 15): `auth disable` beside a running `serve` goes
/// through the control socket. The user's open socket closes with 4003; a manager's socket stays open and gets the
/// `change` frame of the disabled row; the event `user.disabled` has the actor `cli`. The real binary proves that
/// `serve` gives the hub to the auth service as its `Sockets`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn control_disable_closes_sockets_and_audits() {
    use ferrobase_sync::test_support::Client;
    let data = ferrobase_testlog::private_tempdir();
    let server =
        common::start_app_with(Path::new(EXAMPLE), data.path(), &["--set", "auth.roles=admin,member", "--set", "auth.managerRoles=admin"]);
    let alice = create(data.path(), "alice@example.test", "member")["user"]["id"].as_str().expect("id").to_string();
    // A manager reads `disabled`, so the disable is a `change` for its subscription (a member sees only a `commit`).
    create(data.path(), "bob@example.test", "admin");
    let token_of = |email: &str| {
        let answer = ok(&auth(data.path(), &["token", "--user", email, "--json"], ""));
        answer["accessToken"].as_str().expect("accessToken").to_string()
    };
    let (alice_token, bob_token) = (token_of("alice@example.test"), token_of("bob@example.test"));
    let port = server.port();
    let subscribed = |token: String| async move {
        let (mut client, ready) = Client::connect_with_token(port, &token).await;
        assert_eq!(ready["t"], "ready", "{ready}");
        client.send(json!({"t": "sub", "id": "s1", "collection": "users", "where": null})).await;
        assert_eq!(client.next().await["t"], "snapshot");
        client
    };
    let mut alice_socket = subscribed(alice_token.clone()).await;
    let mut bob_socket = subscribed(bob_token).await;
    let disabled = ferrobase_log::spawn_blocking({
        let data = data.path().to_path_buf();
        move || auth(&data, &["disable", "--user", "alice@example.test", "--json"], "")
    })
    .await
    .expect("the command ends");
    assert_eq!(ok(&disabled)["sessionsEnded"], 1);
    assert_eq!(alice_socket.read_close().await.map(|(code, _)| code), Some(4003));
    loop {
        let frame = bob_socket.next().await;
        if frame["t"] == "change" {
            assert_eq!(frame["row"]["id"], alice.as_str(), "{frame}");
            break;
        }
    }
    let (status, me) = get_with(&format!("{}/api/auth/me", server.url), &alice_token);
    assert_eq!((status, me["error"]["code"].as_str()), (401, Some("session_ended")), "{me}");
    let events = ok(&auth(data.path(), &["events", "--event", "user.disabled", "--json"], ""));
    let events = events["events"].as_array().expect("events");
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["actor"], "cli");
}

/// Spec 26.3 `cli_json_errors`: an error is exit code 1, with `--json` the JSON of the socket on stdout, and without it
/// a line on stderr.
#[test]
fn cli_json_errors() {
    let data = ferrobase_testlog::private_tempdir();
    create(data.path(), "alice@example.test", "member");
    let output = auth(data.path(), &["disable", "--user", "nobody@example.test", "--json"], "");
    assert_eq!(failed(&output), "not_found");
    let output = auth(data.path(), &["set-role", "--user", "alice@example.test", "--role", "Not A Role", "--json"], "");
    assert_eq!(failed(&output), "invalid_role");
    let output = auth(data.path(), &["disable", "--user", "nobody@example.test"], "");
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "{:?}", String::from_utf8_lossy(&output.stdout));
    assert!(String::from_utf8_lossy(&output.stderr).contains("not_found"));
}

/// The package-sessions design, R10: `ferrobase auth set-demo --user <email> --package demo` sets the demo marker,
/// `--clear` clears it, each with its event of the actor `cli`. `--package` with `--clear`, and neither, is a usage error
/// that writes nothing.
#[test]
fn set_demo_sets_and_clears() {
    let data = ferrobase_testlog::private_tempdir();
    // The default first role is the first of `auth.roles`, and a demo user cannot have it.
    common::seed::write_private(&data.path().join("ferrobase.toml"), "[auth]\nroles = [\"owner\", \"member\"]\n");
    let id = create(data.path(), "ann@example.test", "member")["user"]["id"].as_str().expect("an id").to_string();
    let marker = |data: &Path| -> Option<String> {
        read_db(data).query_row("SELECT demo_package FROM users WHERE id = ?1", [&id], |row| row.get(0)).expect("the row")
    };
    let set = ok(&auth(data.path(), &["set-demo", "--user", "ann@example.test", "--package", "demo", "--json"], ""));
    assert_eq!(set["user"]["id"].as_str(), Some(id.as_str()), "{set}");
    assert_eq!(marker(data.path()).as_deref(), Some("demo"));
    for args in
        [&["set-demo", "--user", "ann@example.test", "--package", "demo", "--clear"][..], &["set-demo", "--user", "ann@example.test"][..]]
    {
        let output = auth(data.path(), args, "");
        assert_eq!(output.status.code(), Some(2), "{args:?}: a usage error: {}", String::from_utf8_lossy(&output.stderr));
    }
    assert_eq!(marker(data.path()).as_deref(), Some("demo"), "a usage error writes nothing");
    ok(&auth(data.path(), &["set-demo", "--user", "ann@example.test", "--clear", "--json"], ""));
    assert_eq!(marker(data.path()), None);
    let events = ok(&auth(data.path(), &["events", "--user", "ann@example.test", "--json"], ""));
    let demo: Vec<(&str, &str, &str)> = events["events"]
        .as_array()
        .expect("events")
        .iter()
        .filter(|event| event["event"].as_str().is_some_and(|name| name.starts_with("user.demo_")))
        .map(|event| {
            (
                event["event"].as_str().unwrap_or_default(),
                event["actor"].as_str().unwrap_or_default(),
                event["detail"]["package"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    let mut sorted = demo.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, [("user.demo_cleared", "cli", "demo"), ("user.demo_set", "cli", "demo")], "{events}");
}

/// Spec 26.3: `auth events` reads `_auth_events` with its filters.
#[test]
fn cli_events() {
    let data = ferrobase_testlog::private_tempdir();
    create(data.path(), "alice@example.test", "member");
    create(data.path(), "bob@example.test", "member");
    ok(&auth(data.path(), &["disable", "--user", "alice@example.test", "--json"], ""));
    let all = ok(&auth(data.path(), &["events", "--user", "alice@example.test", "--json"], ""));
    let names: Vec<&str> = all["events"].as_array().expect("events").iter().filter_map(|event| event["event"].as_str()).collect();
    assert!(names.contains(&"user.disabled") && names.contains(&"password.set"), "{names:?}");
    let only = ok(&auth(data.path(), &["events", "--event", "user.disabled", "--json"], ""));
    let only = only["events"].as_array().expect("events");
    assert_eq!(only.len(), 1, "{only:?}");
    assert_eq!(only[0]["actor"], "cli");
    let one = ok(&auth(data.path(), &["events", "--limit", "1", "--json"], ""));
    assert_eq!(one["events"].as_array().map(Vec::len), Some(1));
}

/// The mode bits of `path` that give the group or others access.
fn open_bits(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::symlink_metadata(path).unwrap_or_else(|error| panic!("{}: {error}", path.display())).permissions().mode() & 0o077
}

/// Review 11, item 2: the data directory and each file and directory in it are for the server's user only. A new
/// directory is made with mode 0700; a directory of the user with mode 0755 is set to 0700, with a warn line; the
/// database, its directory and the lock file have no bit for the group or others.
#[test]
fn the_data_directory_is_private() {
    use std::os::unix::fs::PermissionsExt as _;
    let parent = ferrobase_testlog::private_tempdir();
    let new = parent.path().join("new");
    create(&new, "alice@example.test", "member");
    let open = parent.path().join("open");
    std::fs::create_dir(&open).expect("a directory");
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).expect("the mode");
    let output = auth(&open, &["create-user", "--email", "bob@example.test", "--role", "member", "--password-stdin", "--json"], PASSWORD);
    ok(&output);
    assert!(String::from_utf8_lossy(&output.stderr).contains("set the mode of the data directory to 0700"), "{output:?}");
    for data in [&new, &open] {
        for path in [data.clone(), data.join("db"), data.join("db/data.sqlite"), data.join("lock"), data.join("secret.key")] {
            assert_eq!(open_bits(&path), 0, "{} is open to the group or others", path.display());
        }
    }
}

/// Review 11, item 2: a data directory that lets the group or others in and that belongs to another user stops the
/// start, and its mode does not change. The positive control: the same directory of the server's own user is fixed.
/// Review 12, item 7: the owner is checked also when the mode is 0700, and also for root (uid 0).
#[test]
fn a_data_directory_of_another_user_is_refused() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o750)).expect("the mode");
    let own = nix::unistd::geteuid().as_raw();
    let refused = ferrobase::secure_data_dir_as(dir.path(), own.wrapping_add(1)).expect_err("another user's directory");
    assert!(format!("{refused:#}").contains("belongs to the user"), "{refused:#}");
    assert_eq!(open_bits(dir.path()), 0o050, "the mode did not change");
    ferrobase::secure_data_dir_as(dir.path(), own).expect("the user's own directory");
    assert_eq!(open_bits(dir.path()), 0);
    for other in [own.wrapping_add(1), 0] {
        if other == own {
            continue;
        }
        let refused = ferrobase::secure_data_dir_as(dir.path(), other).expect_err("a private directory of another user");
        assert!(format!("{refused:#}").contains("belongs to the user"), "{other}: {refused:#}");
    }
}

/// Review 12, item 6 (probe D1): a start also removes the group and other bits of each file and directory in the data
/// directory that the server's user owns.
#[test]
fn the_files_of_the_data_directory_are_made_private() {
    use std::os::unix::fs::PermissionsExt as _;
    let data = ferrobase_testlog::private_tempdir();
    create(data.path(), "alice@example.test", "member");
    let set = |path: &Path, mode: u32| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("the mode");
    set(data.path(), 0o755);
    set(&data.path().join("db"), 0o755);
    set(&data.path().join("db/data.sqlite"), 0o644);
    std::fs::create_dir_all(data.path().join("web/assets")).expect("a directory");
    std::fs::write(data.path().join("web/assets/a.js"), b"1").expect("a file");
    set(&data.path().join("web"), 0o755);
    set(&data.path().join("web/assets"), 0o755);
    set(&data.path().join("web/assets/a.js"), 0o644);
    let output = auth(data.path(), &["settings", "get", "--json"], "");
    ok(&output);
    for path in [
        data.path().to_path_buf(),
        data.path().join("db"),
        data.path().join("db/data.sqlite"),
        data.path().join("web"),
        data.path().join("web/assets"),
        data.path().join("web/assets/a.js"),
    ] {
        assert_eq!(open_bits(&path), 0, "{} is open to the group or others", path.display());
    }
    assert!(String::from_utf8_lossy(&output.stderr).contains("removed the group and other bits"), "{output:?}");
}

/// Review 12, item 6 (probe D2), macOS: an extended ACL on the data directory, `db/` or a key file is found. The CLI
/// warns; `serve` refuses to start unless `--allow-acl` is given. The positive control is the same directory with no
/// ACL.
#[cfg(target_os = "macos")]
#[test]
fn an_acl_on_the_data_directory_is_found() {
    let data = ferrobase_testlog::private_tempdir();
    create(data.path(), "alice@example.test", "member");
    assert!(ferrobase::acl_paths(data.path()).is_empty(), "the positive control: no ACL");
    let added = Command::new("/bin/chmod")
        .args(["+a", "everyone allow list,search,read,readattr,readextattr"])
        .arg(data.path().join("db"))
        .status()
        .expect("chmod");
    assert!(added.success());
    assert_eq!(ferrobase::acl_paths(data.path()), vec![data.path().join("db")]);
    let output = auth(data.path(), &["settings", "get", "--json"], "");
    ok(&output);
    assert!(String::from_utf8_lossy(&output.stderr).contains("access control list"), "{output:?}");
    let refused = exit_output(&mut common::serve_command(Path::new(EXAMPLE), data.path()));
    assert_ne!(refused.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("access control list") && stderr.contains("--allow-acl"), "{stderr}");
    let _server = common::start_app_with(Path::new(EXAMPLE), data.path(), &["--allow-acl"]);
}

/// Review 14, item 1, macOS: the ACL check follows a symlink. An ACL on the directory that `--data` links to, or on
/// the directory that `db` links to, is found, and `serve` refuses it. The positive control is the same links with no
/// ACL.
#[cfg(target_os = "macos")]
#[test]
fn an_acl_behind_a_symlink_is_found() {
    let add_acl = |path: &Path| {
        let added = Command::new("/bin/chmod").args(["+a", "everyone allow list,search,read"]).arg(path).status().expect("chmod");
        assert!(added.success());
    };
    // D9: `--data` is a link to the real directory.
    let root = ferrobase_testlog::private_tempdir();
    let real = root.path().join("real");
    create(&real, "alice@example.test", "member");
    let link = root.path().join("link");
    std::os::unix::fs::symlink(&real, &link).expect("a link");
    assert!(ferrobase::acl_paths(&link).is_empty(), "the positive control: no ACL");
    add_acl(&real);
    assert!(!ferrobase::acl_paths(&link).is_empty(), "the ACL of the linked data directory");
    let refused = exit_output(&mut common::serve_command(Path::new(EXAMPLE), &link));
    assert_ne!(refused.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("access control list"), "{refused:?}");
    // D9b: `db` is a link to a directory elsewhere.
    let data = root.path().join("data");
    create(&data, "bob@example.test", "member");
    let elsewhere = root.path().join("realdb");
    std::fs::rename(data.join("db"), &elsewhere).expect("a move");
    std::os::unix::fs::symlink(&elsewhere, data.join("db")).expect("a link");
    assert!(ferrobase::acl_paths(&data).is_empty(), "the positive control: no ACL");
    add_acl(&elsewhere);
    assert!(!ferrobase::acl_paths(&data).is_empty(), "the ACL of the linked db directory");
}

/// Review 13, item 4, macOS: the ACL check fails closed. When the lister cannot run, or exits with an error, each
/// path counts as not checked, with the reason, as an ACL counts: `serve` refuses it unless `--allow-acl`. The
/// positive control is `/bin/ls` on the same directory with no ACL.
#[cfg(target_os = "macos")]
#[test]
fn an_acl_check_that_cannot_run_fails_closed() {
    let data = ferrobase_testlog::private_tempdir();
    create(data.path(), "alice@example.test", "member");
    assert!(ferrobase::acl_findings_with(data.path(), Path::new("/bin/ls")).is_empty(), "the positive control: no ACL");
    for lister in ["/nonexistent/ls", "/usr/bin/false"] {
        let findings = ferrobase::acl_findings_with(data.path(), Path::new(lister));
        let paths: Vec<_> = findings.iter().map(|(path, _)| path.clone()).collect();
        assert!(paths.contains(&data.path().to_path_buf()) && paths.contains(&data.path().join("db")), "{lister}: {findings:?}");
        assert!(findings.iter().all(|(_, finding)| matches!(finding, ferrobase::AclFinding::Unchecked(_))), "{lister}: {findings:?}");
    }
}

/// Review 11, item 4: a file at `control.sock` that is not a socket (a stale file) means no server: the command works
/// directly. A symbolic link at that path is refused, and nothing is written.
#[test]
fn a_stale_control_path_is_no_server_and_a_link_is_refused() {
    let data = ferrobase_testlog::private_tempdir();
    create(data.path(), "alice@example.test", "member");
    std::fs::write(data.path().join("control.sock"), b"junk").expect("a stale file");
    ok(&auth(data.path(), &["settings", "get", "--json"], ""));
    std::fs::remove_file(data.path().join("control.sock")).expect("remove");
    std::os::unix::fs::symlink("/nonexistent/x.sock", data.path().join("control.sock")).expect("a link");
    let before = database_bytes(data.path());
    let output = auth(data.path(), &["disable", "--user", "alice@example.test", "--json"], "");
    assert_eq!(failed(&output), "storage");
    assert!(json_of(&output)["error"]["message"].as_str().unwrap_or_default().contains("symbolic link"), "{output:?}");
    assert_eq!(database_bytes(data.path()), before, "nothing was written");
}

/// The ruling after Task 18 (plan Task 19): `serve` on a data directory whose control-socket path is longer than the
/// platform's `sun_path` (104 bytes on macOS) starts; `auth create-user` beside it goes through the socket (the lock is
/// held, so the direct path cannot write), and so does `auth token`, whose token opens a socket; SIGTERM removes the
/// socket and the pointer file. The socket is in the first short directory of the test's home.
#[tokio::test]
async fn serve_on_a_long_data_path_starts_and_the_cli_reaches_it() {
    let base = ferrobase_testlog::private_tempdir();
    let data = base.path().join("d".repeat(60)).join("e".repeat(60));
    assert!(data.join("control.sock.d/socket").as_os_str().len() > 108, "{}", data.display());
    let mut child = common::serve_command(Path::new(EXAMPLE), &data).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("serve");
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(child.stdout.take().expect("stdout")), &mut line).expect("a line");
    if !line.contains("\"ready\"") {
        let _ = child.kill();
        let output = child.wait_with_output().expect("the output");
        panic!("serve did not start on a long data path: {line:?}; stderr {}", String::from_utf8_lossy(&output.stderr));
    }
    let created = create(&data, "alice@example.test", "member");
    assert_eq!(created["created"], true);
    let port: u16 = serde_json::from_str::<Value>(&line).expect("JSON")["url"]
        .as_str()
        .expect("url")
        .rsplit(':')
        .next()
        .expect("port")
        .parse()
        .expect("a port");
    let (client, ready) = common::connect_as(port, &data, "bob", None).await;
    assert_eq!(ready["user"]["id"], ferrobase_sync::test_support::test_id("bob").as_str());
    drop(client);
    let pointer = data.join("control.sock.path");
    let socket = std::path::PathBuf::from(std::fs::read_to_string(&pointer).expect("the pointer file"));
    assert!(socket.exists(), "{}", socket.display());
    // The ruling after Task 20: each command of the test has the test's own home, never the real home.
    let home = ferrobase_auth::test_support::process_home();
    assert_eq!(socket.parent(), home.short_dirs().first().map(std::path::PathBuf::as_path), "the socket is in the test home");
    let stopped = Command::new("/bin/kill").args(["-TERM", &child.id().to_string()]).status().expect("kill");
    assert!(stopped.success());
    assert!(child.wait().expect("the exit").success());
    assert!(!socket.exists() && !pointer.exists(), "a clean exit removes the socket and the pointer");
}

/// Review 11, item 6: the direct path with no `--app` warns that it uses the default password rules; with no public
/// URL it answers `invalid_request` with a message that names `--public-url`.
#[test]
fn the_direct_path_names_its_missing_settings() {
    let data = ferrobase_testlog::private_tempdir();
    let output = auth(data.path(), &["settings", "get", "--json"], "");
    ok(&output);
    assert!(String::from_utf8_lossy(&output.stderr).contains("the default password rules"), "{output:?}");
    let data_arg = data.path().to_str().expect("a path");
    let output = exit_output(&mut ferrobase(&["auth", "settings", "get", "--data", data_arg, "--json"]));
    assert_eq!(failed(&output), "invalid_request");
    assert!(json_of(&output)["error"]["message"].as_str().unwrap_or_default().contains("--public-url"), "{output:?}");
}

/// Plan Task 12 `cli_last_superuser_without_server`: with no server, `set-superuser --off`, `disable` and
/// `delete-user` of the one superuser exit 1 with `last_superuser`. The positive control: with a second superuser,
/// `disable` works.
#[test]
fn cli_last_superuser_without_server() {
    let data = ferrobase_testlog::private_tempdir();
    let made = |email: &str| {
        ok(&auth(
            data.path(),
            &["create-user", "--email", email, "--role", "member", "--superuser", "--password-stdin", "--json"],
            &format!("{PASSWORD}\n"),
        ))
    };
    made("root@example.test");
    for args in [
        &["set-superuser", "--user", "root@example.test", "--off", "--json"][..],
        &["disable", "--user", "root@example.test", "--json"][..],
    ] {
        assert_eq!(failed(&auth(data.path(), args, "")), "last_superuser", "{args:?}");
    }
    // A delete needs the server (plan offboard, F7): it is refused before any check of the last superuser.
    let args = ["delete-user", "--user", "root@example.test", "--json"];
    assert_eq!(failed(&auth(data.path(), &args, "")), "offboard_unavailable");
    made("second@example.test");
    ok(&auth(data.path(), &["disable", "--user", "root@example.test", "--json"], ""));
}

/// The bytes of the master key file of `data`.
fn key_file(data: &Path) -> Vec<u8> {
    std::fs::read(data.join("secret.key")).expect("the key file")
}

/// Plan Task 12 `cli_rotate_master_key`, both paths. With no server: a new key file, and a server that starts then
/// signs in the user. Beside a server (through the socket): a new key file, and the access token of before still
/// works. With `--to-env` the command prints the new value and changes no file.
#[test]
fn cli_rotate_master_key() {
    let data = ferrobase_testlog::private_tempdir();
    create(data.path(), "alice@example.test", "member");
    let old = key_file(data.path());
    let rotated = ok(&auth(data.path(), &["rotate-master-key", "--json"], ""));
    assert!(rotated["rewrapped"].as_u64().is_some_and(|count| count >= 1), "{rotated}");
    let direct = key_file(data.path());
    assert_ne!(direct, old, "the direct path wrote a new key");
    assert!(!data.path().join("secret.key.new").exists());
    let server = start_app(Path::new(EXAMPLE), data.path());
    let (status, body) = post(&format!("{}/api/auth/sign-in", server.url), &json!({"name": "alice@example.test", "password": PASSWORD}));
    assert_eq!(status, 200, "{body}");
    let access = body["accessToken"].as_str().expect("accessToken").to_string();
    let rotated = ok(&auth(data.path(), &["rotate-master-key", "--json"], ""));
    assert!(rotated.get("key").is_none(), "{rotated}");
    assert_ne!(key_file(data.path()), direct, "the server wrote a new key");
    let (status, me) = get_with(&format!("{}/api/auth/me", server.url), &access);
    assert_eq!(status, 200, "the access token of before: {me}");
    // Review 12, item 1: --to-env needs --key-out, a file that does not exist yet. Each refusal changes nothing.
    let before = key_file(data.path());
    let keys = ferrobase_testlog::private_tempdir();
    let path_of = |path: &Path| path.to_str().expect("a path").to_string();
    assert_eq!(failed(&auth(data.path(), &["rotate-master-key", "--to-env", "--json"], "")), "invalid_request");
    let taken = keys.path().join("taken.env");
    std::fs::write(&taken, b"").expect("a file");
    let refused = auth(data.path(), &["rotate-master-key", "--to-env", "--key-out", &path_of(&taken), "--json"], "");
    assert_eq!(failed(&refused), "invalid_request");
    assert_eq!(std::fs::read(&taken).expect("the file"), b"", "an existing file is not changed");
    assert_eq!(key_file(data.path()), before, "nothing changed");
    // The CLI makes the key and writes it (mode 0600) before it sends the op; the output holds no key.
    let out = keys.path().join("server.env");
    let rotated = auth(data.path(), &["rotate-master-key", "--to-env", "--key-out", &path_of(&out)], "");
    assert_eq!(rotated.status.code(), Some(0), "{rotated:?}");
    let line = String::from_utf8(std::fs::read(&out).expect("the key file")).expect("text");
    let value = line.trim_end().strip_prefix("FERROBASE_SECRET_KEY=").unwrap_or_else(|| panic!("the env line: {line:?}"));
    assert_eq!(value.len(), 43, "{value}");
    assert!(!String::from_utf8_lossy(&rotated.stdout).contains(value), "the key is not printed");
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(std::fs::symlink_metadata(&out).expect("meta").permissions().mode() & 0o777, 0o600);
    }
    let (status, _) = get_with(&format!("{}/api/auth/me", server.url), &access);
    assert_eq!(status, 200);
    drop(server);
    // Review 12, item 5: secret.key is the marker; with no variable the command names it, and the key file opens the
    // data.
    let refused = auth(data.path(), &["settings", "get", "--json"], "");
    assert_eq!(failed(&refused), "storage");
    let message = json_of(&refused)["error"]["message"].as_str().unwrap_or_default().to_string();
    assert!(message.contains("FERROBASE_SECRET_KEY") && !message.contains("reset-secrets"), "{message}");
    ok(&auth(data.path(), &["settings", "get", "--json", "--env-file", &path_of(&out)], ""));
    // The direct path: the same order with no server.
    let again = keys.path().join("direct.env");
    let rotated =
        auth(data.path(), &["rotate-master-key", "--to-env", "--key-out", &path_of(&again), "--env-file", &path_of(&out), "--json"], "");
    assert!(ok(&rotated)["rewrapped"].as_u64().is_some_and(|count| count >= 1));
    ok(&auth(data.path(), &["settings", "get", "--json", "--env-file", &path_of(&again)], ""));
    // Review 13, item 3 (probe D5): a rotation that fails before its commit (here: no variable for the marker) leaves
    // its --key-out file, and the CLI says that the file was not used and may be deleted, in both output forms.
    for json in [true, false] {
        let unused = keys.path().join(format!("unused-{json}.env"));
        let unused_text = path_of(&unused);
        let mut args = vec!["rotate-master-key", "--to-env", "--key-out", unused_text.as_str()];
        if json {
            args.push("--json");
        }
        let refused = auth(data.path(), &args, "");
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        let message = if json {
            json_of(&refused)["error"]["message"].as_str().unwrap_or_default().to_string()
        } else {
            String::from_utf8_lossy(&refused.stderr).into_owned()
        };
        assert!(message.contains(&unused_text) && message.contains("was not used") && message.contains("may delete"), "{message}");
        // Review 14, item 2: the note is its own sentence after the message of the server.
        assert!(message.contains(". The rotation did not commit"), "{message}");
        assert!(unused.exists(), "the file is left: the CLI does not delete a key file");
    }
}

/// Plan Task 12 `cli_reset_secrets_needs_a_stopped_server`: beside a server, `reset-secrets --yes` exits 1 with a
/// message that names the running server; with no server and no `--yes` it exits 1 and changes nothing; with no
/// server and `--yes` it makes a new key, and a server that starts then signs the user in with the password.
#[test]
fn cli_reset_secrets_needs_a_stopped_server() {
    let data = ferrobase_testlog::private_tempdir();
    create(data.path(), "alice@example.test", "member");
    let old = key_file(data.path());
    {
        let _server = start_app(Path::new(EXAMPLE), data.path());
        let output = auth(data.path(), &["reset-secrets", "--yes", "--json"], "");
        assert_eq!(failed(&output), "server_running");
        assert!(json_of(&output)["error"]["message"].as_str().unwrap_or_default().contains("stop the server"), "{output:?}");
        assert_eq!(key_file(data.path()), old);
    }
    let before = database_bytes(data.path());
    let output = auth(data.path(), &["reset-secrets", "--json"], "");
    assert_eq!(failed(&output), "invalid_request");
    assert!(json_of(&output)["error"]["message"].as_str().unwrap_or_default().contains("--yes"), "{output:?}");
    assert_eq!((key_file(data.path()), database_bytes(data.path())), (old.clone(), before.clone()), "nothing changed");
    // Review 12, item 8 (probe D4): the key file fits the check value, so the key is not lost: refused, no change.
    let output = auth(data.path(), &["reset-secrets", "--yes", "--json"], "");
    assert_eq!(failed(&output), "invalid_request");
    assert!(json_of(&output)["error"]["message"].as_str().unwrap_or_default().contains("fits"), "{output:?}");
    assert_eq!(key_file(data.path()), old, "the key file did not change");
    let resets: i64 = read_db(data.path())
        .query_row("SELECT count(*) FROM _auth_events WHERE event = 'secrets.reset'", [], |row| row.get(0))
        .expect("a count");
    assert_eq!(resets, 0, "no reset");
    // The key is lost: the file holds another key.
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::remove_file(data.path().join("secret.key")).expect("remove");
        let mut file =
            std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(data.path().join("secret.key")).expect("a key file");
        file.write_all(&[3_u8; 32]).expect("another key");
    }
    ok(&auth(data.path(), &["reset-secrets", "--yes", "--json"], ""));
    assert_ne!(key_file(data.path()), old, "a new master key");
    assert_ne!(key_file(data.path()), vec![3_u8; 32], "a new master key");
    let server = start_app(Path::new(EXAMPLE), data.path());
    let (status, body) = post(&format!("{}/api/auth/sign-in", server.url), &json!({"name": "alice@example.test", "password": PASSWORD}));
    assert_eq!(status, 200, "{body}");
}

/// Task 8 of 1e-1: `reset-secrets` names the keys of `_secrets` that it deleted, and never a value.
#[test]
fn cli_reset_secrets_names_the_deleted_keys() {
    let data = ferrobase_testlog::private_tempdir();
    create(data.path(), "alice@example.test", "member");
    let marker = "fb-marker-cli-secret-value-31f0";
    {
        let conn =
            ferrobase_data::connection::open_with_flags(data.path().join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
                .expect("the database");
        conn.execute(
            "INSERT INTO _secrets (key, value, updated_at, updated_by) VALUES ('probe.secret', ?1, 1, 'cli')",
            [marker.as_bytes()],
        )
        .expect("a secret");
    }
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::remove_file(data.path().join("secret.key")).expect("remove");
        let mut file =
            std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(data.path().join("secret.key")).expect("a key file");
        file.write_all(&[3_u8; 32]).expect("another key");
    }
    let output = auth(data.path(), &["reset-secrets", "--yes"], "");
    assert_eq!(output.status.code(), Some(0), "stderr {:?}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).expect("text");
    assert!(stdout.contains("deleted the stored secrets: probe.secret"), "{stdout}");
    assert!(stdout.contains("ferrobase config secret set"), "{stdout}");
    assert!(!stdout.contains(marker));
    let left: i64 = read_db(data.path()).query_row("SELECT count(*) FROM _secrets", [], |row| row.get(0)).expect("a count");
    assert_eq!(left, 0);
}

/// M4 of the review of tasks 7 and 8: a reset that deleted no stored secret says so in a sentence, not as JSON.
#[test]
fn cli_reset_secrets_with_no_stored_secret_says_so() {
    let data = ferrobase_testlog::private_tempdir();
    create(data.path(), "alice@example.test", "member");
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::remove_file(data.path().join("secret.key")).expect("remove");
        let mut file =
            std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(data.path().join("secret.key")).expect("a key file");
        file.write_all(&[3_u8; 32]).expect("another key");
    }
    let output = auth(data.path(), &["reset-secrets", "--yes"], "");
    assert_eq!(output.status.code(), Some(0), "stderr {:?}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).expect("text");
    assert!(stdout.contains("no stored configuration secret was deleted") && !stdout.contains('{'), "{stdout}");
}
