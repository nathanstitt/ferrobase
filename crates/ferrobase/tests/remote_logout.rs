//! Spec test 11 (plan remote-cli-1, Task 8): `logout` follows the table of spec 2b. A credential that `login` made is
//! revoked, then deleted; a pasted one is only deleted unless `--revoke` is given; with no server the local copy stays
//! (exit 8) until `--local-only`. A TOTP user with no code gets `mfa_required` and no token.

use ferrobase_testlog::private_tempdir;
use serde_json::{Value, json};

use crate::remote_support::{RemoteApp, credential_file, document, request, run, run_with_stdin, totp_code, totp_step_now};

/// The stderr of `output` as text.
fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The status and the error code of R55 with `token`.
fn current_code(app: &RemoteApp, token: &str) -> (u16, Value) {
    let (status, body) = app.token_current(token);
    (status, body["error"]["code"].clone())
}

/// L1: a password login in the contexts `a` and `b`; `logout --context a` revokes the token of `a` only.
#[test]
fn logout_revokes_the_token_that_login_made() {
    let app = RemoteApp::start();
    let home = private_tempdir();
    for context in ["a", "b"] {
        let output = app.login(home.path(), context, "ann", &[]);
        assert_eq!(output.status.code(), Some(0), "login {context}: {}", stderr(&output));
    }
    let (token_a, token_b) = (RemoteApp::stored_token(home.path(), "a"), RemoteApp::stored_token(home.path(), "b"));
    assert_eq!(app.token_current(&token_a).0, 200, "the token of a works before the logout");

    let output = run(&mut app.remote(home.path(), &["logout", "--context", "a", "--json"]));
    assert_eq!(output.status.code(), Some(0), "logout: {}", stderr(&output));
    assert_eq!(document(&output)["revoked"], true, "{}", document(&output));
    assert_eq!(current_code(&app, &token_a), (401, json!("invalid_token")), "the old token of a is revoked");
    assert_eq!(app.token_current(&token_b).0, 200, "the token of b still works");
    assert!(!credential_file(home.path(), "a").exists(), "the local copy of a is deleted");
    assert!(credential_file(home.path(), "b").exists(), "the local copy of b stays");

    // `context remove` signs out first, as `logout` does, then removes the context.
    let output = run(&mut app.remote(home.path(), &["context", "remove", "b"]));
    assert_eq!(output.status.code(), Some(0), "context remove: {}", stderr(&output));
    assert_eq!(current_code(&app, &token_b), (401, json!("invalid_token")), "context remove revokes the token of b");
    let listed = document(&run(&mut app.remote(home.path(), &["context", "list", "--json"])));
    let names: Vec<&str> = listed["contexts"].as_array().unwrap().iter().filter_map(|context| context["name"].as_str()).collect();
    assert_eq!(names, ["a"], "b is removed: {listed}");

    // `context use` answers with the key `context` (spec 2c).
    let output = run(&mut app.remote(home.path(), &["context", "use", "a", "--json"]));
    assert_eq!(output.status.code(), Some(0), "context use: {}", stderr(&output));
    assert_eq!(document(&output)["context"], "a", "{}", document(&output));
}

/// L2: a pasted token stays valid after `logout`, and the note names its end date; `logout --revoke` revokes it.
#[test]
fn a_pasted_token_is_revoked_only_with_the_flag() {
    let app = RemoteApp::start();
    let home = private_tempdir();
    let token = app.scoped_token("ann", &["read", "write"]);
    let expires = app.token_current(&token).1["token"]["expiresAt"].as_i64().expect("an end date");
    let date = time::OffsetDateTime::from_unix_timestamp(expires / 1000).unwrap().date().to_string();
    let login = || {
        let mut command = app.remote(home.path(), &["login", "--url", app.url(), "--context", "p", "--token-stdin"]);
        let output = run_with_stdin(&mut command, &format!("{token}\n"));
        assert_eq!(output.status.code(), Some(0), "login: {}", stderr(&output));
    };

    login();
    let output = run(&mut app.remote(home.path(), &["logout", "--json"]));
    assert_eq!(output.status.code(), Some(0), "logout: {}", stderr(&output));
    assert_eq!(document(&output)["revoked"], false, "{}", document(&output));
    assert!(stderr(&output).contains(&date), "the note names the end date {date}: {}", stderr(&output));
    assert_eq!(app.token_current(&token).0, 200, "the pasted token still works");
    assert!(!credential_file(home.path(), "p").exists(), "the local copy is deleted");

    login();
    let output = run(&mut app.remote(home.path(), &["logout", "--revoke", "--json"]));
    assert_eq!(output.status.code(), Some(0), "logout --revoke: {}", stderr(&output));
    assert_eq!(document(&output)["revoked"], true, "{}", document(&output));
    assert_eq!(current_code(&app, &token), (401, json!("invalid_token")), "--revoke revokes the pasted token");
}

