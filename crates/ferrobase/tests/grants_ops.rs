//! `--grant` in the package operations (plan 4f, Task 6): an operation that installs or changes an operator package
//! needs a grant for each capability that the package asks. A dry run lists what is missing; a real run with a missing
//! grant is refused with `grant_missing` before any change. The stored grants of the packages that the operation does not
//! change stay as they are.
//!
//! The fixture is `tests/fixtures/grants`: the app has `demo` (asks for `fetch: ['127.0.0.1']` and `sql`) and `plain`
//! (asks for nothing); `fetcher-1.0.0` asks for `fetch: ['127.0.0.1']`, `fetcher-1.1.0` for a wider host list and for
//! `sql`, `fetcher-1.2.0` for the narrow list again, and `sqluser-1.0.0` for `sql`. `heap-1.0.0` asks for no capability
//! and gives its routes 512 MiB (`routeMemoryMb`).
//!
//! Test rules: no sleep, no poll, no time bound, no random input, no fixed port. Data and app directories are `tempdir`s
//! with mode 0700. A test waits on the ready line, a log line, the answer of a command, a frame or the exit of a process;
//! `HANG_GUARD` is a failure path only.
use crate::common;

use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, mpsc::Receiver},
};

use common::{EXAMPLE, PUBLIC_URL, Server, copy_dir, exit_output, ferrobase, start_app, start_app_with, token_for};
use ferrobase_sync::test_support::{Client, HANG_GUARD};
use serde_json::{Value, json};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/grants");
/// The fixture of plan 4c: its `more` is a new app package that asks for no capability.
const OPS_FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ops");
/// The operator directories of the fixture.
const OPERATOR_DIRS: [&str; 5] = ["fetcher-1.0.0", "fetcher-1.1.0", "fetcher-1.2.0", "sqluser-1.0.0", "heap-1.0.0"];
/// The stored grants of `fetcher` 1.0.0 after its grant.
const FETCHER_GRANTED: &str = r#"{"fetch":["127.0.0.1"],"sql":false,"listen":[],"sessions":null}"#;
/// The stored grants of `sqluser` after its grant.
const SQLUSER_GRANTED: &str = r#"{"fetch":[],"sql":true,"listen":[],"sessions":null}"#;
/// The stored grants of the app package `demo`: what its manifest asks.
const DEMO_ASKED: &str = r#"{"fetch":["127.0.0.1"],"sql":true,"listen":[],"sessions":null}"#;

/// A copy of the fixture (`<root>/app` and the operator directories beside it) and an empty data directory.
struct Fixture {
    root: tempfile::TempDir,
    data: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Fixture {
        let root = ferrobase_testlog::private_tempdir();
        copy_dir(&Path::new(FIXTURE).join("packages"), &root.path().join("app/packages"));
        for name in OPERATOR_DIRS {
            copy_dir(&Path::new(FIXTURE).join(name), &root.path().join(name));
        }
        std::os::unix::fs::symlink(Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap(), root.path().join("app/node_modules"))
            .unwrap();
        Fixture { root, data: ferrobase_testlog::private_tempdir() }
    }

    /// The copy, and a data directory where the app started once (the database and its tables exist).
    fn started() -> Fixture {
        let fixture = Fixture::new();
        drop(start_app(&fixture.app(), fixture.data()));
        fixture
    }

    fn app(&self) -> PathBuf {
        self.root.path().join("app")
    }

    fn data(&self) -> &Path {
        self.data.path()
    }

    /// The canonical path of an operator directory of the copy, as a spec.
    fn spec(&self, name: &str) -> String {
        self.root.path().join(name).canonicalize().unwrap().to_string_lossy().into_owned()
    }

    /// `ferrobase package <args> --app <app> --data <data> --json`: with no server, or through the server that holds the
    /// data directory.
    fn op(&self, args: &[&str]) -> Run {
        self.op_with(args, &[])
    }

