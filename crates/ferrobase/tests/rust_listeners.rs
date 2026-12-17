//! The listeners of Rust packages (plan 4b, Task 8): `listeners.bind` gives the socket of `fbtest.greet`, which the
//! package serves; an inactive package binds none; a bad bind stops the start; the socket ends with the server. The
//! servers are `ferrobase-test serve`.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. A test waits on the ready line, on a socket read and
//! on the exit of the process. Each bind uses port 0 (a free port that the OS gives and the ready line names); the
//! fixed port of a bind that must fail is never bound, since the start fails before it binds.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::{
    io::{BufRead as _, BufReader, Read as _},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt as _,
    path::Path,
    process::Stdio,
    thread::JoinHandle,
};

use common::{PUBLIC_URL, Server, example_copy, exit_output, ferrobase_test, wait_guarded};
use serde_json::{Value, json};

const TOKEN_ENV: (&str, &str) = ("FERROBASE_PKG_FBTEST_TOKEN", "t1");
const GREETING_ENV: (&str, &str) = ("FERROBASE_PKG_FBTEST_GREETING", "hi");
const BIND_FREE: &str = "fbtest.greet=127.0.0.1:0/plain";

/// The app of the example, with `ferrobase.packages` of its `package.json` set to `["fbtest"]`.
fn fbtest_app() -> tempfile::TempDir {
    let app = example_copy();
    let file = app.path().join("package.json");
    let mut package: Value = match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str(&text).unwrap(),
        Err(_) => json!({}),
    };
    package["ferrobase"]["packages"] = json!(["fbtest"]);
    std::fs::write(file, package.to_string()).unwrap();
    app
}

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// `ferrobase-test serve` of `app` with one `--set listeners.bind=<bind>` for each of `binds`.
fn serve_command(app: &Path, data: &Path, binds: &[&str], env: &[(&str, &str)]) -> std::process::Command {
    serve_command_on(app, data, "0", binds, env)
}

/// Like [`serve_command`], on the HTTP port `port` (`0` is a free one).
fn serve_command_on(app: &Path, data: &Path, port: &str, binds: &[&str], env: &[(&str, &str)]) -> std::process::Command {
    let mut command = ferrobase_test(&[
        "serve",
        "--app",
        app.to_str().unwrap(),
        "--data",
        data.to_str().unwrap(),
        "--port",
        port,
        "--public-url",
        PUBLIC_URL,
    ]);
    for bind in binds {
        command.args(["--set", &format!("listeners.bind={bind}")]);
    }
    command.env("RUST_LOG", "ferrobase=info");
    for (name, value) in env {
        command.env(name, value);
    }
    command
}

/// A server, its ready line and its log (stderr) that a thread drains.
struct Logged {
    server: Server,
    ready: Value,
    log: JoinHandle<String>,
}

impl Logged {
    /// Stops the server in order, and gives its whole log.
    fn stop(self) -> String {
        drop(self.server);
        self.log.join().unwrap()
    }

    /// The port that the ready line gives for the listener `name`.
    fn listener_port(&self, name: &str) -> u16 {
        let port = self.ready["listeners"][name].as_u64().unwrap_or_else(|| panic!("no listener {name} in {}", self.ready));
        u16::try_from(port).unwrap()
    }
}

/// Starts the server and waits for its ready line.
fn start(app: &Path, data: &Path, binds: &[&str], env: &[(&str, &str)]) -> Logged {
    let mut child = serve_command(app, data, binds, env).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let log = std::thread::spawn(move || {
        let mut text = String::new();
        stderr.read_to_string(&mut text).unwrap();
        text
    });
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    assert_eq!(ready["event"], "ready", "{ready}");
    let url = ready["url"].as_str().unwrap().to_owned();
    Logged { server: Server { child, url }, ready, log }
}

/// The code and the text of a start that must fail.
fn failed_start(binds: &[&str]) -> String {
    let app = fbtest_app();
    let data = private_dir();
    let output = exit_output(&mut serve_command(app.path(), data.path(), binds, &[TOKEN_ENV]));
    assert!(!output.status.success(), "{binds:?} must stop the start");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn greeting_of(port: u16) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    text
}

/// B3 (Q3): a `std` listener that is bound and set to non-blocking before the runtime runs, moved into a task with
/// `from_std`, accepts a connection of the test.
#[test]
fn a_listener_bound_before_the_runtime_accepts() {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let port = socket.local_addr().unwrap().port();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let accepted = runtime.block_on(async move {
        let listener = tokio::net::TcpListener::from_std(socket).unwrap();
        let client = tokio::task::spawn_blocking(move || TcpStream::connect(("127.0.0.1", port)).is_ok());
        let accepted = listener.accept().await.is_ok();
        (accepted, client.await.unwrap())
    });
    assert_eq!(accepted, (true, true));
}

