//! The JS listeners of `serve` (plan 3c-2, Task 6, a security task; spec 8.2-8.12): the checks of the binds of JS names,
//! a session on the listener `notes.hello` of the fixture `tests/fixtures/listeners`, the class T count of a failed
//! `ctx.authenticate`, the ready line, the log, the stop, the settings `listeners.*`, and the caps and throttle class L of
//! mail-1a's layer in front of a JS listener; and the swap (Task 7, spec 8.9, spec test 10): a `SIGHUP` reload of the code
//! of `tests/fixtures/listeners/swapped`.
//!
//! The servers are `ferrobase serve` (a process: its log is the whole stderr at `debug`) or `serve_until` in this
//! process with the probe of the listener service (`TestSeams::listeners`: the auth throttle and the counts). Task 8
//! adds `ferrobase test-server` (a process, spec 8.13: a free port for each JS listener, the shifted clock) and a `dev`
//! session in this process (the harness of `tests/common/dev.rs`).
//!
//! Test rules: no sleep, no bound on elapsed time; the one time bound is `HANG_GUARD`, on a failure path. No poll: the
//! start of `GET /api/fbtest/hang` is the log line `fbtest_hang_begun`. No random input. Each server and each listener binds
//! `127.0.0.1:0`; the fixed port of a bind that must fail is never bound, since the start fails before it binds.
use crate::common;
use crate::dev;

use std::io::{BufRead as _, BufReader, Read as _};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread::JoinHandle;

use common::{EXAMPLE, PUBLIC_URL, Server, copy_dir, exit_output, ferrobase, token_for};
use ferrobase::listener_service::ListenerProbe;
use ferrobase::listener_settings::ListenerSettings;
use ferrobase_auth::http::address::limit_key;
use ferrobase_auth::throttle::{LimitClass, Throttle, ThrottleKey};
use ferrobase_sync::test_support::{HANG_GUARD, test_id};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _};

const HELLO: &str = "notes.hello";
const BIND_HELLO: &str = "notes.hello=127.0.0.1:0/plain";
const BIND_SECOND: &str = "notes.second=127.0.0.1:0/plain";

/// The app of the fixture: its `packages/` and the dependencies of the example.
fn app() -> tempfile::TempDir {
    let app = ferrobase_testlog::private_tempdir();
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/listeners/packages"), &app.path().join("packages"));
    std::os::unix::fs::symlink(Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap(), app.path().join("node_modules")).unwrap();
    app
}

/// `ferrobase serve` (built with `test-support`) of `app` on the HTTP port `port`, with `more` arguments and the log at
/// `log`.
fn serve_command(app: &Path, data: &Path, port: &str, more: &[&str], log: &str) -> Command {
    let mut command = ferrobase(&[
        "serve",
        "--app",
        app.to_str().unwrap(),
        "--data",
        data.to_str().unwrap(),
        "--port",
        port,
        "--public-url",
        PUBLIC_URL,
        "--test-held-limits",
    ]);
    command.args(more).env("RUST_LOG", log);
    command
}

/// A server process, its ready line and its log (stderr), which a thread drains.
struct Logged {
    server: Server,
    ready: Value,
    log: JoinHandle<String>,
}

impl Logged {
    /// Starts `command` and waits for its ready line.
    fn start(mut command: Command) -> Logged {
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
            drop(child.kill());
            panic!("no ready line: {line:?}\nstderr of the server:\n{}", log.join().unwrap());
        };
        assert_eq!(ready["event"], "ready", "{ready}");
        let url = ready["url"].as_str().unwrap().to_owned();
        Logged { server: Server { child, url }, ready, log }
    }

    /// The port of the listener `name` in the ready line.
    fn port(&self, name: &str) -> u16 {
        port_in(&self.ready, name)
    }

    /// Stops the server in order (SIGTERM), and gives its whole log.
    fn stop(self) -> String {
        drop(self.server);
        self.log.join().unwrap()
    }
}

/// A `POST` of the control route `path` of the test server at `url`, with JSON and the control token of its ready line.
fn control_post(url: &str, ready: &Value, path: &str) -> ureq::Request {
    let token = ready["controlToken"].as_str().unwrap_or_else(|| panic!("no controlToken: {ready}"));
    ureq::post(&format!("{url}{path}")).set("Content-Type", "application/json").set(ferrobase::test_server::CONTROL_HEADER, token)
}

fn port_in(ready: &Value, name: &str) -> u16 {
    let port = ready["listeners"][name].as_u64().unwrap_or_else(|| panic!("no listener {name} in {ready}"));
    u16::try_from(port).unwrap()
}

/// A client of a listener over `tokio::net::TcpStream`.
struct Client {
    reader: tokio::io::BufReader<tokio::net::tcp::OwnedReadHalf>,
    writer: tokio::net::tcp::OwnedWriteHalf,
}

impl Client {
    async fn connect(port: u16) -> Client {
        let stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let (read, writer) = stream.into_split();
        Client { reader: tokio::io::BufReader::new(read), writer }
    }

    /// The next line without its CRLF; `None` at the end of the stream.
    async fn line(&mut self) -> Option<String> {
        let mut line = String::new();
        let count = tokio::time::timeout(HANG_GUARD, self.reader.read_line(&mut line)).await.expect("a line comes").unwrap();
        (count > 0).then(|| line.trim_end_matches(['\r', '\n']).to_owned())
    }

    async fn send(&mut self, line: &str) {
        self.writer.write_all(format!("{line}\r\n").as_bytes()).await.unwrap();
    }

    /// Each byte up to the end of the stream.
    async fn rest(&mut self) -> Vec<u8> {
        let mut bytes = Vec::new();
        tokio::time::timeout(HANG_GUARD, self.reader.read_to_end(&mut bytes)).await.expect("the stream ends").unwrap();
        bytes
    }
}

/// An API token of the user with the test id of `name`, made with its access token (`POST /api/auth/tokens`).
fn api_token(url: &str, data: &Path, name: &str) -> String {
    let access = token_for(data, name);
    let body = json!({"name": "a listener client", "scopes": ["read", "write"], "expiresInDays": 30});
    let response = ureq::post(&format!("{url}/api/auth/tokens"))
        .set("Content-Type", "application/json")
        .set("Authorization", &format!("Bearer {access}"))
        .send_string(&body.to_string())
        .unwrap_or_else(|error| panic!("the API token: {error}"));
    let body: Value = serde_json::from_str(&response.into_string().unwrap()).unwrap();
    body["token"].as_str().unwrap_or_else(|| panic!("no token: {body}")).to_owned()
}

/// The arguments of one `--listen` for each bind.
fn listen_args(binds: &[&str]) -> Vec<String> {
    binds.iter().flat_map(|bind| ["--listen".to_owned(), (*bind).to_owned()]).collect()
}

fn as_strs(args: &[String]) -> Vec<&str> {
    args.iter().map(String::as_str).collect()
}

/// A free port of the loopback from the OS: a bind of `127.0.0.1:0`, its port, then the drop of the socket.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// N1 (spec test 11; B3): each bad bind of a JS name stops the start, with its code and the key: a name that the bundle
/// does not define, a bind on the HTTP port, two binds on one port, a plain bind on an address that is not loopback, and
/// a TLS form of a JS name. The twin is N4: the good binds of the same names start the server.
///
/// A conflict needs a port that is not 0 (each port 0 is a free port of its own): the test takes a free port from the
/// OS (a bind of `127.0.0.1:0`, its port, then the drop of the socket). The start fails at a check before any bind.
#[test]
fn bind_checks_stop_the_start() {
    let app = app();
    let (http, shared) = (free_port().to_string(), free_port().to_string());
    let cases: Vec<(&str, Vec<String>, &str)> = vec![
        ("0", vec!["notes.nope=127.0.0.1:0/plain".to_owned()], "listener_unknown"),
        ("0", vec!["absent.hello=127.0.0.1:0/plain".to_owned()], "listener_unknown"),
        (&http, vec![format!("notes.hello=127.0.0.1:{http}/plain")], "listener_port_conflict"),
        (
            "0",
            vec![format!("notes.hello=127.0.0.1:{shared}/plain"), format!("notes.second=127.0.0.1:{shared}/plain")],
            "listener_port_conflict",
        ),
        ("0", vec!["notes.hello=10.0.0.5:0/plain".to_owned()], "listener_needs_tls"),
        ("0", vec!["notes.hello=127.0.0.1:0".to_owned()], "listener_needs_tls"),
    ];
    for (port, binds, code) in cases {
        let data = ferrobase_testlog::private_tempdir();
        let args = listen_args(&as_strs(&binds));
        let output = exit_output(&mut serve_command(app.path(), data.path(), port, &as_strs(&args), "ferrobase=info"));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{binds:?}: {stderr}");
        assert!(stderr.contains(code), "{binds:?}: no {code}: {stderr}");
        assert!(stderr.contains("listeners.bind"), "{binds:?}: the key is named: {stderr}");
    }
}