/// L4: a token with only `read` (`login --read-only`) can revoke itself.
#[test]
fn a_read_only_login_can_logout() {
    let app = RemoteApp::start();
    let home = private_tempdir();
    let output = app.login(home.path(), "r", "ann", &["--read-only"]);
    assert_eq!(output.status.code(), Some(0), "login: {}", stderr(&output));
    let token = RemoteApp::stored_token(home.path(), "r");
    assert_eq!(app.token_current(&token).1["token"]["scopes"], json!(["read"]), "a read-only token");

    let output = run(&mut app.remote(home.path(), &["logout"]));
    assert_eq!(output.status.code(), Some(0), "logout: {}", stderr(&output));
    assert_eq!(current_code(&app, &token), (401, json!("invalid_token")), "the read token revoked itself");
}

/// L5: with the server stopped, `logout` gives 8 and keeps the local copy; `--local-only` deletes it with a warning.
#[test]
fn logout_with_no_server_keeps_the_copy() {
    let app = RemoteApp::start();
    let home = private_tempdir();
    let output = app.login(home.path(), "gone", "ann", &[]);
    assert_eq!(output.status.code(), Some(0), "login: {}", stderr(&output));
    let RemoteApp { app: _app_dir, data: _data, server } = app;
    drop(server);

    let output = run(&mut crate::remote_support::remote_command(home.path(), &["logout", "--json"]));
    assert_eq!(output.status.code(), Some(8), "logout with no server: {}", stderr(&output));
    assert_eq!(document(&output)["error"]["code"], "network", "{}", document(&output));
    assert!(credential_file(home.path(), "gone").exists(), "the local copy stays");

    let output = run(&mut crate::remote_support::remote_command(home.path(), &["logout", "--local-only"]));
    assert_eq!(output.status.code(), Some(0), "logout --local-only: {}", stderr(&output));
    assert!(!credential_file(home.path(), "gone").exists(), "--local-only deletes the local copy");
    assert!(stderr(&output).contains("stays valid"), "the warning: {}", stderr(&output));
}

/// Enrols TOTP for the user `name` (R2, R25, R26 with a fresh session); the secret and the step of the code that the
/// enrolment used.
fn enrol_totp(app: &RemoteApp, name: &str) -> (String, u64) {
    let session = app.sign_in(name);
    let (status, started) = request(app.url(), "POST", "/api/auth/mfa/enrol/start", Some(&session.access), Some(&json!({})));
    assert_eq!(status, 200, "R25: {}", started["error"]);
    let secret = started["secret"].as_str().expect("R25 gives the secret").to_owned();
    let step = totp_step_now();
    let body = json!({"code": totp_code(&secret, step)});
    let (status, confirmed) = request(app.url(), "POST", "/api/auth/mfa/enrol/confirm", Some(&session.access), Some(&body));
    assert_eq!(status, 200, "R26: {}", confirmed["error"]);
    app.sign_out(&session);
    (secret, step)
}

/// L6 (Review Focus 4): a TOTP user with no `--mfa-code-stdin` gets exit 4 `mfa_required`, and R29 shows no new
/// token. Twin: with the code on the second line of stdin, the login makes one token.
#[test]
fn mfa_without_a_code() {
    let app = RemoteApp::start();
    let home = private_tempdir();
    let email = app.user("tess");
    let (secret, step) = enrol_totp(&app, "tess");
    assert!(app.live_token_ids("tess").is_empty(), "no token before the login");

    let output = app.login(home.path(), "t", "tess", &["--json"]);
    assert_eq!(output.status.code(), Some(4), "login with no code: {}", stderr(&output));
    assert_eq!(document(&output)["error"]["code"], "mfa_required", "{}", document(&output));
    assert!(app.live_token_ids("tess").is_empty(), "no token was made");
    assert!(!credential_file(home.path(), "t").exists(), "nothing is stored");

    // The enrolment used the code of `step`: one code passes one time, so the twin gives the code of the next step.
    let args = ["login", "--url", app.url(), "--context", "t", "--email", &email, "--password-stdin", "--mfa-code-stdin"];
    let stdin = format!("{}\n{}\n", crate::remote_support::PASSWORD, totp_code(&secret, step + 1));
    let output = run_with_stdin(&mut app.remote(home.path(), &args), &stdin);
    assert_eq!(output.status.code(), Some(0), "login with the code: {}", stderr(&output));
    assert_eq!(app.live_token_ids("tess").len(), 1, "the login made one token");
}