    /// [`Fixture::op`] with the env values `env`.
    fn op_with(&self, args: &[&str], env: &[(&str, &str)]) -> Run {
        let mut command = ferrobase(&["package"]);
        command.args(args).arg("--app").arg(self.app()).arg("--data").arg(self.data()).arg("--json");
        command.envs(env.iter().copied());
        Run::of(&mut command)
    }

    /// [`Fixture::op`] on a blocking thread, for a test that keeps a socket open meanwhile.
    async fn op_async(self: &Arc<Self>, args: &[&str]) -> Run {
        let (fixture, args) = (self.clone(), args.iter().map(ToString::to_string).collect::<Vec<_>>());
        ferrobase_log::spawn_blocking(move || fixture.op(&args.iter().map(String::as_str).collect::<Vec<_>>())).await.unwrap()
    }

    /// `serve` with the loopback address open to `fetch`.
    fn serve(&self) -> Server {
        start_app_with(&self.app(), self.data(), &["--fetch-allow-cidr", "127.0.0.1/32"])
    }

    /// `serve` with the loopback address open to `fetch`, and the lines of its log.
    fn serving(&self) -> Serving {
        self.serving_with(&[])
    }

    /// [`Fixture::serving`] with the env values `env`.
    fn serving_with(&self, env: &[(&str, &str)]) -> Serving {
        let mut command = ferrobase(&["serve", "--app", self.app().to_str().unwrap(), "--data", self.data().to_str().unwrap()]);
        command.args(["--port", "0", "--public-url", PUBLIC_URL, "--test-held-limits", "--fetch-allow-cidr", "127.0.0.1/32"]);
        command.env("RUST_LOG", "info");
        command.envs(env.iter().copied());
        Serving::start(command)
    }

    /// The bytes of the database file and of its WAL file, the rows of `_package_ops` and the files of `backups/`: what a
    /// refusal must leave as it was.
    fn state(&self) -> (String, Option<String>, Vec<Vec<String>>, Vec<PathBuf>) {
        let digest = |bytes: Vec<u8>| data_encoding::HEXLOWER.encode(&<sha2::Sha256 as sha2::Digest>::digest(bytes));
        let db = digest(std::fs::read(self.data().join("db/data.sqlite")).unwrap());
        // A read-only open (this check's own too) leaves an empty WAL file: empty and absent are the same state.
        let wal = std::fs::read(self.data().join("db/data.sqlite-wal")).ok().filter(|bytes| !bytes.is_empty()).map(digest);
        (db, wal, ops_rows(self.data()), files_below(&self.data().join("backups")))
    }

    /// The `grants` column of the row of `package`.
    fn grants(&self, package: &str) -> String {
        let rows = strings(&database(self.data()), "SELECT grants FROM _packages WHERE name = ?1", [package]);
        assert_eq!(rows.len(), 1, "one row of {package}: {rows:?}");
        rows[0][0].clone()
    }
}

