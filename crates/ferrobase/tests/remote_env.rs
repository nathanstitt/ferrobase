//! Spec test 17 (plan remote-cli-1, Task 8): `--context` with `FERROBASE_REMOTE_TOKEN` set sends the stored credential
//! to the URL of the context; the token of the environment reaches no server.

use crate::{
    common::private_dir,
    remote_support::{FakeServer, RemoteApp, document, not_found, run},
};

/// The token of the environment. A fixed text: an end-to-end test has no random input.
const ENV_TOKEN: &str = "env-token-that-must-not-leave-this-machine";

/// Spec test 17. Twin: with no `--context`, the pair of the environment wins and the fake server gets the request.
#[test]
fn the_context_flag_ignores_the_env_token() {
    let app = RemoteApp::start();
    let home = private_dir();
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