/// N2 (spec test 5, the good half): connect, read `HELLO` with the address of the peer (spec 7 `peer.address`, with no
/// port), sign in with an API token, read `OK <id>`, send `QUIT`, read `BYE`, then the end of the stream.
#[test]
fn hello_quit() {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let args = listen_args(&[BIND_HELLO]);
    let server = Logged::start(serve_command(app.path(), data.path(), "0", &as_strs(&args), "ferrobase=info"));
    let token = api_token(&server.server.url, data.path(), "alice");
    let port = server.port(HELLO);
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let mut client = Client::connect(port).await;
        assert_eq!(client.line().await.as_deref(), Some("HELLO 127.0.0.1"));
        client.send(&format!("AUTH {token}")).await;
        assert_eq!(client.line().await, Some(format!("OK {}", test_id("alice"))));
        client.send("QUIT").await;
        assert_eq!(client.line().await.as_deref(), Some("BYE"));
        assert_eq!(client.rest().await, b"", "the connection ends after BYE");
    });
    server.stop();
}

/// N4: the ready line has each bound JS listener with its port, and the port is the listener's (it greets). Two JS
/// names on port 0 pass the checks (the twin of N1).
#[test]
fn the_ready_line_has_the_js_listener() {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let args = listen_args(&[BIND_HELLO, BIND_SECOND]);
    let server = Logged::start(serve_command(app.path(), data.path(), "0", &as_strs(&args), "ferrobase=info"));
    let (hello, second) = (server.port(HELLO), server.port("notes.second"));
    assert!(hello > 0 && second > 0 && hello != second, "{}", server.ready);
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let mut client = Client::connect(hello).await;
        assert_eq!(client.line().await.as_deref(), Some("HELLO 127.0.0.1"));
    });
    let log = server.stop();
    let bound: Vec<&str> = log.lines().filter(|line| line.contains("listener_bound")).collect();
    assert_eq!(bound.len(), 2, "one listener_bound line for each bind: {log}");
}

/// N5 (spec test 12): the whole log of a session at `debug` holds neither the token nor a secret text of a frame. The
/// log holds the `debug` lines of the connection, so the check reads lines that exist.
#[test]
fn no_bytes_in_logs() {
    const SECRET: &str = "a secret text of the n5 session";
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let args = listen_args(&[BIND_HELLO]);
    let server = Logged::start(serve_command(app.path(), data.path(), "0", &as_strs(&args), "debug"));
    let token = api_token(&server.server.url, data.path(), "bob");
    let port = server.port(HELLO);
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let mut client = Client::connect(port).await;
        assert_eq!(client.line().await.as_deref(), Some("HELLO 127.0.0.1"));
        client.send(&format!("AUTH {token}")).await;
        assert_eq!(client.line().await, Some(format!("OK {}", test_id("bob"))));
        client.send(SECRET).await;
        assert_eq!(client.line().await.as_deref(), Some("OK"));
        client.send("QUIT").await;
        assert_eq!(client.line().await.as_deref(), Some("BYE"));
    });
    let log = server.stop();
    assert!(log.contains("a framed connection"), "the log has the debug lines of the connection: {log}");
    assert!(!log.contains(&token), "the token is in the log");
    assert!(!log.contains(SECRET), "the text of a frame is in the log");
}

/// N6 (spec 8.9): at the stop, an open connection gets the close reply and the end of the stream, and the log has one
/// `info` line `listeners_stopped` with the count 1.
#[test]
fn stop_closes_with_the_reply() {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let args = listen_args(&[BIND_HELLO]);
    let server = Logged::start(serve_command(app.path(), data.path(), "0", &as_strs(&args), "ferrobase=info"));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut client = runtime.block_on(async {
        let mut client = Client::connect(server.port(HELLO)).await;
        assert_eq!(client.line().await.as_deref(), Some("HELLO 127.0.0.1"));
        client
    });
    let log = server.stop();
    runtime.block_on(async {
        assert_eq!(client.line().await.as_deref(), Some("BYE closing"), "the close reply");
        assert_eq!(client.rest().await, b"");
    });
    let stopped: Vec<&str> = log.lines().filter(|line| line.contains("listeners_stopped")).collect();
    assert_eq!(stopped.len(), 1, "{log}");
    assert!(stopped[0].contains("count=1") && stopped[0].contains("INFO"), "{}", stopped[0]);
}

/// The layers of a test of the settings: the flags `flags`.
fn layers_of(flags: &[(&str, &str)]) -> ferrobase_config::Layers {
    ferrobase_config::Layers {
        flags: flags.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect(),
        ..Default::default()
    }
}