/// The end of one command.
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Run {
    fn of(command: &mut Command) -> Run {
        let output = exit_output(command);
        Run {
            code: output.status.code(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not one JSON document ({e}): {}\nstderr: {}", self.stdout, self.stderr))
    }

    /// The JSON of an operation that ended `done`.
    fn done(&self) -> Value {
        let value = self.json();
        assert_eq!((self.code, value["state"].as_str()), (Some(0), Some("done")), "{}\nstderr: {}", self.stdout, self.stderr);
        value
    }

    /// The JSON `{status: error, code, message, details}` of a refusal.
    fn refused(&self) -> Value {
        let value = self.json();
        assert_eq!((self.code, value["status"].as_str()), (Some(1), Some("error")), "{}\nstderr: {}", self.stdout, self.stderr);
        value
    }
}

/// A `serve` that runs, and the lines of its log. Its drop stops it in order (`SIGTERM`).
struct Serving {
    server: Server,
    lines: Receiver<String>,
    /// Each line read so far, in order.
    seen: Vec<String>,
}

impl Serving {
    fn start(mut command: Command) -> Serving {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (sent, lines) = std::sync::mpsc::channel();
        ferrobase_log::spawn_thread(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                if sent.send(line).is_err() {
                    break;
                }
            }
        });
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let Ok(ready) = serde_json::from_str::<Value>(&line) else {
            let ended = child.wait().unwrap();
            let log: Vec<String> = lines.try_iter().collect();
            panic!("no ready line: {line:?}; the server ended with {ended}: {}", log.join("\n"));
        };
        assert_eq!(ready["event"], "ready", "{ready}");
        let url = ready["url"].as_str().unwrap().to_string();
        Serving { server: Server { child, url }, lines, seen: Vec::new() }
    }

    fn port(&self) -> u16 {
        self.server.port()
    }

    /// The next line of the log that `wanted` accepts (each line read is kept in `seen`).
    fn wait_line(&mut self, wanted: impl Fn(&str) -> bool) -> String {
        loop {
            match self.lines.recv_timeout(HANG_GUARD) {
                Ok(line) => {
                    self.seen.push(line.clone());
                    if wanted(&line) {
                        return line;
                    }
                }
                Err(error) => panic!("no wanted line on stderr in {HANG_GUARD:?}: {error}\n{}", self.seen.join("\n")),
            }
        }
    }

    /// Stops the server (`SIGTERM`) and gives each line of its log, from the first one to its end.
    fn all_lines(self) -> Vec<String> {
        let Serving { server, lines, mut seen } = self;
        drop(server);
        loop {
            match lines.recv_timeout(HANG_GUARD) {
                Ok(line) => seen.push(line),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return seen,
                Err(error) => panic!("the log did not end in {HANG_GUARD:?}: {error}\n{}", seen.join("\n")),
            }
        }
    }

    fn sighup(&self) {
        let pid = nix::unistd::Pid::from_raw(i32::try_from(self.server.child.id()).unwrap());
        nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGHUP).unwrap();
    }
}

/// `line` is the last line of a reload: it reloaded, it ran an operation, or it was refused.
fn reload_end(line: &str) -> bool {
    ["reloaded", "reload_operation", "base_set_changed", "base_set_refused", "schema_changed", "reload_failed"]
        .iter()
        .any(|event| line.contains(&format!("event=\"{event}\"")))
}

/// The JSON answer of a `GET` of `path`.
fn get_json(url: &str, path: &str) -> Value {
    let read = |response: ureq::Response| response.into_string().unwrap();
    let body = match ureq::get(&format!("{url}{path}")).call() {
        Ok(response) => read(response),
        Err(ureq::Error::Status(code, response)) => panic!("{path}: {code}: {}", read(response)),
        Err(error) => panic!("{path}: {error}"),
    };
    serde_json::from_str(&body).unwrap_or_else(|error| panic!("{path}: {error}: {body}"))
}

fn database(data: &Path) -> rusqlite::Connection {
    ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

fn strings(conn: &rusqlite::Connection, sql: &str, bound: impl rusqlite::Params) -> Vec<Vec<String>> {
    let mut statement = conn.prepare(sql).unwrap();
    let width = statement.column_count();
    statement
        .query_map(bound, |row| (0..width).map(|index| row.get::<_, Option<String>>(index).map(Option::unwrap_or_default)).collect())
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The (kind, state, actor) of each row of `_package_ops`, newest first.
fn ops_rows(data: &Path) -> Vec<Vec<String>> {
    strings(&database(data), "SELECT kind, state, actor FROM _package_ops ORDER BY rowid DESC", [])
}

/// The JSON of the plan of each row of `_package_ops`, newest first.
fn ops_plans(data: &Path) -> Vec<Value> {
    strings(&database(data), "SELECT plan FROM _package_ops ORDER BY rowid DESC", [])
        .into_iter()
        .map(|row| serde_json::from_str(&row[0]).unwrap())
        .collect()
}

/// Each file below `dir`, by path; none when `dir` is not there.
fn files_below(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut found = Vec::new();
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_below(&path));
        } else {
            found.push(path);
        }
    }
    found.sort();
    found
}