/// N1: with its secret an active package gets the socket: the ready line names the port and a client reads the greeting
/// and then the end of the stream. The twin is N2.
#[test]
fn an_active_package_gets_its_listener() {
    let app = fbtest_app();
    let data = private_dir();
    let logged = start(app.path(), data.path(), &[BIND_FREE], &[TOKEN_ENV, GREETING_ENV]);
    let port = logged.listener_port("fbtest.greet");
    assert!(port > 0, "{}", logged.ready);
    assert_eq!(greeting_of(port), "hi\r\n");
    let log = logged.stop();
    let bound: Vec<&str> = log.lines().filter(|line| line.contains("listener_bound")).collect();
    assert_eq!(bound.len(), 1, "{log}");
    assert!(
        bound[0].contains("fbtest.greet") && bound[0].contains(&format!("port={port}")) && bound[0].contains("tls=false"),
        "{}",
        bound[0]
    );
}

/// N2: with no secret the package is inactive: nothing is bound, the ready line has no `listeners`, and one line says why.
#[test]
fn an_inactive_package_binds_nothing() {
    let app = fbtest_app();
    let data = private_dir();
    let logged = start(app.path(), data.path(), &[BIND_FREE], &[]);
    assert!(logged.ready.get("listeners").is_none(), "{}", logged.ready);
    let log = logged.stop();
    let lines: Vec<&str> = log.lines().filter(|line| line.contains("listener_not_bound")).collect();
    assert_eq!(lines.len(), 1, "{log}");
    assert!(lines[0].contains("fbtest.greet") && lines[0].contains("inactive"), "{}", lines[0]);
    assert!(!log.contains("listener_bound"), "{log}");
}

/// N3: each bad bind stops the start with its code. A bind of an active package and a list of no bind are the twins (N1
/// and the ready line of `no_bind_no_listeners`).
#[test]
fn bind_errors() {
    let cases: [(&[&str], &str); 6] = [
        (&["fbtest.nope=127.0.0.1:0/plain"], "listener_unknown"),
        (&["other.greet=127.0.0.1:0/plain"], "listener_unknown"),
        (&["fbtest.greet"], "listener_needs_tls"),
        (&["fbtest.greet=0.0.0.0:0/plain"], "listener_needs_tls"),
        (&["fbtest.greet=127.0.0.1:47011/plain", "fbtest.greet=127.0.0.1:47011/plain"], "listener_port_conflict"),
        // B22: one name two times with no overlap of ports is not a port conflict.
        (&["fbtest.greet=127.0.0.1:0/plain", "fbtest.greet=127.0.0.1:0/plain"], "invalid_config"),
    ];
    for (binds, code) in cases {
        let stderr = failed_start(binds);
        assert!(stderr.contains(code), "{binds:?} must give {code}: {stderr}");
    }
}

/// A bind that names a port of the server itself conflicts: a fixed port of `--port` is not used, so the conflict is
/// with the port that the server would bind; the test gives the same nonzero port to `--port` and to the bind.
#[test]
fn a_bind_on_the_http_port_conflicts() {
    let app = fbtest_app();
    let data = private_dir();
    let mut command = serve_command_on(app.path(), data.path(), "47013", &["fbtest.greet=127.0.0.1:47013/plain"], &[TOKEN_ENV]);
    let output = exit_output(&mut command);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("listener_port_conflict"), "{stderr}");
}

/// The twin of the refusals: with no `listeners.bind` the ready line has no `listeners`, though the package is active.
#[test]
fn no_bind_no_listeners() {
    let app = fbtest_app();
    let data = private_dir();
    let logged = start(app.path(), data.path(), &[], &[TOKEN_ENV]);
    assert!(logged.ready.get("listeners").is_none(), "{}", logged.ready);
    drop(logged.stop());
}

/// N4: SIGTERM ends the server with code 0, and the port is closed after it: a new connection is refused.
#[test]
fn the_listener_stops_with_the_server() {
    let app = fbtest_app();
    let data = private_dir();
    let mut logged = start(app.path(), data.path(), &[BIND_FREE], &[TOKEN_ENV, GREETING_ENV]);
    let port = logged.listener_port("fbtest.greet");
    assert_eq!(greeting_of(port), "hi\r\n");
    let pid = nix::unistd::Pid::from_raw(i32::try_from(logged.server.child.id()).unwrap());
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM).unwrap();
    let status = wait_guarded(&mut logged.server.child).unwrap();
    assert_eq!(status.code(), Some(0));
    let refused = TcpStream::connect(("127.0.0.1", port)).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused, "{refused}");
    drop(logged.stop());
}