/// N7 (spec 8.10): each key at its largest passes and one over it is refused by `resolve`, with the key; the defaults
/// are those of the table; and `config show` lists each key with its default.
#[test]
fn settings_have_their_bounds() {
    let registry = ferrobase::serve_settings::registry().unwrap();
    let places = 64;
    let largest = [
        ("listeners.maxConnections", 100_000),
        ("listeners.maxConnectionsPerAddress", 10_000),
        ("listeners.calls", places),
        ("listeners.waitMs", 60_000),
        ("listeners.callLimitMs", 600_000),
        ("listeners.frameMs", 600_000),
        ("listeners.bufferMb", 65_536),
    ];
    for (key, most) in largest {
        let at = most.to_string();
        ListenerSettings::resolve(&layers_of(&[(key, &at)]), &registry, usize::try_from(places).unwrap())
            .unwrap_or_else(|error| panic!("{key} at {most}: {error}"));
        let over = (most + 1).to_string();
        let refused = ListenerSettings::resolve(&layers_of(&[(key, &over)]), &registry, usize::try_from(places).unwrap()).unwrap_err();
        assert!(refused.to_string().contains(key), "{key}: {refused}");
    }
    // A call limit and a frame limit of 0 would cut each call and each frame: the least is 1 ms (the twin). Each count
    // is at least 1. A wait of 0 passes below: it refuses a call at once when no place is free.
    for key in [
        "listeners.callLimitMs",
        "listeners.frameMs",
        "listeners.maxConnections",
        "listeners.maxConnectionsPerAddress",
        "listeners.calls",
        "listeners.bufferMb",
    ] {
        let refused = ListenerSettings::resolve(&layers_of(&[(key, "0")]), &registry, 64).unwrap_err();
        assert!(refused.to_string().contains(key), "{key}: {refused}");
        ListenerSettings::resolve(&layers_of(&[(key, "1")]), &registry, 64).unwrap_or_else(|error| panic!("{key} at 1: {error}"));
    }
    let given = ListenerSettings::resolve(
        &layers_of(&[("listeners.maxConnections", "7"), ("listeners.waitMs", "0"), ("listeners.calls", "3")]),
        &registry,
        64,
    )
    .unwrap();
    assert_eq!((given.max_connections, given.wait, given.calls), (7, std::time::Duration::ZERO, Some(3)));
    let defaults = ListenerSettings::resolve(&layers_of(&[]), &registry, 64).unwrap();
    assert_eq!(defaults, ListenerSettings::default());
    assert_eq!(
        (defaults.max_connections, defaults.max_per_address, defaults.calls, defaults.buffer_mb),
        (1024, 32, None, 256),
        "the defaults of spec 8.10"
    );
    assert_eq!((defaults.wait.as_millis(), defaults.call_limit.as_millis(), defaults.frame.as_millis()), (5_000, 10_000, 60_000));

    let dir = ferrobase_testlog::private_tempdir();
    let output = ferrobase(&["config", "show", "--data", dir.path().to_str().unwrap(), "--public-url", PUBLIC_URL]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    for line in [
        "listeners.maxConnections = 1024  # the default",
        "listeners.maxConnectionsPerAddress = 32  # the default",
        "listeners.waitMs = 5000  # the default",
        "listeners.callLimitMs = 10000  # the default",
        "listeners.frameMs = 60000  # the default",
        "listeners.bufferMb = 256  # the default",
    ] {
        assert!(stdout.lines().any(|shown| shown == line), "no line {line:?}: {stdout}");
    }
    assert!(stdout.lines().any(|shown| shown.starts_with("listeners.calls = <derived: ")), "{stdout}");
}

/// `serve_until` in this process, with the probe of the listener service.
struct InProcess {
    probe: Arc<ListenerProbe>,
    ready: Value,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    server: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl InProcess {
    /// Starts `serve` of `app` on `data` with the binds `binds` and the limits `listeners`, and waits for its ready line.
    async fn start(app: &Path, data: &Path, binds: &[&str], listeners: ListenerSettings) -> InProcess {
        let probe = Arc::new(ListenerProbe::default());
        let (sent, ready) = tokio::sync::oneshot::channel::<Value>();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let mut flags = vec![("http.publicUrl".to_owned(), PUBLIC_URL.to_owned())];
        flags.extend(binds.iter().map(|bind| ("listeners.bind".to_owned(), (*bind).to_owned())));
        let backup = ferrobase::backup_settings::BackupSettings {
            target: ferrobase::backup_settings::BackupTargetChoice::Local {
                dir: ferrobase::backup_settings::BackupSettings::default_dir(data),
            },
            ..Default::default()
        };
        let settings = ferrobase::Settings {
            auth: ferrobase::AuthStart { flags, ..Default::default() },
            backup,
            server_code: ferrobase::ServerCodeSettings { listeners, ..Default::default() },
            test: ferrobase::TestSeams { held_limits: true, listeners: Some(probe.clone()), ..Default::default() },
            ..ferrobase::Settings::default()
        };
        let (app, data): (PathBuf, PathBuf) = (app.to_path_buf(), data.to_path_buf());
        let server = ferrobase_log::spawn(async move {
            let serve = ferrobase::Serve {
                app_dir: &app,
                data: &data,
                port: 0,
                source_maps: false,
                prebuilt: None,
                settings,
                auth: ferrobase::AuthServe::product(),
                engine_counts: ferrobase_js::EngineCounts::new(),
            };
            let ends = ferrobase::Ends {
                stop: async move {
                    let _ = stopped.await;
                    "the test"
                },
                ready: Box::new(move |line: &Value| {
                    let _ = sent.send(line.clone());
                    Ok(())
                }),
            };
            ferrobase::serve_until(serve, ends).await
        });
        let ready = tokio::time::timeout(HANG_GUARD, ready).await.expect("the server is ready").expect("a ready line");
        InProcess { probe, ready, stop: Some(stop), server }
    }

    fn port(&self) -> u16 {
        port_in(&self.ready, HELLO)
    }

    fn handle(&self) -> ferrobase::listener_service::ListenerHandle {
        self.probe.handle().expect("the start filled the probe")
    }

    fn throttle(&self) -> Arc<Throttle> {
        self.probe.throttle().expect("the start filled the probe")
    }

    /// The counts of `notes.hello` of mail-1a's layer.
    fn counts(&self) -> ferrobase_listen::ListenerCounts {
        self.handle().counts(HELLO).expect("notes.hello is bound").0
    }

    async fn stop(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let ended = tokio::time::timeout(HANG_GUARD, self.server).await.expect("the server stops").unwrap();
        ended.unwrap();
    }
}

/// The class key of the address 127.0.0.1.
fn loopback_key() -> ThrottleKey {
    ThrottleKey::Address(limit_key(IpAddr::from([127, 0, 0, 1])))
}

/// N3 (spec 8.8, 8.11): a token that the authenticator refuses and a token that Rust refuses before the check (longer
/// than 4096 bytes) each count one failure in class T for the address of the peer: the count is 2, exactly. The twin: a
/// good token counts nothing. When the address is over the limit of class T, the same good token is refused (the class
/// is enforced, not only counted); its twin is the first `AUTH`, with a budget that is not spent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wrong_token_counts_in_t() {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let server = InProcess::start(app.path(), data.path(), &[BIND_HELLO], ListenerSettings::default()).await;
    let throttle = server.throttle();
    let key = loopback_key();
    let good = token_for(data.path(), "carol");
    let mut client = Client::connect(server.port()).await;
    assert_eq!(client.line().await.as_deref(), Some("HELLO 127.0.0.1"));
    client.send(&format!("AUTH {good}")).await;
    assert_eq!(client.line().await, Some(format!("OK {}", test_id("carol"))));
    assert_eq!(throttle.len(LimitClass::T, &key), 0, "a good token counts nothing");
    client.send("AUTH bad").await;
    assert_eq!(client.line().await.as_deref(), Some("NO"));
    client.send(&format!("AUTH {}", "a".repeat(4097))).await;
    assert_eq!(client.line().await.as_deref(), Some("NO"));
    assert_eq!(throttle.len(LimitClass::T, &key), 1, "the address has a count in class T");
    // The limit of class T is 30 failures: with a count of exactly 2, 27 more stay below it and the 28th reaches it.
    for _ in 0..27 {
        throttle.fail(LimitClass::T, &key);
    }
    assert!(throttle.check(LimitClass::T, &key).is_ok(), "the count was more than 2");
    throttle.fail(LimitClass::T, &key);
    assert!(throttle.check(LimitClass::T, &key).is_err(), "the count was less than 2");
    assert_eq!(throttle.count_for_tests(LimitClass::T, &key), 30, "the count is at the limit");
    // Over the limit of class T, the good token of the twin above is refused: no check of a token runs, and the refusal
    // does not count again.
    client.send(&format!("AUTH {good}")).await;
    assert_eq!(client.line().await.as_deref(), Some("NO"), "an address over class T gets no check");
    assert_eq!(throttle.count_for_tests(LimitClass::T, &key), 30, "a refusal over the limit does not count");
    client.send("QUIT").await;
    assert_eq!(client.line().await.as_deref(), Some("BYE"));
    server.stop().await;
}

/// A connection that the layer refused before the framed handler: the end of the stream with no byte.
async fn refused(port: u16) {
    let mut client = Client::connect(port).await;
    assert_eq!(client.rest().await, b"", "a refused connection gets no byte");
}

/// A client that greets, then ends with `QUIT`; the wait ends when its handler ended (its place of the caps is free).
async fn greet_and_quit(server: &InProcess, client: &mut Client, ended: &mut tokio::sync::watch::Receiver<u64>, count: u64) {
    client.send("QUIT").await;
    assert_eq!(client.line().await.as_deref(), Some("BYE"));
    assert_eq!(client.rest().await, b"");
    tokio::time::timeout(HANG_GUARD, ended.wait_for(|ended| *ended >= count)).await.expect("the handler ends").unwrap();
    assert_eq!(server.counts().open, 0, "the place of the cap is free");
}

/// N8, the cap of the listener (spec test 9; plan Review Focus 6): with `listeners.maxConnections` 1, a second client
/// reads the end of the stream with 0 bytes and the server code runs no call for it; the twin: after the first client
/// closes, a new one gets `HELLO`. Then class L, through the binary's `AuthConnThrottle` (the auth throttle, whose budget
/// for the address the test spends): refused with no byte; its twin is the client before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn caps_and_class_l_hold_for_a_js_listener() {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let listeners = ListenerSettings { max_connections: 1, ..ListenerSettings::default() };
    let server = InProcess::start(app.path(), data.path(), &[BIND_HELLO], listeners).await;
    let handle = server.handle();
    let mut ended = handle.ended();
    let port = server.port();

    let mut first = Client::connect(port).await;
    assert_eq!(first.line().await.as_deref(), Some("HELLO 127.0.0.1"));
    refused(port).await;
    let counts = server.counts();
    assert_eq!((counts.refused_open, counts.refused_peer, counts.accepted), (1, 0, 1), "{counts:?}");
    assert_eq!(handle.connects(), 1, "the server code saw no call for the refused client");
    greet_and_quit(&server, &mut first, &mut ended, 1).await;

    let mut again = Client::connect(port).await;
    assert_eq!(again.line().await.as_deref(), Some("HELLO 127.0.0.1"), "a new client gets a place after the first closed");
    greet_and_quit(&server, &mut again, &mut ended, 2).await;
    assert_eq!(handle.connects(), 2);

    // Class L counts each connection that the caps admitted: spend the rest of the budget of the address.
    let throttle = server.throttle();
    for _ in 0..600 {
        let _ = throttle.check(LimitClass::L, &loopback_key());
    }
    assert!(throttle.check(LimitClass::L, &loopback_key()).is_err(), "the budget of class L is spent");
    refused(port).await;
    let counts = server.counts();
    assert_eq!((counts.refused_throttle, counts.refused_open, counts.accepted), (1, 1, 2), "{counts:?}");
    assert_eq!(handle.connects(), 2, "the server code saw no call for the throttled client");
    server.stop().await;
}