/// A listener on `127.0.0.1:0` that answers each request with `ok`; `paths` has the path of each request that it took.
struct Site {
    port: u16,
    paths: Receiver<String>,
}

fn site() -> Site {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (sent, paths) = std::sync::mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut head = [0_u8; 1024];
            let count = stream.read(&mut head).unwrap_or(0);
            let text = String::from_utf8_lossy(&head[..count]).into_owned();
            let path = text.split_whitespace().nth(1).unwrap_or_default().to_string();
            let _ = sent.send(path);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        }
    });
    Site { port, paths }
}

/// GO2's twin on `fixture`: `fetcher` 1.0.0 installed with its grant.
fn install_fetcher(fixture: &Fixture) {
    fixture.op(&["install", &fixture.spec("fetcher-1.0.0"), "--grant", "fetcher:fetch"]).done();
    assert_eq!(fixture.grants("fetcher"), FETCHER_GRANTED);
}

/// GO1: a dry run lists the missing grant, exits 0 and writes nothing.
#[test]
fn a_dry_run_lists_the_missing_grants_and_writes_nothing() {
    let fixture = Fixture::started();
    let before = fixture.state();
    let run = fixture.op(&["install", &fixture.spec("fetcher-1.0.0"), "--dry-run"]);
    let value = run.json();
    assert_eq!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(value["plan"]["grants"], json!([{"package": "fetcher", "capability": "fetch", "asked": ["127.0.0.1"], "state": "missing"}]));
    assert_eq!(fixture.state(), before, "a dry run writes nothing");
    assert!(ops_rows(fixture.data()).is_empty());
}

/// GO2: an install with no grant for what it asks is refused before any change; the twin with `--grant` is done, and
/// the package has its grant and no other.
#[test]
fn an_install_without_its_grant_is_refused_before_any_change() {
    let fixture = Fixture::started();
    let before = fixture.state();
    let refused = fixture.op(&["install", &fixture.spec("fetcher-1.0.0")]).refused();
    assert_eq!(refused["code"], "grant_missing", "{refused}");
    assert_eq!(refused["details"], json!(["fetcher:fetch (127.0.0.1)"]), "{refused}");
    assert_eq!(fixture.state(), before, "a refusal writes nothing");
    assert!(ops_rows(fixture.data()).is_empty());

    install_fetcher(&fixture);
    let site = site();
    let server = fixture.serve();
    assert_eq!(get_json(&server.url, &format!("/api/fetcher/fetch?port={}", site.port)), json!({"status": 200}));
    assert_eq!(get_json(&server.url, "/api/fetcher/sql"), json!({"code": "capability_missing"}));
    drop(server);
    let seen: Vec<String> = site.paths.try_iter().collect();
    assert_eq!(seen, ["/hello"]);
}

/// GO3: `--grant-all` gives each asked capability; the stored grants of the packages that the operation does not change
/// stay as they are (ruling 25).
#[test]
fn grant_all_gives_each_asked_capability() {
    let fixture = Fixture::started();
    install_fetcher(&fixture);
    assert_eq!(fixture.grants("demo"), DEMO_ASKED);
    fixture.op(&["install", &fixture.spec("sqluser-1.0.0"), "--grant-all"]).done();
    assert_eq!(fixture.grants("sqluser"), SQLUSER_GRANTED);
    assert_eq!(fixture.grants("fetcher"), FETCHER_GRANTED, "an operator row that the operation does not change keeps its grants");
    assert_eq!(fixture.grants("demo"), DEMO_ASKED, "an app row keeps what its manifest asks");
    let server = fixture.serve();
    assert_eq!(get_json(&server.url, "/api/sqluser/sql"), json!({"n": 1}));
}

