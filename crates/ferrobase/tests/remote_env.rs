//! Spec test 17 (plan remote-cli-1, Task 8): `--context` with `FERROBASE_REMOTE_TOKEN` set sends the stored credential
//! to the URL of the context; the token of the environment reaches no server.

use ferrobase_testlog::private_tempdir;

use crate::remote_support::{FakeServer, PASSWORD, RemoteApp, credential_file, document, not_found, run, run_with_stdin};

/// The token of the environment. A fixed text: an end-to-end test has no random input.
const ENV_TOKEN: &str = "env-token-that-must-not-leave-this-machine";

/// Spec test 17. Twin: with no `--context`, the pair of the environment wins and the fake server gets the request.
#[test]
fn the_context_flag_ignores_the_env_token() {
    let app = RemoteApp::start();
    let home = private_tempdir();
    let output = app.login(home.path(), "work", "ann", &[]);
    assert_eq!(output.status.code(), Some(0), "login: {}", String::from_utf8_lossy(&output.stderr));
    let fake = FakeServer::start(not_found());

    let mut command = app.remote(home.path(), &["--context", "work", "status", "--json"]);
    command.env("FERROBASE_REMOTE_URL", fake.url()).env("FERROBASE_REMOTE_TOKEN", ENV_TOKEN);
    let output = run(&mut command);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "status: {stderr}");
    let doc = document(&output);
    assert_eq!((doc["user"]["email"].as_str(), doc["url"].as_str()), (Some("ann@example.test"), Some(app.url())), "{doc}");
    assert!(stderr.contains("FERROBASE_REMOTE_TOKEN"), "the note names the variable: {stderr}");
    assert!(!stderr.contains(ENV_TOKEN), "the note never holds the token");
    assert!(fake.requests().is_empty(), "the server of FERROBASE_REMOTE_URL got a connection");

    // Twin: the same environment with no flag sends the env token to the env URL.
    let mut command = app.remote(home.path(), &["status", "--json"]);
    command.env("FERROBASE_REMOTE_URL", fake.url()).env("FERROBASE_REMOTE_TOKEN", ENV_TOKEN);
    let output = run(&mut command);
    assert_eq!(output.status.code(), Some(0), "status: {}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(document(&output)["source"], "env", "{}", document(&output));
    let requests = fake.requests();
    assert_eq!(requests.len(), 1, "one request came");
    assert!(String::from_utf8_lossy(&requests[0]).contains(&format!("Bearer {ENV_TOKEN}")), "the env token went to the env URL");
}

/// Fix round 1 (M3): `logout` with the pair of the environment changes nothing and says so. The stored context stays,
/// its token stays valid, and no request goes to a server. A login with no `--context` uses the context `default`.
#[test]
fn logout_with_the_env_pair_changes_nothing() {
    let app = RemoteApp::start();
    let home = private_tempdir();
    let email = app.user("ann");
    let args = ["login", "--url", app.url(), "--email", &email, "--password-stdin", "--json"];
    let output = run_with_stdin(&mut app.remote(home.path(), &args), &format!("{PASSWORD}\n"));
    assert_eq!(output.status.code(), Some(0), "login: {}", String::from_utf8_lossy(&output.stderr));
    let doc = document(&output);
    assert_eq!((doc["context"].as_str(), doc["source"].as_str()), (Some("default"), Some("default")), "{doc}");
    let token = RemoteApp::stored_token(home.path(), "default");
    let fake = FakeServer::start(not_found());

    let mut command = app.remote(home.path(), &["logout", "--json"]);
    command.env("FERROBASE_REMOTE_URL", fake.url()).env("FERROBASE_REMOTE_TOKEN", ENV_TOKEN);
    let output = run(&mut command);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "logout: {stderr}");
    let doc = document(&output);
    assert_eq!((doc["revoked"].as_bool(), doc["deleted"].as_bool()), (Some(false), Some(false)), "{doc}");
    assert!(stderr.contains("FERROBASE_REMOTE_TOKEN") && stderr.contains("changes nothing"), "the note: {stderr}");
    assert!(!stderr.contains(ENV_TOKEN), "the note never holds the token");
    assert!(fake.requests().is_empty(), "the server of FERROBASE_REMOTE_URL got a connection");
    assert!(credential_file(home.path(), "default").exists(), "the stored copy stays");
    assert_eq!(app.token_current(&token).0, 200, "the stored token stays valid");
}