/// N8, the cap of one address: with `listeners.maxConnectionsPerAddress` 1, a second client of the address is refused
/// with no byte and no call; the twin: after the first client closes, a new one gets `HELLO`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_address_cap_holds_for_a_js_listener() {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let listeners = ListenerSettings { max_per_address: 1, ..ListenerSettings::default() };
    let server = InProcess::start(app.path(), data.path(), &[BIND_HELLO], listeners).await;
    let handle = server.handle();
    let mut ended = handle.ended();
    let port = server.port();

    let mut first = Client::connect(port).await;
    assert_eq!(first.line().await.as_deref(), Some("HELLO 127.0.0.1"));
    refused(port).await;
    let counts = server.counts();
    assert_eq!((counts.refused_peer, counts.refused_open, counts.accepted), (1, 0, 1), "{counts:?}");
    assert_eq!(handle.connects(), 1, "the server code saw no call for the refused client");
    greet_and_quit(&server, &mut first, &mut ended, 1).await;

    let mut again = Client::connect(port).await;
    assert_eq!(again.line().await.as_deref(), Some("HELLO 127.0.0.1"), "a new client gets a place after the first closed");
    greet_and_quit(&server, &mut again, &mut ended, 2).await;
    server.stop().await;
}

/// Spec 8.10 (over plan ruling 22): one cap counts the connections of all JS listeners together. With `listeners`
/// giving the cap 1, a connection to `notes.second` while one to `notes.hello` is open is refused with no byte, and its
/// twin, after the first closed, gets `SECOND`. `refused` gives the refusals of the open cap and of the address cap.
async fn one_cap_for_all_names(listeners: ListenerSettings, refused_counts: (u64, u64)) {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let server = InProcess::start(app.path(), data.path(), &[BIND_HELLO, BIND_SECOND], listeners).await;
    let handle = server.handle();
    let mut ended = handle.ended();
    let second = port_in(&server.ready, "notes.second");

    let mut first = Client::connect(server.port()).await;
    assert_eq!(first.line().await.as_deref(), Some("HELLO 127.0.0.1"));
    refused(second).await;
    let counts = server.counts();
    assert_eq!((counts.refused_open, counts.refused_peer, counts.accepted), (refused_counts.0, refused_counts.1, 1), "{counts:?}");
    assert_eq!(handle.connects(), 1, "the server code saw no call for the refused client");
    greet_and_quit(&server, &mut first, &mut ended, 1).await;

    let mut again = Client::connect(second).await;
    assert_eq!(again.line().await.as_deref(), Some("SECOND"), "the second name gets the place after the first closed");
    assert_eq!(handle.connects(), 2);
    drop(again);
    server.stop().await;
}

/// `listeners.maxConnections` 1 holds for two JS names together.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_open_cap_is_one_for_all_js_listeners() {
    one_cap_for_all_names(ListenerSettings { max_connections: 1, ..ListenerSettings::default() }, (1, 0)).await;
}

/// `listeners.maxConnectionsPerAddress` 1 holds for two JS names together.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_address_cap_is_one_for_all_js_listeners() {
    one_cap_for_all_names(ListenerSettings { max_per_address: 1, ..ListenerSettings::default() }, (0, 1)).await;
}

/// A server process for the tests of the swap: its log is JSON on stderr, and a thread sends each line.
struct Swapping {
    server: Server,
    ready: Value,
    lines: std::sync::mpsc::Receiver<Value>,
    /// Each line that the test read from `lines`.
    seen: Vec<Value>,
}

impl Swapping {
    /// `ferrobase serve` of `app` with the binds `binds`, and its ready line.
    fn start(app: &Path, data: &Path, binds: &[&str]) -> Swapping {
        let mut args = listen_args(binds);
        args.extend(["--log-format".to_owned(), "json".to_owned()]);
        let mut command = serve_command(app, data, "0", &as_strs(&args), "ferrobase=info");
        let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let stderr = BufReader::new(child.stderr.take().unwrap());
        let (sent, lines) = std::sync::mpsc::channel();
        ferrobase_log::spawn_thread(move || {
            for line in stderr.lines() {
                let Ok(line) = line else { break };
                if let Ok(value) = serde_json::from_str::<Value>(&line)
                    && sent.send(value).is_err()
                {
                    break;
                }
            }
        });
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let Ok(ready) = serde_json::from_str::<Value>(&line) else {
            drop(child.kill());
            panic!("no ready line: {line:?}");
        };
        assert_eq!(ready["event"], "ready", "{ready}");
        let url = ready["url"].as_str().unwrap().to_owned();
        Swapping { server: Server { child, url }, ready, lines, seen: Vec::new() }
    }

    fn port(&self, name: &str) -> u16 {
        port_in(&self.ready, name)
    }

    /// The next line whose `event` is one of `names`. `HANG_GUARD` is a failure path only.
    fn next_event(&mut self, names: &[&str]) -> Value {
        loop {
            let line = self.lines.recv_timeout(HANG_GUARD).unwrap_or_else(|error| panic!("no event {names:?}: {error}"));
            self.seen.push(line.clone());
            if names.iter().any(|name| line["fields"]["event"] == *name) {
                return line;
            }
        }
    }

    /// The swap: the code of `tests/fixtures/listeners/swapped` replaces the code of `notes` in `app`, then a `SIGHUP`;
    /// the wait ends at the line `reloaded`. A swap is never refused because of listeners (ruling 26).
    fn swap(&mut self, app: &Path) {
        let swapped = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/listeners/swapped/index.ts");
        std::fs::copy(swapped, app.join("packages/notes/server/index.ts")).unwrap();
        let pid = nix::unistd::Pid::from_raw(i32::try_from(self.server.child.id()).unwrap());
        nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGHUP).unwrap();
        let event = self.next_event(&["reloaded", "reload_failed", "reload_operation", "base_set_refused", "peers_changed"]);
        assert_eq!(event["fields"]["event"], "reloaded", "{event}");
    }

    /// Stops the server in order (SIGTERM), and gives each line of its log.
    fn stop(self) -> Vec<Value> {
        let Swapping { server, lines, mut seen, .. } = self;
        drop(server);
        seen.extend(lines.iter());
        assert!(!seen.is_empty(), "the log has lines");
        seen
    }
}

/// The lines of `log` with the event `event`.
fn events<'a>(log: &'a [Value], event: &str) -> Vec<&'a Value> {
    log.iter().filter(|line| line["fields"]["event"] == event).collect()
}

/// W1 (spec test 10, spec 8.9, ruling 25): at the swap, an idle connection of the old code gets the close reply and the
/// end of the stream at once; a connection whose call the gate holds gets the rest of its call (`RELEASED`) when a
/// connection of the new code opens the gate, and then the close reply.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn swap_closes_idle_at_once_and_busy_after_its_call() {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let mut server = Swapping::start(app.path(), data.path(), &[BIND_HELLO]);
    let port = server.port(HELLO);
    let mut idle = Client::connect(port).await;
    assert_eq!(idle.line().await.as_deref(), Some("HELLO 127.0.0.1"));
    let mut busy = Client::connect(port).await;
    assert_eq!(busy.line().await.as_deref(), Some("HELLO 127.0.0.1"));
    busy.send("HOLD").await;
    assert_eq!(busy.line().await.as_deref(), Some("HOLDING"), "the call runs and the gate holds it");

    server.swap(app.path());
    assert_eq!(idle.line().await.as_deref(), Some("BYE closing"), "the idle connection gets the close reply at the swap");
    assert_eq!(idle.rest().await, b"", "then the end of the stream");

    // The busy connection is still open: its call gets the rest of its output after the gate opens, before the reply.
    let mut opener = Client::connect(port).await;
    assert_eq!(opener.line().await.as_deref(), Some("HELLO2 127.0.0.1"));
    opener.send("OPEN").await;
    assert_eq!(opener.line().await.as_deref(), Some("OPENED"));
    assert_eq!(busy.line().await.as_deref(), Some("RELEASED"), "the swap did not cut the call");
    assert_eq!(busy.line().await.as_deref(), Some("BYE closing"), "the busy connection closes when its call ends");
    assert_eq!(busy.rest().await, b"");
    opener.send("QUIT").await;
    assert_eq!(opener.line().await.as_deref(), Some("BYE"));
    let log = server.stop();
    assert_eq!(events(&log, "reloaded").len(), 1);
}

