//! Spec test 19 (plan remote-cli-1, Task 8, T1): a token with only `write` signs in with `--token-stdin`, and `status`
//! shows its scopes and its end date from `GET /api/auth/tokens/current`, with no secret and no other token.

use crate::remote_support::{RemoteApp, document, request, run, run_with_stdin, secret_parts_in};

/// T1.
#[test]
fn status_shows_the_scopes_of_a_write_token() {
    let app = RemoteApp::start();
    let home = ferrobase_testlog::private_tempdir();
    let other = app.scoped_token("ann", &["read"]);
    let token = app.scoped_token("ann", &["write"]);
    let (status, current) = app.token_current(&token);
    assert_eq!(status, 200, "R55: {}", current["error"]);
    let other_id = app.token_current(&other).1["token"]["id"].as_str().expect("the id of the other token").to_owned();

    let login = run_with_stdin(
        &mut app.remote(home.path(), &["login", "--url", app.url(), "--context", "w", "--token-stdin", "--json"]),
        &format!("{token}\n"),
    );
    assert_eq!(login.status.code(), Some(0), "login: {}", String::from_utf8_lossy(&login.stderr));
    let doc = document(&login);
    assert_eq!((doc["context"].as_str(), doc["source"].as_str()), (Some("w"), Some("flag")), "the login document: {doc}");
    assert_eq!(doc["scopes"], serde_json::json!(["write"]), "the login document: {doc}");

    let output = run(&mut app.remote(home.path(), &["status", "--json"]));
    assert_eq!(output.status.code(), Some(0), "status: {}", String::from_utf8_lossy(&output.stderr));
    let doc = document(&output);
    assert_eq!(doc["scopes"], serde_json::json!(["write"]), "the scopes: {doc}");
    assert_eq!(doc["expiresAt"], current["token"]["expiresAt"], "the end date: {doc}");
    assert!(doc["expiresAt"].is_i64(), "a token of R30 has an end date: {doc}");
    assert_eq!(doc["user"]["email"], "ann@example.test", "the user: {doc}");
    assert_eq!((doc["context"].as_str(), doc["source"].as_str()), (Some("w"), Some("current")), "{doc}");

    let shown = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert_eq!(secret_parts_in(&token, &shown), 0, "status shows parts of the token");
    assert!(!shown.contains(&other_id), "status names another token");
}

/// Fix round 1 (M3): a stored token that the server revoked gives `status` exit 4 `invalid_token`, not a document of
/// nulls.
#[test]
fn status_of_a_revoked_token_is_a_sign_in_error() {
    let app = RemoteApp::start();
    let home = ferrobase_testlog::private_tempdir();
    let output = app.login(home.path(), "gone", "ann", &[]);
    assert_eq!(output.status.code(), Some(0), "login: {}", String::from_utf8_lossy(&output.stderr));
    let token = RemoteApp::stored_token(home.path(), "gone");
    let (status, body) = request(app.url(), "DELETE", "/api/auth/tokens/current", Some(&token), Some(&serde_json::json!({})));
    assert_eq!(status, 204, "R56: {}", body["error"]);

    let output = run(&mut app.remote(home.path(), &["status", "--json"]));
    assert_eq!(output.status.code(), Some(4), "status: {}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(document(&output)["error"]["code"], "invalid_token", "{}", document(&output));
}