/// GO4: an upgrade that asks for a wider host list and for `sql` needs a new grant for each.
#[test]
fn an_upgrade_that_asks_for_more_needs_a_new_grant() {
    let fixture = Fixture::started();
    install_fetcher(&fixture);
    let before = fixture.state();
    let refused = fixture.op(&["upgrade", &fixture.spec("fetcher-1.1.0")]).refused();
    assert_eq!(refused["code"], "grant_missing", "{refused}");
    assert_eq!(refused["details"], json!(["fetcher:fetch (127.0.0.1, *.example.test)", "fetcher:sql (true)"]), "{refused}");
    assert_eq!(fixture.state(), before, "a refusal writes nothing");

    fixture.op(&["upgrade", &fixture.spec("fetcher-1.1.0"), "--grant", "fetcher:fetch", "--grant", "fetcher:sql"]).done();
    assert_eq!(fixture.grants("fetcher"), r#"{"fetch":["127.0.0.1","*.example.test"],"sql":true,"listen":[],"sessions":null}"#);
    let server = fixture.serve();
    assert_eq!(get_json(&server.url, "/api/fetcher/sql"), json!({"n": 1}));
}

/// GO5: an upgrade that asks for less needs no grant and narrows the record; a later wider ask needs a grant again.
#[test]
fn a_narrower_upgrade_narrows_the_record() {
    let fixture = Fixture::started();
    install_fetcher(&fixture);
    fixture.op(&["upgrade", &fixture.spec("fetcher-1.1.0"), "--grant-all"]).done();
    fixture.op(&["upgrade", &fixture.spec("fetcher-1.2.0")]).done();
    assert_eq!(fixture.grants("fetcher"), FETCHER_GRANTED);
    let before = fixture.state();
    let refused = fixture.op(&["downgrade", &fixture.spec("fetcher-1.1.0")]).refused();
    assert_eq!(refused["code"], "grant_missing", "{refused}");
    assert_eq!(refused["details"], json!(["fetcher:fetch (127.0.0.1, *.example.test)", "fetcher:sql (true)"]), "{refused}");
    assert_eq!(fixture.state(), before, "a refusal writes nothing");
}

/// GO6: a grant of a capability that the operation does not ask, or of a package that it does not change, is
/// `grant_not_asked`; a grant that does not read is `invalid_grant`. Each writes nothing.
#[test]
fn a_grant_for_nothing_asked_is_refused() {
    let fixture = Fixture::started();
    let before = fixture.state();
    let fetcher = fixture.spec("fetcher-1.0.0");
    for (grant, code) in [("fetcher:listen", "grant_not_asked"), ("demo:sql", "grant_not_asked"), ("fetcher", "invalid_grant")] {
        let refused = fixture.op(&["install", &fetcher, "--grant", "fetcher:fetch", "--grant", grant]).refused();
        assert_eq!(refused["code"], code, "{grant}: {refused}");
        assert_eq!(fixture.state(), before, "{grant}: a refusal writes nothing");
    }
    // The twin: the grant of what it asks passes.
    fixture.op(&["install", &fetcher, "--grant", "fetcher:fetch"]).done();
}

/// GO10 (ruling 25): an operator Rust package needs no grant; its row stores what its decl asks.
#[test]
fn an_operator_rust_row_stores_what_it_asks() {
    let fixture = Fixture::started();
    let value = fixture.op(&["install", "fbtest"]).done();
    assert_eq!(
        value["plan"]["grants"],
        json!([{"package": "fbtest", "capability": "listen", "asked": ["greet", "secure"], "state": "binary"}])
    );
    assert_eq!(fixture.grants("fbtest"), r#"{"fetch":[],"sql":false,"listen":["greet","secure"],"sessions":null}"#);
}

/// GO7: an install with its grant on a running server serves the capability with no restart; an install with no grant
/// is refused, the client keeps its socket, and no operation row is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_install_with_its_grant() {
    let fixture = Arc::new(Fixture::started());
    let serving = fixture.serving();
    let token = ferrobase_log::spawn_blocking({
        let data = fixture.data().to_path_buf();
        move || token_for(&data, "ann")
    })
    .await
    .unwrap();

    fixture.op_async(&["install", &fixture.spec("sqluser-1.0.0"), "--grant", "sqluser:sql"]).await.done();
    let url = serving.server.url.clone();
    let answer = ferrobase_log::spawn_blocking(move || get_json(&url, "/api/sqluser/sql")).await.unwrap();
    assert_eq!(answer, json!({"n": 1}), "the new pool has the grant of the operation");

    let (mut client, ready) = Client::connect_with_token_resuming(serving.port(), &token, None).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    let refused = fixture.op_async(&["install", &fixture.spec("fetcher-1.0.0")]).await.refused();
    assert_eq!(refused["code"], "grant_missing", "{refused}");
    client.send(json!({"t": "ping"})).await;
    let answer = client.next().await;
    assert_eq!(answer["t"], "pong", "the refusal closed no socket: {answer}");
    let plans = ops_plans(fixture.data());
    assert_eq!(plans.len(), 1, "{plans:?}");
    assert_eq!(plans[0]["changes"][0]["package"], "sqluser", "{plans:?}");
}

/// GO8 (ruling 25): a `SIGHUP` that runs a `base_set` operation keeps the grants of the operator packages.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sighup_base_set_keeps_operator_grants() {
    let fixture = Arc::new(Fixture::started());
    let mut serving = fixture.serving();
    fixture.op_async(&["install", &fixture.spec("fetcher-1.0.0"), "--grant", "fetcher:fetch"]).await.done();
    fixture.op_async(&["install", &fixture.spec("sqluser-1.0.0"), "--grant-all"]).await.done();
    assert_eq!((fixture.grants("fetcher"), fixture.grants("sqluser")), (FETCHER_GRANTED.to_string(), SQLUSER_GRANTED.to_string()));

    copy_dir(&Path::new(OPS_FIXTURE).join("more"), &fixture.app().join("packages/more"));
    serving.sighup();
    let line = serving.wait_line(reload_end);
    assert!(line.contains("event=\"reload_operation\""), "{line}");
    assert_eq!(ops_rows(fixture.data())[0], ["base_set", "done", "sighup"]);
    assert_eq!((fixture.grants("fetcher"), fixture.grants("sqluser")), (FETCHER_GRANTED.to_string(), SQLUSER_GRANTED.to_string()));
    let url = serving.server.url.clone();
    let answer = ferrobase_log::spawn_blocking(move || get_json(&url, "/api/sqluser/sql")).await.unwrap();
    assert_eq!(answer, json!({"n": 1}));
}