/// W2 (spec test 10): a connection made after the swap runs the new code (its greeting is `HELLO2`, the twin before the
/// swap reads `HELLO`), and the swap does not close it: `QUIT` gets the `BYE` of the code, not the close reply.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_connection_runs_the_new_code() {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let mut server = Swapping::start(app.path(), data.path(), &[BIND_HELLO]);
    let port = server.port(HELLO);
    let mut before = Client::connect(port).await;
    assert_eq!(before.line().await.as_deref(), Some("HELLO 127.0.0.1"));
    before.send("QUIT").await;
    assert_eq!(before.line().await.as_deref(), Some("BYE"));

    server.swap(app.path());
    let mut after = Client::connect(port).await;
    assert_eq!(after.line().await.as_deref(), Some("HELLO2 127.0.0.1"), "the new code greets");
    after.send("PING").await;
    assert_eq!(after.line().await.as_deref(), Some("OK"), "a frame of the new code");
    after.send("QUIT").await;
    assert_eq!(after.line().await.as_deref(), Some("BYE"), "the connection of the new code stays open after its calls");
    assert_eq!(after.rest().await, b"");
    server.stop();
}

/// W3 (spec test 10, ruling 26): a bound listener that the new code drops keeps its socket: an open connection closes
/// at the swap, and each new connection reads the end of the stream with no byte. The log has one `warn` line
/// `listener_not_defined` for it, at the swap, and none for each connection. The twin: before the swap, a connection
/// gets `SECOND`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_listener_closes_new_connections() {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let mut server = Swapping::start(app.path(), data.path(), &[BIND_HELLO, BIND_SECOND]);
    let second = server.port("notes.second");
    let mut open = Client::connect(second).await;
    assert_eq!(open.line().await.as_deref(), Some("SECOND"), "the twin: the old code defines the listener");

    server.swap(app.path());
    assert_eq!(open.rest().await, b"", "the open connection of the old code closes at the swap");
    for _ in 0..2 {
        let mut client = Client::connect(second).await;
        assert_eq!(client.rest().await, b"", "a new connection of a dropped listener gets no byte");
    }
    let mut hello = Client::connect(server.port(HELLO)).await;
    assert_eq!(hello.line().await.as_deref(), Some("HELLO2 127.0.0.1"), "the other listener serves the new code");
    let log = server.stop();
    let lines = events(&log, "listener_not_defined");
    assert_eq!(lines.len(), 1, "one line at the swap: {lines:?}");
    assert_eq!((&lines[0]["level"], &lines[0]["fields"]["listener"]), (&json!("WARN"), &json!("notes.second")), "{}", lines[0]);
}

/// W4 (spec 8.9, ruling 26): a listener that the new code adds is not bound until a restart: the log has one `warn` line
/// `listener_not_bound` for it at the swap, and a dropped listener that has no bind gives no `listener_not_defined`. The
/// twin: a restart with a bind of the name serves it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_added_listener_is_not_bound() {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let mut server = Swapping::start(app.path(), data.path(), &[BIND_HELLO]);
    assert!(server.ready["listeners"].get("notes.third").is_none(), "{}", server.ready);
    server.swap(app.path());
    let mut hello = Client::connect(server.port(HELLO)).await;
    assert_eq!(hello.line().await.as_deref(), Some("HELLO2 127.0.0.1"));
    let log = server.stop();
    let lines = events(&log, "listener_not_bound");
    assert_eq!(lines.len(), 1, "one line at the swap: {lines:?}");
    assert_eq!((&lines[0]["level"], &lines[0]["fields"]["listener"]), (&json!("WARN"), &json!("notes.third")), "{}", lines[0]);
    assert!(events(&log, "listener_not_defined").is_empty(), "notes.second has no bind: {log:?}");

    let restarted = Swapping::start(app.path(), data.path(), &[BIND_HELLO, "notes.third=127.0.0.1:0/plain"]);
    let mut third = Client::connect(restarted.port("notes.third")).await;
    assert_eq!(third.line().await.as_deref(), Some("THIRD"), "the twin: after a restart the new listener is bound");
    let log = restarted.stop();
    assert!(events(&log, "listener_not_bound").is_empty());
}

/// The app of the fixture with the Rust package `fbtest` too.
fn app_with_fbtest() -> tempfile::TempDir {
    let app = app();
    std::fs::write(app.path().join("package.json"), json!({"ferrobase": {"packages": ["fbtest"]}}).to_string()).unwrap();
    app
}

/// `ferrobase test-server` of `app` with `more` arguments, the log `log`, and the token of `fbtest` (so that the package is
/// active). Its stdin is a pipe that the test holds: the server stops at the end of its stdin.
fn test_server_command(app: &Path, more: &[&str], log: &str) -> Command {
    let mut command = ferrobase(&["test-server", "--app", app.to_str().unwrap()]);
    command.args(more).env("RUST_LOG", log).env("FERROBASE_PKG_FBTEST_TOKEN", "t1").stdin(Stdio::piped());
    command
}

/// The names of the listeners of a ready line, sorted.
fn listener_names(ready: &Value) -> Vec<String> {
    let mut names: Vec<String> = ready["listeners"].as_object().map_or_default(|listeners| listeners.keys().cloned().collect());
    names.sort();
    names
}

/// The keys of a JSON object, as a set.
fn keys_of(value: &Value) -> std::collections::BTreeSet<String> {
    value.as_object().unwrap_or_else(|| panic!("not an object: {value}")).keys().cloned().collect()
}

/// Ruling 26 of plan test-e2e: the `--help` of `test-server` names each field of its ready line. The quoted names of
/// the help text are the keys of the ready lines of this fixture (JS listeners) and of the seed fixture (a seed with no
/// superuser), and the keys of its `seed`.
#[test]
fn the_help_of_test_server_names_the_fields_of_the_ready_line() {
    let output = ferrobase(&["test-server", "--help"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let help = String::from_utf8(output.stdout).unwrap();
    let named: std::collections::BTreeSet<String> = help
        .split('"')
        .skip(1)
        .step_by(2)
        .filter(|word| !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric()) && *word != "ready")
        .map(String::from)
        .collect();
    let (listening_app, seeded_app) = (app(), common::seed::fixture_app());
    let listening = Logged::start(test_server_command(listening_app.path(), &[], "ferrobase=info"));
    let seeded = Logged::start(test_server_command(seeded_app.path(), &[], "ferrobase=info"));
    let mut keys = keys_of(&listening.ready);
    keys.extend(keys_of(&seeded.ready));
    keys.extend(keys_of(&seeded.ready["seed"]));
    listening.stop();
    seeded.stop();
    assert_eq!(named, keys, "{help}");
}

/// T12 (plan 3c-2, ruling 5; spec 8.13): `test-server` with no `listeners.bind` binds each JS listener of the bundle on
/// `127.0.0.1` with a free port, and its ready line has each one; the Rust listener `fbtest.greet` of an active package
/// has no value, so it is not bound. The twin: with `--listen` it is bound, a `--listen` of a JS name wins over its
/// default (no second bind), and a flag of a limit reaches the listeners (`--listeners-max-connections 1` refuses a
/// second connection with no byte).
#[test]
fn test_server_binds_each_js_listener() {
    let app = app_with_fbtest();
    let server = Logged::start(test_server_command(app.path(), &[], "ferrobase=info"));
    assert_eq!(listener_names(&server.ready), ["notes.hello", "notes.second"], "{}", server.ready);
    let (hello, second) = (server.port(HELLO), server.port("notes.second"));
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let mut client = Client::connect(hello).await;
        assert_eq!(client.line().await.as_deref(), Some("HELLO 127.0.0.1"));
        let mut client = Client::connect(second).await;
        assert_eq!(client.line().await.as_deref(), Some("SECOND"));
    });
    let log = server.stop();
    assert_eq!(log.lines().filter(|line| line.contains("listener_bound")).count(), 2, "{log}");

    let args = listen_args(&["fbtest.greet=127.0.0.1:0/plain", BIND_HELLO]);
    let mut more = as_strs(&args);
    more.extend(["--listeners-max-connections", "1"]);
    let server = Logged::start(test_server_command(app.path(), &more, "ferrobase=info"));
    assert_eq!(listener_names(&server.ready), ["fbtest.greet", "notes.hello", "notes.second"], "{}", server.ready);
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let mut greet = Client::connect(server.port("fbtest.greet")).await;
        assert_eq!(greet.line().await.as_deref(), Some("hello"), "the Rust package serves its bound listener");
        let mut client = Client::connect(server.port(HELLO)).await;
        assert_eq!(client.line().await.as_deref(), Some("HELLO 127.0.0.1"));
        refused(server.port("notes.second")).await;
    });
    let log = server.stop();
    assert_eq!(log.lines().filter(|line| line.contains("listener_bound")).count(), 3, "one bind for each name: {log}");
}

