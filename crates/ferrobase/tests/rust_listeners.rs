//! The listeners of Rust packages (plan 4b, Task 8): `listeners.bind` gives the socket of `fbtest.greet`, which the
//! package serves; an inactive package binds none; a bad bind stops the start; the socket ends with the server. The
//! servers are `ferrobase-test serve`.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. A test waits on the ready line, on a socket read and
//! on the exit of the process. Each bind uses port 0 (a free port that the OS gives and the ready line names); the
//! fixed port of a bind that must fail is never bound, since the start fails before it binds.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;
#[path = "common/tls.rs"]
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod tls;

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
    start_command(serve_command(app, data, binds, env))
}

/// Starts the server of `command` and waits for its ready line.
fn start_command(mut command: std::process::Command) -> Logged {
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let log = ferrobase_log::spawn_thread(move || {
        let mut text = String::new();
        stderr.read_to_string(&mut text).unwrap();
        text
    });
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let Ok(ready) = serde_json::from_str::<Value>(&line) else {
        // The server ended before it was ready: its log says why.
        drop(child.kill());
        panic!("no ready line: {line:?}\nstderr of the server:\n{}", log.join().unwrap());
    };
    assert_eq!(ready["event"], "ready", "{ready}");
    let url = ready["url"].as_str().unwrap().to_owned();
    Logged { server: Server { child, url }, ready, log }
}

/// The number of tables of the database of `data`: 0 when the file is not there. A start that applied a migration has
/// tables.
fn table_count(data: &Path) -> i64 {
    let file = data.join("db/data.sqlite");
    if !file.exists() {
        return 0;
    }
    let database = ferrobase_data::connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    database.query_row("SELECT count(*) FROM sqlite_schema WHERE type = 'table'", [], |row| row.get(0)).unwrap()
}

/// A free port that this test holds open, so that no other process uses it: a bind or an HTTP port of this number never
/// opens (the start fails first), and a conflict with it is a conflict of the test's own making.
fn held_port() -> (TcpListener, u16) {
    let held = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = held.local_addr().unwrap().port();
    (held, port)
}

