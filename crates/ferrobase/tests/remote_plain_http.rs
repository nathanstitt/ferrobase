//! Spec test 6 (plan remote-cli-1, Task 8): a plain `http://` URL with an address that is not loopback is refused
//! (`insecure_url`, exit 2) before a connection: a server on that port gets no byte (B7: a connection to
//! `0.0.0.0:<port>` reaches a listener on `127.0.0.1:<port>`). Twin: `127.0.0.1` is loopback, and the request goes.

use ferrobase_testlog::private_tempdir;

use crate::remote_support::{FakeServer, document, not_found, remote_command, run};

/// The token of the tests. A fixed text: an end-to-end test has no random input.
const TOKEN: &str = "plain-http-test-token";

/// `status --json` with the context of the environment at `url`.
fn status_at(home: &std::path::Path, url: &str) -> std::process::Output {
    let mut command = remote_command(home, &["status", "--json"]);
    command.env("FERROBASE_REMOTE_URL", url).env("FERROBASE_REMOTE_TOKEN", TOKEN);
    run(&mut command)
}

/// Spec test 6.
#[test]
fn plain_http_to_an_address_that_is_not_loopback_is_refused() {
    let home = private_tempdir();
    let server = FakeServer::start(not_found());
    let output = status_at(home.path(), &format!("http://0.0.0.0:{}", server.port()));
    assert_eq!(output.status.code(), Some(2), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(document(&output)["error"]["code"], "insecure_url", "{}", document(&output));
    assert!(server.requests().is_empty(), "the server got a connection");

    // Twin: the loopback address sends the request.
    let output = status_at(home.path(), &server.url());
    assert_eq!(output.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    let requests = server.requests();
    assert_eq!(requests.len(), 1, "one request came");
    assert!(String::from_utf8_lossy(&requests[0]).starts_with("GET /api/auth/tokens/current"), "the request of status");
}