/// Ruling 1d of plan test-e2e: after `/_test/reset` the JS listeners of `test-server` are bound on the ports of the first
/// ready line, so a client that holds a listener address reaches the new instance.
#[test]
fn a_reset_of_the_test_server_keeps_the_ports_of_its_listeners() {
    let app = app();
    let server = Logged::start(test_server_command(app.path(), &[], "ferrobase=info"));
    let (hello, second) = (server.port(HELLO), server.port("notes.second"));
    let answer = control_post(&server.server.url, &server.ready, "/_test/reset")
        .send_string("{}")
        .unwrap_or_else(|error| panic!("/_test/reset: {error}"));
    assert_eq!(answer.status(), 200);
    // The app has no seed, and no superuser: the answer has the setup token of the new database only (ruling 4).
    let answer = serde_json::from_str::<Value>(&answer.into_string().unwrap()).unwrap();
    let keys: Vec<&String> = answer.as_object().map_or_default(|fields| fields.keys().collect());
    assert_eq!(keys, ["setupToken"], "{answer}");
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        for (name, port) in [(HELLO, hello), ("notes.second", second)] {
            let open = tokio::net::TcpStream::connect(("127.0.0.1", port)).await;
            assert!(open.is_ok(), "{name} listens on its first port {port} after the reset: {open:?}");
        }
        let mut client = Client::connect(hello).await;
        assert_eq!(client.line().await.as_deref(), Some("HELLO 127.0.0.1"), "notes.hello on its first port");
        let mut client = Client::connect(second).await;
        assert_eq!(client.line().await.as_deref(), Some("SECOND"), "notes.second on its first port");
    });
    server.stop();
}

/// Ruling 3b of plan test-e2e: a stop of `test-server` ends while a request cannot end. `GET /api/fbtest/hang` never
/// answers and holds the slot (the test waits for its log line `fbtest_hang_begun`); the stop closes the instance, waits
/// for that request at most `STOP_LIMIT`, logs `stop_requests_running`, and goes on, so the process ends and removes its
/// directories. `HANG_GUARD` bounds the stop.
#[test]
fn a_stop_of_the_test_server_ends_while_a_request_cannot_end() {
    let app = app_with_fbtest();
    let tmp = ferrobase_testlog::private_tempdir();
    let mut command = test_server_command(app.path(), &[], "ferrobase=info,ferrobase_pkg_fbtest=info");
    command.env("TMPDIR", tmp.path());
    let server = Lines::start(command);
    let hang_url = format!("{}/api/fbtest/hang", server.server.url);
    // The answer does not matter: the end of the process ends the connection. HANG_GUARD bounds the request, so that the
    // join below cannot hang on a connection that stays open.
    let agent = ureq::AgentBuilder::new().timeout(HANG_GUARD).build();
    let hang = ferrobase_log::spawn_thread(move || drop(agent.get(&hang_url).call()));
    server.lines_until(&["fbtest_hang_begun"]);
    let (status, log) = server.stop_with_status();
    assert!(status.success(), "the stop ends in order: {status}\n{log}");
    assert!(log.contains("stop_requests_running"), "{log}");
    assert!(std::fs::read_dir(tmp.path()).unwrap().next().is_none(), "the directories of the test server are removed");
    hang.join().unwrap();
}

/// Item E of the Task 5 review (concern 2): a request that the slot forwards holds the slot until its handler ends, also
/// when its client goes away. `GET /api/fbtest/hang` cannot end on its own; its client sends it, sees it begin
/// (the log line `fbtest_hang_begun`) and closes the connection. A reset then waits (`reset_waits`): the old instance is
/// not closed, so its listener `greet` answers, and that connection is the seam that ends the hang
/// (`fbtest_hang_ended`). Only after that does the reset close the old instance (`reset_closes`) and answer 200. A
/// forward that let the hang go with its client would drop it (`fbtest_hang_dropped`) and close the instance under it.
#[test]
fn a_reset_waits_for_a_request_whose_client_went_away() {
    use std::io::Write as _;
    let app = app_with_fbtest();
    let args = listen_args(&["fbtest.greet=127.0.0.1:0/plain"]);
    let server = Lines::start(test_server_command(app.path(), &as_strs(&args), "ferrobase=info,ferrobase_pkg_fbtest=info"));
    let url = server.server.url.clone();
    let port: u16 = url.rsplit(':').next().unwrap().parse().unwrap();
    let mut client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    client.write_all(format!("GET /api/fbtest/hang HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes()).unwrap();
    server.lines_until(&["fbtest_hang_begun"]);
    drop(client);

    let request = control_post(&url, &server.ready, "/_test/reset");
    let reset = ferrobase_log::spawn_thread(move || match request.send_string("{}") {
        Ok(response) | Err(ureq::Error::Status(_, response)) => (response.status(), response.into_string().unwrap_or_default()),
        Err(error) => (0, error.to_string()),
    });
    let before = server.lines_until(&["reset_waits"]);
    assert!(!before.iter().any(|line| line.contains("fbtest_hang_dropped")), "{before:#?}");
    let greet = port_in(&server.ready, "fbtest.greet");
    let greeting = std::net::TcpStream::connect(("127.0.0.1", greet)).map(|stream| {
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(stream), &mut line).map(|_| line)
    });
    assert!(
        matches!(&greeting, Ok(Ok(line)) if !line.is_empty()),
        "the listener of the old instance answers while the reset waits: {greeting:?}"
    );
    let lines = server.lines_until(&["fbtest_hang_ended", "fbtest_hang_dropped", "reset_closes"]);
    let last = lines.last().unwrap();
    assert!(last.contains("fbtest_hang_ended"), "the hang ends by its seam before the reset closes its instance: {lines:#?}");
    let lines = server.lines_until(&["reset_closes"]);
    assert!(!lines.iter().any(|line| line.contains("fbtest_hang_dropped")), "{lines:#?}");
    let (status, body) = reset.join().unwrap();
    assert_eq!(status, 200, "{body}");
}

/// Ruling 4 for `test-server`: a bad value of a flag of the listeners stops the start with its code and its key (a name
/// that the bundle does not define, a limit out of range). The twin is the second server of T12.
#[test]
fn test_server_refuses_a_bad_listener_flag() {
    let app = app();
    for (args, wanted) in [
        (vec!["--listen", "notes.nope=127.0.0.1:0/plain"], ["listener_unknown", "listeners.bind"]),
        (vec!["--listeners-max-connections", "0"], ["listeners.maxConnections", "must be a whole number"]),
        // The client gives each listener the host 127.0.0.1: another loopback address is refused (the twin is the
        // `--listen notes.hello=127.0.0.1:0/plain` of T12).
        (vec!["--listen", "notes.hello=[::1]:0/plain"], ["on 127.0.0.1 only", "key listeners.bind, value notes.hello=[::1]:0/plain"]),
    ] {
        let output = exit_output(&mut test_server_command(app.path(), &args, "ferrobase=info"));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?}: {stderr}");
        for text in wanted {
            assert!(stderr.contains(text), "{args:?}: no {text}: {stderr}");
        }
    }
}

/// A server process whose stderr a thread sends line by line, with its ready line.
struct Lines {
    server: Server,
    ready: Value,
    lines: std::sync::mpsc::Receiver<String>,
}

impl Lines {
    fn start(mut command: Command) -> Lines {
        let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let stderr = BufReader::new(child.stderr.take().unwrap());
        let (sent, lines) = std::sync::mpsc::channel();
        ferrobase_log::spawn_thread(move || {
            for line in stderr.lines() {
                let Ok(line) = line else { break };
                if sent.send(line).is_err() {
                    break;
                }
            }
        });
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let Ok(ready) = serde_json::from_str::<Value>(&line) else {
            drop(child.kill());
            panic!("no ready line: {line:?}");
        };
        assert_eq!(ready["event"], "ready", "{ready}");
        let url = ready["url"].as_str().unwrap().to_owned();
        Lines { server: Server { child, url }, ready, lines }
    }

    /// Waits for the next line that holds `text`. `HANG_GUARD` is a failure path only.
    fn wait_for(&self, text: &str) -> String {
        loop {
            let line = self.lines.recv_timeout(HANG_GUARD).unwrap_or_else(|error| panic!("no line with {text:?}: {error}"));
            if line.contains(text) {
                return line;
            }
        }
    }