/// The text of a start on the HTTP port `port` that must fail before the database opens: the start applied no migration.
fn failed_start_on(port: &str, binds: &[&str]) -> String {
    let app = fbtest_app();
    let data = private_dir();
    let output = exit_output(&mut serve_command_on(app.path(), data.path(), port, binds, &[TOKEN_ENV]));
    assert!(!output.status.success(), "{binds:?} must stop the start");
    assert_eq!(table_count(data.path()), 0, "{binds:?}: the database must not be migrated");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The text of a start that must fail.
fn failed_start(binds: &[&str]) -> String {
    failed_start_on("0", binds)
}

/// The text of a start with an active package (its secret is set) that must fail after the package started.
fn failed_start_on_active(port: &str, binds: &[&str]) -> String {
    let app = fbtest_app();
    let data = private_dir();
    let output = exit_output(&mut serve_command_on(app.path(), data.path(), port, binds, &[TOKEN_ENV]));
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
        let client = ferrobase_log::spawn_blocking(move || TcpStream::connect(("127.0.0.1", port)).is_ok());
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
        bound[0].contains("fbtest.greet") && bound[0].contains(&format!("port={port}")) && bound[0].contains("tls=\"plain\""),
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
    let (_held, port) = held_port();
    let twice = format!("fbtest.greet=127.0.0.1:{port}/plain");
    let cases: [(Vec<&str>, &str); 6] = [
        (vec!["fbtest.nope=127.0.0.1:0/plain"], "listener_unknown"),
        (vec!["other.greet=127.0.0.1:0/plain"], "listener_unknown"),
        (vec!["fbtest.greet"], "listener_needs_tls"),
        (vec!["fbtest.greet=0.0.0.0:0/plain"], "listener_needs_tls"),
        (vec![&twice, &twice], "listener_port_conflict"),
        // B22: one name two times with no overlap of ports is not a port conflict.
        (vec!["fbtest.greet=127.0.0.1:0/plain", "fbtest.greet=127.0.0.1:0/plain"], "invalid_config"),
    ];
    for (binds, code) in cases {
        let stderr = failed_start(&binds);
        assert!(stderr.contains(code), "{binds:?} must give {code}: {stderr}");
    }
}

/// A bind that names a port of the server itself conflicts: the test gives the same nonzero port to `--port` and to the
/// bind, and the start stops before it opens either.
#[test]
fn a_bind_on_the_http_port_conflicts() {
    let (_held, port) = held_port();
    let stderr = failed_start_on(&port.to_string(), &[&format!("fbtest.greet=127.0.0.1:{port}/plain")]);
    assert!(stderr.contains("listener_port_conflict"), "{stderr}");
}

/// Final review 1: the HTTP bind fails after the packages started. The start stops them in order (ruling 17) and the error
/// is the bind error. The twin is N1, where the same start with a free port runs the package.
#[test]
fn a_failed_http_bind_stops_the_started_packages() {
    let (_held, port) = held_port();
    let stderr = failed_start_on_active(&port.to_string(), &[BIND_FREE]);
    assert!(stderr.contains(&format!("cannot listen on 127.0.0.1:{port}")), "{stderr}");
    assert!(stderr.contains("package_stopped"), "the started package must stop before the start fails: {stderr}");
}

/// The bind of the OS fails (the port is held by the test): `listener_bind` names the bind.
#[test]
fn a_bind_that_the_os_refuses_is_listener_bind() {
    let (_held, port) = held_port();
    let stderr = failed_start_on_active("0", &[&format!("fbtest.greet=127.0.0.1:{port}/plain")]);
    assert!(stderr.contains("listener_bind"), "{stderr}");
    assert!(stderr.contains(&format!("127.0.0.1:{port}")), "{stderr}");
}

/// The twin of the refusals: with no `listeners.bind` the ready line has no `listeners`, though the package is active.
#[test]
fn no_bind_no_listeners() {
    let app = fbtest_app();
    let data = private_dir();
    let logged = start(app.path(), data.path(), &[], &[TOKEN_ENV]);
    assert!(logged.ready.get("listeners").is_none(), "{}", logged.ready);
    drop(logged.stop());
    assert!(table_count(data.path()) > 0, "the twin of the failed starts: a good start migrates the database");
}

/// Ruling 24: `ferrobase test-server` reads `listeners.bind` as `serve` does (here from the env) and binds the listener of
/// an active package: its ready line names the port, and a client reads the greeting.
#[test]
fn test_server_binds_the_listener_of_an_active_package() {
    let app = fbtest_app();
    let mut command = common::ferrobase(&["test-server", "--app", app.path().to_str().unwrap()]);
    command
        .env("FERROBASE_LISTENERS_BIND", BIND_FREE)
        .env(TOKEN_ENV.0, TOKEN_ENV.1)
        .env(GREETING_ENV.0, GREETING_ENV.1)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let mut child = command.spawn().unwrap();
    let stdin = child.stdin.take();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    let port = ready["listeners"]["fbtest.greet"].as_u64().unwrap_or_else(|| panic!("no listener in {ready}"));
    assert_eq!(greeting_of(u16::try_from(port).unwrap()), "hi\r\n");
    drop(stdin);
    assert_eq!(wait_guarded(&mut child).unwrap().code(), Some(0));
}

/// The data directory of a files deployment of `a.test` on `127.0.0.1` with a free port: the fixture certificate and key
/// are made by the test CA of `common/tls.rs`, and `ferrobase.toml` (mode 0600) has the `tls.*` keys.
fn files_data() -> tempfile::TempDir {
    let data = private_dir();
    let leaf = tls::test_ca().leaf(&["a.test"], 1);
    let (cert, key) = tls::files(data.path(), &leaf);
    tls::write_private(&data.path().join("ferrobase.toml"), tls::files_toml(&cert, &key, "127.0.0.1".parse().unwrap()).as_bytes());
    data
}

/// K8: with `tls.mode` files, the address form of a listener with a TLS mode binds a public address (`0.0.0.0`) with a free
/// port: the ready line names the port, the line `listener_bound` names the mode, and a client on `127.0.0.1` connects.
/// This test checks the bind and the connect only; `rust_listen_tls.rs` (mail-1a, Task 8) tries the protocol of `secure`
/// (STARTTLS and the handshake). The twin: the same bind with TLS off is `listener_needs_tls` (a plain start of the
/// same app is `an_active_package_gets_its_listener`).
#[test]
fn a_public_address_with_tls_binds() {
    let app = fbtest_app();
    let data = files_data();
    // The binary `ferrobase`: `ferrobase-test` keeps the TLS settings off, as `dev` does.
    let mut command = common::serve_command_public(app.path(), data.path(), tls::PUBLIC_URL);
    command.args(["--set", "listeners.bind=fbtest.secure=0.0.0.0:0"]).env("RUST_LOG", "ferrobase=info").env(TOKEN_ENV.0, TOKEN_ENV.1);
    let logged = start_command(command);
    let port = logged.listener_port("fbtest.secure");
    assert!(port > 0, "{}", logged.ready);
    TcpStream::connect(("127.0.0.1", port)).expect("a client on 127.0.0.1 reaches the public socket");
    let log = logged.stop();
    let bound: Vec<&str> = log.lines().filter(|line| line.contains("listener_bound")).collect();
    assert_eq!(bound.len(), 1, "{log}");
    assert!(
        bound[0].contains("fbtest.secure") && bound[0].contains(&format!("port={port}")) && bound[0].contains("tls=\"starttls\""),
        "{}",
        bound[0]
    );

    let off = failed_start(&["fbtest.secure=0.0.0.0:0"]);
    assert!(off.contains("listener_needs_tls") && off.contains("listeners.bind"), "{off}");
}

/// The `/plain` form of a listener with a TLS mode binds with the mode `Plain` and no TLS (ruling 22, R3): the socket is
/// bound and the line says `plain`.
#[test]
fn the_plain_form_of_a_tls_listener_binds_in_plain_mode() {
    let app = fbtest_app();
    let data = private_dir();
    let logged = start(app.path(), data.path(), &["fbtest.secure=127.0.0.1:0/plain"], &[TOKEN_ENV]);
    let port = logged.listener_port("fbtest.secure");
    TcpStream::connect(("127.0.0.1", port)).expect("the plain socket takes a connection");
    let log = logged.stop();
    assert!(
        log.lines().any(|line| line.contains("listener_bound") && line.contains("fbtest.secure") && line.contains("tls=\"plain\"")),
        "{log}"
    );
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