/// The copy with the `starter` directories (1.0.0 and 1.1.0 with `sessions`, 1.2.0 with none) and the roles of
/// [`common::write_session_roles`], started once; then a running `serve` with `starter` 1.0.0 installed with its grant.
async fn serving_starter() -> (Arc<Fixture>, Serving) {
    let fixture = Fixture::new();
    for name in ["starter-1.0.0", "starter-1.1.0", "starter-1.2.0"] {
        copy_dir(&Path::new(FIXTURE).join(name), &fixture.root.path().join(name));
    }
    common::write_session_roles(fixture.data());
    drop(start_app(&fixture.app(), fixture.data()));
    let fixture = Arc::new(fixture);
    let serving = fixture.serving();
    fixture.op_async(&["install", &fixture.spec("starter-1.0.0"), "--grant", "starter:sessions"]).await.done();
    (fixture, serving)
}

/// [`common::demo_session`] of `starter` for `name`, on a blocking thread.
async fn starter_session(fixture: &Arc<Fixture>, serving: &Serving, name: &'static str) -> (String, String) {
    let (url, data) = (serving.server.url.clone(), fixture.data().to_path_buf());
    ferrobase_log::spawn_blocking(move || common::demo_session(&url, &data, "starter", name)).await.unwrap()
}

/// [`common::refresh_code`] on a blocking thread.
async fn refresh_code(serving: &Serving, refresh: &str) -> (u16, String) {
    let (url, refresh) = (serving.server.url.clone(), refresh.to_string());
    ferrobase_log::spawn_blocking(move || common::refresh_code(&url, &refresh)).await.unwrap()
}