    /// The lines up to the next line that holds one of `texts`, that line last. `HANG_GUARD` is a failure path only.
    fn lines_until(&self, texts: &[&str]) -> Vec<String> {
        let mut lines = Vec::new();
        loop {
            let line = self.lines.recv_timeout(HANG_GUARD).unwrap_or_else(|error| panic!("no line with {texts:?}: {error}\n{lines:#?}"));
            let found = texts.iter().any(|text| line.contains(text));
            lines.push(line);
            if found {
                return lines;
            }
        }
    }

    /// Stops the server in order (SIGTERM) and gives its exit status and the lines that it wrote after the ones already
    /// read. The wait for the exit and for the end of stderr fails the test at `HANG_GUARD`.
    fn stop_with_status(mut self) -> (std::process::ExitStatus, String) {
        let pid = nix::unistd::Pid::from_raw(i32::try_from(self.server.child.id()).unwrap());
        nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM).unwrap();
        let status = common::wait_guarded(&mut self.server.child).unwrap_or_else(|message| panic!("{message}"));
        // The child has ended: the drop of `Server` sees it and sends nothing.
        drop(self.server);
        let mut log = String::new();
        loop {
            match self.lines.recv_timeout(HANG_GUARD) {
                Ok(line) => {
                    log.push_str(&line);
                    log.push('\n');
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(error) => panic!("stderr did not end: {error}\n{log}"),
            }
        }
        (status, log)
    }

    /// `POST /_test/clock`: the shifted clock moves forward by `ms`.
    fn advance(&self, ms: u64) {
        let response = control_post(&self.server.url, &self.ready, "/_test/clock")
            .send_string(&json!({"advanceMs": ms}).to_string())
            .unwrap_or_else(|error| panic!("the clock: {error}"));
        assert_eq!(response.status(), 200);
    }
}

/// The `trace` line of a framed connection that waits for its next frame: the idle limit runs from the end of the last
/// call, which came before it.
const WAITS: &str = "a framed connection waits for a frame";

/// The idle limit of `notes.hello` (it gives no `idleMs`: the default, 5 minutes).
const HELLO_IDLE_MS: u64 = 5 * 60 * 1000;

/// T13 (spec test 13, spec 8.13, ruling 17; fact B4): in `test-server` the idle limit runs on the shifted clock. After the
/// clock moves half of `idleMs`, a frame still gets its answer (the twin: the connection stays open); after it moves
/// `idleMs` past the end of that call, the peer reads the close reply and the end of the stream. Each move comes after the
/// line that says the connection waits, so the idle limit runs from a time before the move.
#[test]
fn clock_advance_closes_an_idle_connection() {
    let app = app();
    let server = Lines::start(test_server_command(app.path(), &[], "ferrobase=info,ferrobase_listen=trace"));
    let port = port_in(&server.ready, HELLO);
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let mut client = Client::connect(port).await;
        assert_eq!(client.line().await.as_deref(), Some("HELLO 127.0.0.1"));
        server.wait_for(WAITS);
        server.advance(HELLO_IDLE_MS / 2);
        client.send("PING").await;
        assert_eq!(client.line().await.as_deref(), Some("OK"), "less than idleMs: the connection stays open");
        server.wait_for(WAITS);
        server.advance(HELLO_IDLE_MS);
        assert_eq!(client.line().await.as_deref(), Some("BYE closing"), "past idleMs: the close reply");
        assert_eq!(client.rest().await, b"", "then the end of the stream");
    });
    server.wait_for("listener_idle");
}

/// The manifest of `notes` in the dev fixture, with the grant of its two listeners.
const DEV_MANIFEST: &str = "export default { name: 'notes', version: '1.0.0', description: 'Test package notes', peerVersions: { ferrobase: '*' }, server: 'server/index.ts', capabilities: { listen: ['hello', 'second'] } }\n";

/// The code of `notes` in the dev fixture before the change: `notes.hello` greets with `V1`.
const DEV_V1: &str = "import { listeners } from 'ferrobase:server'\n\nlisteners.define('notes.hello', {\n    port: 7070,\n    closeReply: 'BYE closing\\r\\n',\n    async onConnect(ctx) {\n        await ctx.write('V1\\r\\n')\n    },\n    onFrame() {},\n})\n";

/// The code after the change: `notes.hello` greets with `V2`, and `notes.second` is new.
const DEV_V2: &str = "import { listeners } from 'ferrobase:server'\n\nlisteners.define('notes.hello', {\n    port: 7070,\n    closeReply: 'BYE closing\\r\\n',\n    async onConnect(ctx) {\n        await ctx.write('V2\\r\\n')\n    },\n    onFrame() {},\n})\n\nlisteners.define('notes.second', {\n    port: 7071,\n    async onConnect(ctx) {\n        await ctx.write('SECOND\\r\\n')\n    },\n    onFrame() {},\n})\n";

/// The port of the listener `name` that the `dev` session holds, or `None`.
fn dev_port(h: &dev::Harness, name: &str) -> Option<u16> {
    h.listeners.lock().unwrap().ports().get(name).copied()
}

/// The state of the next `backend` event of the session; the events before it are skipped.
async fn backend_state(h: &mut dev::Harness) -> ferrobase::dev::events::BackendState {
    loop {
        if let ferrobase::dev::events::Event::Backend { state, .. } = h.event().await {
            return state;
        }
    }
}

/// T14 (plan 3c-2, ruling 5; spec 8.13): `dev` binds the JS listener of the bundle with no value, on a free loopback
/// port. A change of the code restarts the backend: the connection of the old code gets the close reply, the session
/// keeps the socket (the same port, bound one time), the new code serves it, and a listener that the new code adds is
/// bound at that restart (so `dev` has no `listener_not_bound`). The twin of "added": before the change, `notes.second`
/// is not bound.
#[tokio::test]
async fn dev_binds_and_keeps_the_port_across_a_restart() {
    let capture = ferrobase_testlog::Capturing::start();
    let added = [("packages/notes/manifest.ts", DEV_MANIFEST), ("packages/notes/server/index.ts", DEV_V1)];
    let mut h = dev_session(&added).await;
    let port = dev_port(&h, HELLO).expect("dev binds the JS listener with no value");
    assert_eq!(dev_port(&h, "notes.second"), None, "the code defines no notes.second yet");
    let mut old = Client::connect(port).await;
    assert_eq!(old.line().await.as_deref(), Some("V1"));

    h.send_one(h.write("packages/notes/server/index.ts", DEV_V2));
    assert_eq!(backend_state(&mut h).await, ferrobase::dev::events::BackendState::Restarted);
    assert_eq!(old.line().await.as_deref(), Some("BYE closing"), "the restart closes the connection of the old code");
    assert_eq!(old.rest().await, b"");
    assert_eq!(dev_port(&h, HELLO), Some(port), "the restart keeps the socket");
    let mut new = Client::connect(port).await;
    assert_eq!(new.line().await.as_deref(), Some("V2"), "the new code serves the kept socket");
    let second = dev_port(&h, "notes.second").expect("a listener that the new code adds is bound at the restart");
    let mut added = Client::connect(second).await;
    assert_eq!(added.line().await.as_deref(), Some("SECOND"));
    drop((new, added));
    assert!(capture.named("listener_not_defined").is_empty(), "the change dropped no listener");

    // A change that drops `notes.second` is no refusal (spec 8.9): the restart keeps its socket, a new connection to it
    // closes with no byte, and the restart writes one `warn` line `listener_not_defined`.
    h.send_one(h.write("packages/notes/server/index.ts", DEV_V1));
    assert_eq!(backend_state(&mut h).await, ferrobase::dev::events::BackendState::Restarted);
    assert_eq!(dev_port(&h, "notes.second"), Some(second), "the dropped listener keeps its socket");
    let mut dropped = Client::connect(second).await;
    assert_eq!(dropped.rest().await, b"", "a connection of a dropped listener gets no byte");
    let mut hello = Client::connect(port).await;
    assert_eq!(hello.line().await.as_deref(), Some("V1"), "the other listener serves the new code");
    drop(hello);
    h.stop().await;
    let not_defined: Vec<(tracing::Level, Option<String>)> =
        capture.named("listener_not_defined").iter().map(|line| (line.level, line.field("listener").map(str::to_owned))).collect();
    assert_eq!(not_defined, [(tracing::Level::WARN, Some("notes.second".to_owned()))]);
    let bound: Vec<(String, Option<String>)> = capture
        .named("listener_bound")
        .iter()
        .filter_map(|line| Some((line.field("name")?.to_owned(), line.field("source").map(str::to_owned))))
        .collect();
    let default = Some("default".to_owned());
    assert_eq!(bound, [(HELLO.to_owned(), default.clone()), ("notes.second".to_owned(), default)], "each name is bound one time");
    assert!(capture.named("listener_not_bound").is_empty());
}

