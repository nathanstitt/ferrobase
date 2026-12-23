//! Spec test 7 (plan remote-cli-1, Task 8): a server that answers with a redirect to another origin gets the
//! credential; the client follows no redirect (ruling 8): exit 1 `redirect_refused`, and the other origin gets nothing.

use ferrobase_testlog::private_tempdir;
use serde_json::json;

use crate::remote_support::{FakeServer, document, http_answer, not_found, remote_command, run};

/// Spec test 7.
#[test]
fn a_redirect_is_not_followed() {
    let home = private_tempdir();
    let second = FakeServer::start(not_found());
    let location = format!("Location: {}/api/auth/tokens/current", second.url());
    let first = FakeServer::start(http_answer("307 Temporary Redirect", &[&location], &json!({})));

    let mut command = remote_command(home.path(), &["status", "--json"]);
    command.env("FERROBASE_REMOTE_URL", first.url()).env("FERROBASE_REMOTE_TOKEN", "redirect-test-token");
    let output = run(&mut command);
    assert_eq!(output.status.code(), Some(1), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(document(&output)["error"]["code"], "redirect_refused", "{}", document(&output));
    assert_eq!(first.requests().len(), 1, "the first origin got the request");
    assert!(second.requests().is_empty(), "the second origin got a connection");
}