/// R19: a live uninstall of an operator package ends its live package sessions with the reason `package_revoked`, and
/// R3 of such a session is then `invalid_refresh`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uninstall_ends_the_package_sessions() {
    let (fixture, serving) = serving_starter().await;
    let (session, refresh) = starter_session(&fixture, &serving, "una").await;
    assert_eq!(common::session_end(fixture.data(), &session), None, "the session is live");

    fixture.op_async(&["uninstall", "starter"]).await.done();
    assert_eq!(common::session_end(fixture.data(), &session).as_deref(), Some("package_revoked"));
    assert_eq!(refresh_code(&serving, &refresh).await, (401, "invalid_refresh".to_string()));
}

/// R19: a live upgrade that keeps the same `sessions` keeps the live sessions of the package; an upgrade whose manifest
/// has no `sessions` ends them with the reason `package_revoked`: the refresh token and the access token of the R3
/// after the first upgrade are refused (`invalid_refresh`, `session_ended`), and the socket of the session closes with
/// 4003.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upgrade_without_sessions_ends_them() {
    let (fixture, serving) = serving_starter().await;
    let (session, refresh) = starter_session(&fixture, &serving, "upa").await;

    fixture.op_async(&["upgrade", &fixture.spec("starter-1.1.0")]).await.done();
    assert_eq!(common::session_end(fixture.data(), &session), None, "the same sessions keep the session");
    let (url, old) = (serving.server.url.clone(), refresh.clone());
    let (status, renewed) = ferrobase_log::spawn_blocking(move || common::refresh_answer(&url, &old)).await.unwrap();
    assert_eq!(status, 200, "{renewed}");
    let access = renewed["accessToken"].as_str().unwrap_or_else(|| panic!("no access token: {renewed}")).to_string();
    let refresh = renewed["refreshToken"].as_str().unwrap_or_else(|| panic!("no refresh token: {renewed}")).to_string();
    let (mut client, ready) = Client::connect_with_token_resuming(serving.port(), &access, None).await;
    assert_eq!(ready["t"], "ready", "{ready}");

    fixture.op_async(&["upgrade", &fixture.spec("starter-1.2.0")]).await.done();
    assert_eq!(common::session_end(fixture.data(), &session).as_deref(), Some("package_revoked"));
    assert_eq!(refresh_code(&serving, &refresh).await, (401, "invalid_refresh".to_string()));
    let (url, token) = (serving.server.url.clone(), access.clone());
    let me = ferrobase_log::spawn_blocking(move || common::bearer_code(&url, "/api/auth/me", &token)).await.unwrap();
    assert_eq!(me, (401, "session_ended".to_string()));
    assert_eq!(client.close_before_pong().await, Some(4003), "the socket of the session closes");
}

/// Review M1: a restart keeps the live session of an operator package whose `sessions` is in force: the row stays live
/// and R3 answers 200.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_keeps_a_session_in_force() {
    let (fixture, serving) = serving_starter().await;
    let (session, refresh) = starter_session(&fixture, &serving, "rsa").await;
    drop(serving);
    let serving = fixture.serving();
    assert_eq!(common::session_end(fixture.data(), &session), None, "the start sweep keeps the session");
    let (status, code) = refresh_code(&serving, &refresh).await;
    assert_eq!(status, 200, "{code}");
}

/// The roles of the settings of a sessions test: `admin` is a manager role, `owner` the first role.
const SESSION_ROLES: &str =
    "[auth]\nroles = [\"owner\", \"admin\", \"member\", \"guest\"]\nmanagerRoles = [\"admin\"]\nfirstRole = \"owner\"\n";