/// A `dev` session of the dev fixture with the files `added` and the settings `set` (as `--set`), which binds a default
/// for each JS listener (as `ferrobase dev` does).
async fn dev_session_with(added: &[(&str, &str)], set: &[(&str, &str)]) -> dev::Harness {
    dev_session_edited(added, set, |_| {}).await
}

/// [`dev_session_with`], and the options that `edit` changes.
async fn dev_session_edited(
    added: &[(&str, &str)],
    set: &[(&str, &str)],
    edit: impl FnOnce(&mut ferrobase::dev::session::SessionOptions),
) -> dev::Harness {
    let set: Vec<(String, String)> = set.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect();
    dev::Harness::start(&dev::repo().join("e2e/fixture-dev"), added, |options| {
        options.settings.js_listener_defaults = true;
        options.settings.auth.set.extend(set);
        edit(options);
    })
    .await
}

/// [`dev_session_with`] with no settings.
async fn dev_session(added: &[(&str, &str)]) -> dev::Harness {
    dev_session_with(added, &[]).await
}

/// The bytes of the output of one `GO` of [`DEV_BUSY`]: more than the output buffer (256 KiB) and the socket buffers of
/// the loopback hold, so the call waits on the peer until the test reads.
const BUSY_BYTES: usize = 16 * 1024 * 1024;

/// The code of `notes` for the tests of a busy call: `notes.hello` greets with `V1`; `GO` writes `START`, a line of
/// `BUSY_BYTES` bytes `x`, and `END`.
const DEV_BUSY: &str = "import { listeners } from 'ferrobase:server'\n\nlisteners.define('notes.hello', {\n    port: 7070,\n    closeReply: 'BYE closing\\r\\n',\n    async onConnect(ctx) {\n        await ctx.write('V1\\r\\n')\n    },\n    async onFrame(frame, ctx) {\n        await ctx.write('START\\r\\n')\n        for (let i = 0; i < 16; i++) await ctx.write('x'.repeat(1024 * 1024))\n        await ctx.write('\\r\\nEND\\r\\n')\n    },\n})\n";

/// A `dev` session with [`DEV_BUSY`], one idle connection, and one connection whose call waits on the peer (it read
/// `START` and nothing more); `set` are settings of the session.
///
/// The limits of the pool are held (`--test-held-limits`), and the turn limit is 1 ms: no turn limit and no call limit
/// ends by real time, and a turn limit that real time could end would cut the call every time. Each write of `x`
/// encodes 1 MiB of text in one turn. The encode is native now (`native.utf8Encode`), but the held limits stay: when the
/// encode was a JS loop, a slow host that also built the change cut that turn with the default turn limit (1 s), and the
/// peer read no byte of the output (CI job 156547833384). The test must not depend on the time of a turn.
async fn busy_session(set: &[(&str, &str)]) -> (dev::Harness, Client, Client) {
    let added = [("packages/notes/manifest.ts", DEV_MANIFEST), ("packages/notes/server/index.ts", DEV_BUSY)];
    let h = dev_session_edited(&added, set, |options| {
        options.settings.test.held_limits = true;
        options.settings.server_code.shared_turn_limit = std::time::Duration::from_millis(1);
    })
    .await;
    let port = dev_port(&h, HELLO).expect("dev binds the JS listener");
    let mut idle = Client::connect(port).await;
    assert_eq!(idle.line().await.as_deref(), Some("V1"));
    let mut busy = Client::connect(port).await;
    assert_eq!(busy.line().await.as_deref(), Some("V1"));
    busy.send("GO").await;
    assert_eq!(busy.line().await.as_deref(), Some("START"), "the call runs and waits on the peer");
    (h, idle, busy)
}

/// The lines of `client` up to the end of the stream.
async fn all_lines(client: &mut Client) -> Vec<String> {
    let mut lines = Vec::new();
    while let Some(line) = client.line().await {
        lines.push(line);
    }
    lines
}

/// Item 1 of the review of Task 8 (spec 8.13: "a swap of dev follows section 8.9"): at a restart of `dev`, the idle
/// connection gets the close reply at once; the busy one gets the whole output of its call, then the close reply. The
/// idle one reads its reply before the test reads the busy one, so the swap reached the busy call while it was busy.
///
/// No limit ends by real time while the call runs: the limits of the pool are held ([`busy_session`]), and the test takes
/// the bound of the wait of the restart from the clock. The call limit is 1 ms, so the bound of the wait (the smaller of
/// it and `SWAP_LIMIT`) would cut the call every time if real time could end it.
#[tokio::test]
async fn a_dev_restart_lets_a_busy_call_end() {
    let capture = ferrobase_testlog::Capturing::start();
    let (mut h, mut idle, mut busy) = busy_session(&[("listeners.callLimitMs", "1")]).await;
    h.hooks.take_listener_cut();
    h.send_one(h.write("packages/notes/server/index.ts", DEV_V1));
    assert_eq!(idle.line().await.as_deref(), Some("BYE closing"), "the idle connection gets the close reply at once");
    assert_eq!(idle.rest().await, b"");
    let lines = all_lines(&mut busy).await;
    let shape: Vec<(usize, bool)> = lines.iter().map(|line| (line.len(), line.bytes().all(|byte| byte == b'x'))).collect();
    assert_eq!(shape, [(BUSY_BYTES, true), (3, false), (11, false)], "the whole output of the call, then the reply");
    assert_eq!(lines[1..], ["END", "BYE closing"]);
    assert!(capture.named("listener_call_failed").is_empty(), "no limit cut the call");
    assert!(capture.named("listeners_cut").is_empty(), "the wait of the restart ended with the call");
    assert_eq!(backend_state(&mut h).await, ferrobase::dev::events::BackendState::Restarted);
    h.stop().await;
}

/// The twin of item 1: the final stop of `dev` (not a restart) is the stop of spec 8.9: the busy call is cut, so the
/// peer reads no `END`, and the close reply comes after a part of the output.
#[tokio::test]
async fn the_final_stop_of_dev_cuts_a_busy_call() {
    let (h, mut idle, mut busy) = busy_session(&[]).await;
    let read = async {
        assert_eq!(idle.line().await.as_deref(), Some("BYE closing"), "the stop reaches the idle connection");
        all_lines(&mut busy).await
    };
    let (_, lines) = tokio::join!(h.stop(), read);
    assert!(!lines.iter().any(|line| line == "END"), "the stop cut the call");
    let last = lines.last().expect("the busy connection read a line");
    assert!(last.ends_with("BYE closing") && last.len() < BUSY_BYTES, "a part of the output, then the reply: {} bytes", last.len());
}

/// Fix round 2, F4 (spec 8.9: a restart is never refused because of listeners): with `listeners.callLimitMs` 600000
/// (10 minutes, above the stop limit of 30 s), a restart while a call waits on the peer still completes. The wait of the
/// restart for the call is bounded by the smaller of `callLimitMs` and `SWAP_LIMIT`; the test ends it with the hook
/// `fire_listener_cut` (no real time passes). The call is cut: the peer reads no `END`, a part of the output and the close
/// reply, and the backend restarts. The twin is `a_dev_restart_lets_a_busy_call_end` (the call ends in the wait).
#[tokio::test]
async fn a_dev_restart_cuts_a_call_that_outlasts_its_wait() {
    let (mut h, mut idle, mut busy) = busy_session(&[("listeners.callLimitMs", "600000")]).await;
    h.send_one(h.write("packages/notes/server/index.ts", DEV_V1));
    assert_eq!(idle.line().await.as_deref(), Some("BYE closing"), "the swap reached the connections");
    assert_eq!(idle.rest().await, b"");
    h.hooks.fire_listener_cut();
    let lines = all_lines(&mut busy).await;
    assert!(!lines.iter().any(|line| line == "END"), "the call was cut");
    let last = lines.last().expect("the busy connection read a line");
    assert!(last.ends_with("BYE closing") && last.len() < BUSY_BYTES, "a part of the output, then the reply: {} bytes", last.len());
    assert_eq!(backend_state(&mut h).await, ferrobase::dev::events::BackendState::Restarted, "the restart goes on");
    h.stop().await;
}
