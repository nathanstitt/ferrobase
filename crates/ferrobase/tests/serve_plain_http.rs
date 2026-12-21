//! The plain HTTP rule of `serve` at its start (the plan of 2026-12-14, Task 3): `serve` listens on a loopback address
//! only, and an open trusted proxy range gets a warning that names plain HTTP. The rule itself is tested on the routers
//! (`crates/ferrobase-auth/tests/plain_http_native.rs`, `routes_auth.rs`, `files_upload.rs`, `files_sign.rs`, and the
//! unit tests of `http.rs`). With `tls.mode` off `serve` has no listener that a peer outside the host can reach; the tests
//! of such a peer through the TLS listeners are in `tls_serve.rs`.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input. Each data directory is
//! private (0700). A test waits on the ready line and on the exit of the server.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::io::{BufRead as _, BufReader, Read as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Stdio};

use common::{EXAMPLE, Server, serve_command};

/// The start of the warning of an open range.
const OPEN_RANGE: &str = "the trusted proxy range holds each address";
/// What the warning says about plain HTTP.
const PLAIN_HTTP: &str = "send a token over plain HTTP";

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// Starts `command`, reads its ready line, stops the server in order (SIGTERM), and gives the ready line and the
/// whole stderr.
fn ready_and_stderr(command: &mut Command) -> (serde_json::Value, String) {
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let reader = ferrobase_log::spawn_thread(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    assert_eq!(ready["event"], "ready", "{ready}");
    let url = ready["url"].as_str().unwrap().to_owned();
    drop(Server { child, url });
    (ready, reader.join().unwrap())
}

/// S1: each open range (`0.0.0.0/0`, `::/0`) gets one warning, and the warning says that each client can send a token
/// over plain HTTP.
#[test]
fn an_open_trusted_proxy_range_warns_about_plain_http() {
    let data = private_dir();
    let mut command = serve_command(Path::new(EXAMPLE), data.path());
    command.args(["--trusted-proxy", "0.0.0.0/0", "--trusted-proxy", "::/0"]);
    let (_, stderr) = ready_and_stderr(&mut command);
    let warnings: Vec<&str> = stderr.lines().filter(|line| line.contains(OPEN_RANGE)).collect();
    assert_eq!(warnings.len(), 2, "{stderr}");
    assert!(warnings.iter().all(|line| line.contains(PLAIN_HTTP)), "{warnings:?}");
}

/// S2: the twin: the range of a proxy gets no warning. The listener is a loopback address, on which ruling 11 (no
/// start-time check) depends.
#[test]
fn the_range_of_a_proxy_gets_no_warning_and_serve_listens_on_loopback() {
    let data = private_dir();
    let mut command = serve_command(Path::new(EXAMPLE), data.path());
    command.args(["--trusted-proxy", "10.0.0.0/8"]);
    let (ready, stderr) = ready_and_stderr(&mut command);
    assert!(!stderr.contains(OPEN_RANGE), "{stderr}");
    assert!(ready["url"].as_str().unwrap().starts_with("http://127.0.0.1:"), "{ready}");
}