/// The role bounds of `sessions` are checked at install: a manifest that asks for a manager role is refused with
/// `grant_invalid`, after the grant check and before any change, also with `--grant`.
#[test]
fn grant_invalid_stops_the_install() {
    let fixture = Fixture::new();
    copy_dir(&Path::new(FIXTURE).join("sessadmin-1.0.0"), &fixture.root.path().join("sessadmin-1.0.0"));
    let settings = fixture.data().join("ferrobase.toml");
    std::fs::write(&settings, SESSION_ROLES).unwrap();
    std::fs::set_permissions(&settings, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    drop(start_app(&fixture.app(), fixture.data()));
    let before = fixture.state();

    let refused = fixture.op(&["install", &fixture.spec("sessadmin-1.0.0")]).refused();
    assert_eq!(refused["code"], "grant_missing", "the grant check comes first: {refused}");

    let refused = fixture.op(&["install", &fixture.spec("sessadmin-1.0.0"), "--grant", "sessadmin:sessions"]).refused();
    assert_eq!(refused["code"], "grant_invalid", "{refused}");
    let detail = refused["details"][0].as_str().unwrap_or_default();
    assert!(detail.contains("sessadmin") && detail.contains("admin") && detail.contains("auth.managerRoles"), "{refused}");
    assert_eq!(fixture.state(), before, "a refusal writes nothing");
    assert!(ops_rows(fixture.data()).is_empty());
}

/// The env name of `serverCode.callMemoryMaxMb`.
const CALL_MEMORY_MAX_ENV: &str = "FERROBASE_SERVER_CODE_CALL_MEMORY_MAX_MB";

/// Ruling 16 of user-sql-read: an install of a package whose `routeMemoryMb` (512) is above `--call-memory-max-mb` (256 by
/// default) is refused with `route_memory_above_maximum` before any change. The twin: with a maximum of 512 it is done.
#[test]
fn an_install_above_the_call_memory_maximum_is_refused() {
    let fixture = Fixture::started();
    let before = fixture.state();
    let refused = fixture.op(&["install", &fixture.spec("heap-1.0.0")]).refused();
    assert_eq!(refused["code"], "route_memory_above_maximum", "{refused}");
    assert_eq!(refused["details"], json!(["heap: routeMemoryMb 512"]), "{refused}");
    assert!(refused["message"].as_str().unwrap().contains("--call-memory-max-mb (256)"), "{refused}");
    assert_eq!(fixture.state(), before, "a refusal writes nothing");
    fixture.op_with(&["install", &fixture.spec("heap-1.0.0")], &[(CALL_MEMORY_MAX_ENV, "512")]).done();
}

/// Ruling 16 of user-sql-read: a stored package whose `routeMemoryMb` (512) is above the maximum of the start (256 by
/// default) does not stop the start: its route calls get the maximum, and the log has one `error` line that names it.
/// The twin: a start with a maximum of 512 has no such line.
#[test]
fn a_start_cuts_a_stored_route_memory_to_the_maximum() {
    let fixture = Fixture::started();
    fixture.op_with(&["install", &fixture.spec("heap-1.0.0")], &[(CALL_MEMORY_MAX_ENV, "512")]).done();
    let cut_lines = |env: &[(&str, &str)]| -> Vec<String> {
        let serving = fixture.serving_with(env);
        let url = serving.server.url.clone();
        assert_eq!(get_json(&url, "/api/heap/ok"), json!({"ok": true}), "the start is not stopped");
        let lines = serving.all_lines();
        lines.into_iter().filter(|line| line.contains("route_memory_cut")).collect()
    };
    let cut = cut_lines(&[]);
    assert_eq!(cut.len(), 1, "{cut:?}");
    assert!(cut[0].contains("ERROR") && cut[0].contains("heap"), "{cut:?}");
    assert!(cut[0].contains(&format!("given_bytes={}", 256 * 1024 * 1024)), "{cut:?}");
    assert_eq!(cut_lines(&[(CALL_MEMORY_MAX_ENV, "512")]), Vec::<String>::new());
}
