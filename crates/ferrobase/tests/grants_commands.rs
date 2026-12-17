//! `ferrobase package grants`, `revoke` and `grant` (plan 4f, Task 7): the stored grant of an operator package changes at
//! once on a running server (one swap of the pool generation) and with no server (the next start applies it). A change
//! that the rules refuse writes nothing.
//!
//! The fixture is `tests/fixtures/grants`: `demo` is a package of the app (it asks for `fetch: ['127.0.0.1']` and `sql`),
//! `sqluser-1.0.0` is an operator package that asks for `sql`, `fetcher-1.0.0` one that asks for `fetch`.
//!
//! Test rules: no sleep, no poll, no time bound, no random input, no fixed port. Data and app directories are `tempdir`s
//! with mode 0700. A test waits on the ready line, a log line, the answer of a command, a frame or the exit of a process;
//! `HANG_GUARD` is a failure path only.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;
#[path = "common/dev.rs"]
#[allow(dead_code, reason = "the harness of the dev session is shared; this file uses only the app copy")]
mod dev;
#[path = "common/dev_server.rs"]
#[allow(dead_code, reason = "this binary uses a part of the harness of `ferrobase dev`")]
mod dev_server;

use std::{
    io::{BufRead as _, BufReader, Write as _},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, mpsc::Receiver},
};

use common::{EXAMPLE, PUBLIC_URL, Server, copy_dir, exit_output, ferrobase};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/grants");
/// The operator directories of the fixture.
const OPERATOR_DIRS: [&str; 2] = ["fetcher-1.0.0", "sqluser-1.0.0"];
/// The stored grants of `sqluser` after its grant.
const SQLUSER_GRANTED: &str = r#"{"fetch":[],"sql":true,"listen":[]}"#;
/// The same, after a revoke of `sql`.
const SQLUSER_REVOKED: &str = r#"{"fetch":[],"sql":false,"listen":[]}"#;
/// The answer of `package revoke sqluser:sql`.
fn revoke_answer() -> Value {
    json!({"package": "sqluser", "capability": "sql", "grants": {"fetch": [], "sql": false, "listen": []}})
}
/// The secret that `fbtest` needs to be active.
const TOKEN_ENV: (&str, &str) = ("FERROBASE_PKG_FBTEST_TOKEN", "t1");

/// A directory with mode 0700.
fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// A copy of the fixture (`<root>/app` and the operator directories beside it) and an empty data directory.
struct Fixture {
    root: tempfile::TempDir,
    data: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Fixture {
        let root = private_dir();
        copy_dir(&Path::new(FIXTURE).join("packages"), &root.path().join("app/packages"));
        for name in OPERATOR_DIRS {
            copy_dir(&Path::new(FIXTURE).join(name), &root.path().join(name));
        }
        std::os::unix::fs::symlink(Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap(), root.path().join("app/node_modules"))
            .unwrap();
        Fixture { root, data: private_dir() }
    }

    /// The copy, with `sqluser` installed and granted (with no server), and the app of the start named by its manifest.
    /// `fbtest` is in the base set when `with_fbtest` is true.
    fn with_sqluser(with_fbtest: bool) -> Fixture {
        let fixture = Fixture::new();
        if with_fbtest {
            std::fs::write(fixture.app().join("package.json"), r#"{"ferrobase": {"packages": ["fbtest"]}}"#).unwrap();
        }
        drop(start_once(&fixture));
        fixture.op(&["install", &fixture.spec("sqluser-1.0.0"), "--grant-all"]).done();
        assert_eq!(fixture.grants("sqluser"), SQLUSER_GRANTED);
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
        let mut command = ferrobase(&["package"]);
        command.args(args).arg("--app").arg(self.app()).arg("--data").arg(self.data()).arg("--json");
        Run::of(&mut command)
    }

    /// `ferrobase package <args> --data <data> --json`: the commands that take no app.
    fn grants_op(&self, args: &[&str]) -> Run {
        let mut command = ferrobase(&["package"]);
        command.args(args).arg("--data").arg(self.data()).arg("--json");
        Run::of(&mut command)
    }

    /// [`Fixture::grants_op`] on a blocking thread, for a test that keeps a socket open meanwhile.
    async fn grants_op_async(self: &Arc<Self>, args: &[&str]) -> Run {
        let (fixture, args) = (self.clone(), args.iter().map(ToString::to_string).collect::<Vec<_>>());
        tokio::task::spawn_blocking(move || fixture.grants_op(&args.iter().map(String::as_str).collect::<Vec<_>>())).await.unwrap()
    }

    /// [`Fixture::op`] on a blocking thread.
    async fn op_async(self: &Arc<Self>, args: &[&str]) -> Run {
        let (fixture, args) = (self.clone(), args.iter().map(ToString::to_string).collect::<Vec<_>>());
        tokio::task::spawn_blocking(move || fixture.op(&args.iter().map(String::as_str).collect::<Vec<_>>())).await.unwrap()
    }

    /// `ferrobase seed --env test --production-seed` through the server.
    fn seed(&self) -> Run {
        let mut command = ferrobase(&["seed", "--data", self.data().to_str().unwrap(), "--app", self.app().to_str().unwrap()]);
        command.args(["--env", "test", "--production-seed", "--json"]).env("FERROBASE_HTTP_PUBLIC_URL", PUBLIC_URL);
        Run::of(&mut command)
    }

    /// `serve` with the loopback address open to `fetch`, and the lines of its log.
    fn serving(&self, env: &[(&str, &str)]) -> Serving {
        let mut command = ferrobase(&["serve", "--app", self.app().to_str().unwrap(), "--data", self.data().to_str().unwrap()]);
        command.args(["--port", "0", "--public-url", PUBLIC_URL, "--test-held-limits", "--fetch-allow-cidr", "127.0.0.1/32"]);
        command.env("RUST_LOG", "info");
        for (name, value) in env {
            command.env(name, value);
        }
        Serving::start(command)
    }

    /// The `grants` column of the row of `package`.
    fn grants(&self, package: &str) -> String {
        let rows = strings(&database(self.data()), "SELECT grants FROM _packages WHERE name = ?1", [package]);
        assert_eq!(rows.len(), 1, "one row of {package}: {rows:?}");
        rows[0][0].clone()
    }

    /// The name, the grants and the time of the last change of each row of `_packages`: what a refusal must leave as it was.
    fn rows(&self) -> Vec<Vec<String>> {
        strings(&database(self.data()), "SELECT name, grants, CAST(updated_at AS TEXT) FROM _packages ORDER BY name", [])
    }
}

/// A start of the app that ends at once: the database and its tables exist after it.
fn start_once(fixture: &Fixture) -> Server {
    common::start_app(&fixture.app(), fixture.data())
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

    /// The JSON of a command that ended with exit 0.
    fn ok(&self) -> Value {
        assert_eq!(self.code, Some(0), "{}\nstderr: {}", self.stdout, self.stderr);
        self.json()
    }

    /// The JSON of an operation that ended `done`.
    fn done(&self) -> Value {
        let value = self.json();
        assert_eq!((self.code, value["state"].as_str()), (Some(0), Some("done")), "{}\nstderr: {}", self.stdout, self.stderr);
        value
    }

    /// The code of the refusal `{status: error, code, message, details}`.
    fn refused(&self) -> String {
        let value = self.json();
        assert_eq!((self.code, value["status"].as_str()), (Some(1), Some("error")), "{}\nstderr: {}", self.stdout, self.stderr);
        value["code"].as_str().unwrap_or_default().to_string()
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
        std::thread::spawn(move || {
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

    fn url(&self) -> String {
        self.server.url.clone()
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

    fn sighup(&self) {
        self.signal(nix::sys::signal::Signal::SIGHUP);
    }

    fn signal(&self, signal: nix::sys::signal::Signal) {
        let pid = nix::unistd::Pid::from_raw(i32::try_from(self.server.child.id()).unwrap());
        nix::sys::signal::kill(pid, signal).unwrap();
    }

    /// Stops the process in order and gives each line of its log (the reader ends at the end of the pipe).
    fn exit(mut self) -> Vec<String> {
        self.signal(nix::sys::signal::Signal::SIGTERM);
        let status = common::wait_guarded(&mut self.server.child).unwrap();
        assert!(status.success(), "{status}");
        self.seen.extend(self.lines.iter());
        std::mem::take(&mut self.seen)
    }
}

/// `line` is the last line of a reload: it reloaded, it ran an operation, or it was refused.
fn reload_end(line: &str) -> bool {
    ["reloaded", "reload_operation", "base_set_changed", "base_set_refused", "schema_changed", "reload_failed"]
        .iter()
        .any(|event| line.contains(&format!("event=\"{event}\"")))
}

/// `line` is the log line of the event `event`.
fn event(event: &str) -> impl Fn(&str) -> bool + '_ {
    move |line: &str| line.contains(&format!("event=\"{event}\""))
}

/// The gate of a test hook: connects to `<data>/test-gate.sock` and sends one line, which lets the held step go on.
fn open_gate(data: &Path) {
    let mut stream = std::os::unix::net::UnixStream::connect(data.join("test-gate.sock")).unwrap();
    stream.write_all(b"go\n").unwrap();
}

/// The JSON answer of a `GET` of `path` on the server at `url`.
fn get_json(url: &str, path: &str) -> Value {
    let read = |response: ureq::Response| response.into_string().unwrap();
    let body = match ureq::get(&format!("{url}{path}")).call() {
        Ok(response) => read(response),
        Err(ureq::Error::Status(code, response)) => panic!("{path}: {code}: {}", read(response)),
        Err(error) => panic!("{path}: {error}"),
    };
    serde_json::from_str(&body).unwrap_or_else(|error| panic!("{path}: {error}: {body}"))
}

/// [`get_json`] on a blocking thread.
async fn get_async(url: &str, path: &'static str) -> Value {
    let url = url.to_string();
    tokio::task::spawn_blocking(move || get_json(&url, path)).await.unwrap()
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

/// The answer of `/api/sqluser/sql` when the package has the grant.
fn granted_call() -> Value {
    json!({"n": 1})
}
/// The answer of `/api/sqluser/sql` when it has not.
fn missing_call() -> Value {
    json!({"code": "capability_missing"})
}

/// Q5 (fact B5): the swap of a grant change passes the access check of the pool: after an install with `--grant-all` on a
/// running server, a revoke answers with no error, and the log has one `server_code_swapped` line after it and no
/// `peers_changed`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_grant_swap_keeps_the_access() {
    let fixture = Arc::new(Fixture::new());
    drop(start_once(&fixture));
    let serving = fixture.serving(&[]);
    fixture.op_async(&["install", &fixture.spec("sqluser-1.0.0"), "--grant-all"]).await.done();
    assert_eq!(get_async(&serving.url(), "/api/sqluser/sql").await, granted_call());
    assert_eq!(fixture.grants_op_async(&["revoke", "sqluser:sql"]).await.ok(), revoke_answer());
    assert_eq!(get_async(&serving.url(), "/api/sqluser/sql").await, missing_call());
    let lines = serving.exit();
    let swap = lines.iter().position(|line| line.contains("operation_step") && line.contains("step=\"swap\"")).unwrap();
    let after: Vec<&String> = lines[swap..].iter().filter(|line| line.contains("server_code_swapped")).collect();
    assert_eq!(after.len(), 1, "one swap after the install: {lines:#?}");
    assert!(!lines.iter().any(|line| line.contains("peers_changed") || line.contains("grant_swap_failed")), "{lines:#?}");
}

/// GC1: `package grants` gives what the package asks, what it has and who gives it, with a server and with none; a
/// package of the app is `app`; a name that is not installed is `package_not_installed`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn grants_lists_asked_and_granted() {
    let fixture = Arc::new(Fixture::with_sqluser(false));
    check_grants(&fixture).await;
    let serving = fixture.serving(&[]);
    check_grants(&fixture).await;
    drop(serving);
}

/// The answers of `package grants` that GC1 expects, with a server or with none.
async fn check_grants(fixture: &Arc<Fixture>) {
    let sqluser = json!({
        "package": "sqluser", "kind": "js", "origin": "operator",
        "capabilities": {"fetch": [], "sql": true, "listen": []},
        "grants": {"fetch": [], "sql": true, "listen": []},
        "grantedBy": "operator",
    });
    assert_eq!(fixture.grants_op_async(&["grants", "sqluser"]).await.ok(), sqluser);
    let demo = fixture.grants_op_async(&["grants", "demo"]).await.ok();
    assert_eq!(demo["grantedBy"], "app", "{demo}");
    assert_eq!(demo["capabilities"], json!({"fetch": ["127.0.0.1"], "sql": true, "listen": []}), "{demo}");
    assert_eq!(fixture.grants_op_async(&["grants", "ghost"]).await.refused(), "package_not_installed");
}

/// GC2: a revoke on a running server applies at once; a grant gives it back; the row says the same; a seed run and a
/// `SIGHUP` that changes no set do not give a revoked grant back (ruling 27).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoke_on_a_running_server_applies_at_once() {
    let fixture = Arc::new(Fixture::with_sqluser(false));
    let serving = fixture.serving(&[]);
    assert_eq!(get_async(&serving.url(), "/api/sqluser/sql").await, granted_call());

    assert_eq!(fixture.grants_op_async(&["revoke", "sqluser:sql"]).await.ok(), revoke_answer());
    assert_eq!(get_async(&serving.url(), "/api/sqluser/sql").await, missing_call(), "no restart");
    assert_eq!(fixture.grants("sqluser"), SQLUSER_REVOKED);

    let granted = fixture.grants_op_async(&["grant", "sqluser:sql"]).await.ok();
    assert_eq!(granted, json!({"package": "sqluser", "capability": "sql", "grants": {"fetch": [], "sql": true, "listen": []}}));
    assert_eq!(get_async(&serving.url(), "/api/sqluser/sql").await, granted_call());
    assert_eq!(fixture.grants("sqluser"), SQLUSER_GRANTED);

    // After a restart the state of the row is the one in force.
    drop(serving);
    let mut serving = fixture.serving(&[]);
    assert_eq!(get_async(&serving.url(), "/api/sqluser/sql").await, granted_call());

    // Ruling 27: a seed run and a same-set `SIGHUP` do not undo a revoke.
    fixture.grants_op_async(&["revoke", "sqluser:sql"]).await.ok();
    let seeded = tokio::task::spawn_blocking({
        let fixture = fixture.clone();
        move || fixture.seed()
    })
    .await
    .unwrap();
    assert_eq!(seeded.code, Some(0), "{}\n{}", seeded.stdout, seeded.stderr);
    assert_eq!(get_async(&serving.url(), "/api/sqluser/sql").await, missing_call(), "after a seed run");
    serving.sighup();
    let line = serving.wait_line(reload_end);
    assert!(line.contains("event=\"reloaded\""), "{line}");
    assert_eq!(get_async(&serving.url(), "/api/sqluser/sql").await, missing_call(), "after a SIGHUP");
    assert_eq!(fixture.grants("sqluser"), SQLUSER_REVOKED);
}

/// GC3: each refusal comes before any write; a twin shows that a valid change passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn grant_changes_are_refused_before_any_write() {
    let fixture = Arc::new(Fixture::with_sqluser(true));
    let serving = fixture.serving(&[TOKEN_ENV]);
    let shown = fixture.grants_op_async(&["grants", "fbtest"]).await.ok();
    assert_eq!(shown["grantedBy"], "binary", "{shown}");
    let before = fixture.rows();
    assert!(before.len() >= 4, "demo, plain, fbtest and sqluser: {before:?}");
    for (args, code) in [
        (["revoke", "demo:sql"], "package_origin_app"),
        (["revoke", "fbtest:listen"], "capability_of_binary"),
        (["revoke", "sqluser:fetch"], "not_granted"),
        (["grant", "sqluser:fetch"], "capability_not_asked"),
        (["grant", "sqluser:sql"], "already_granted"),
        (["revoke", "sqluser:net"], "invalid_grant"),
        (["revoke", "ghost:sql"], "package_not_installed"),
    ] {
        assert_eq!(fixture.grants_op_async(&args).await.refused(), code, "{args:?}");
        assert_eq!(fixture.rows(), before, "{args:?}: a refusal writes nothing");
    }
    // The twin: a valid change passes, and changes the row.
    fixture.grants_op_async(&["revoke", "sqluser:sql"]).await.ok();
    assert_ne!(fixture.rows(), before);
    assert_eq!(fixture.grants("sqluser"), SQLUSER_REVOKED);
    drop(serving);
}

/// GC4: with no server the change is written and the next start applies it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_with_no_server() {
    let fixture = Arc::new(Fixture::with_sqluser(false));
    assert_eq!(fixture.grants_op_async(&["revoke", "sqluser:sql"]).await.ok(), revoke_answer());
    assert_eq!(fixture.grants("sqluser"), SQLUSER_REVOKED);
    // The refusals of the rules are the same with no server, each before any write.
    let before = fixture.rows();
    assert_eq!(fixture.grants_op_async(&["revoke", "sqluser:sql"]).await.refused(), "not_granted");
    assert_eq!(fixture.grants_op_async(&["revoke", "demo:sql"]).await.refused(), "package_origin_app");
    assert_eq!(fixture.rows(), before);
    let serving = fixture.serving(&[]);
    assert_eq!(get_async(&serving.url(), "/api/sqluser/sql").await, missing_call());
    drop(serving);
}

/// GC5: a change waits for no operation: while an install holds the mutex, a revoke is `operation_running` and changes
/// nothing; after the install it passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_waits_for_no_operation() {
    let fixture = Arc::new(Fixture::with_sqluser(false));
    let mut serving = fixture.serving(&[("FERROBASE_TEST_OP_FAULT", "hold-gate")]);
    let install = tokio::spawn({
        let fixture = fixture.clone();
        async move { fixture.op_async(&["install", &fixture.spec("fetcher-1.0.0"), "--grant", "fetcher:fetch"]).await }
    });
    serving.wait_line(event("operation_hold_gate"));
    let before = fixture.rows();
    // A revoke that waits for the mutex would never end here: the install ends only when this test opens the gate.
    let refused = tokio::time::timeout(HANG_GUARD, fixture.grants_op_async(&["revoke", "sqluser:sql"]))
        .await
        .unwrap_or_else(|_| panic!("the revoke waited for the held operation in place of a refusal"));
    assert_eq!(refused.refused(), "operation_running");
    assert_eq!(fixture.rows(), before, "a refusal writes nothing");
    open_gate(fixture.data());
    install.await.unwrap().done();
    fixture.grants_op_async(&["revoke", "sqluser:sql"]).await.ok();
    assert_eq!(fixture.grants("sqluser"), SQLUSER_REVOKED);
}

/// GC5's twin (ruling 36): while a revoke holds the mutex, a seed run and an install are `operation_running`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoke_holds_the_mutex_as_an_operation() {
    let fixture = Arc::new(Fixture::with_sqluser(false));
    let mut serving = fixture.serving(&[("FERROBASE_TEST_GRANT_FAULT", "gate")]);
    let revoke = tokio::spawn({
        let fixture = fixture.clone();
        async move { fixture.grants_op_async(&["revoke", "sqluser:sql"]).await }
    });
    serving.wait_line(event("grant_change_gate"));
    let seeded = tokio::task::spawn_blocking({
        let fixture = fixture.clone();
        move || fixture.seed()
    })
    .await
    .unwrap();
    assert!(seeded.code != Some(0) && seeded.stderr.contains("operation_running"), "{}\n{}", seeded.stdout, seeded.stderr);
    let install = ["install", &fixture.spec("fetcher-1.0.0"), "--grant", "fetcher:fetch"];
    assert_eq!(fixture.op_async(&install).await.refused(), "operation_running");
    open_gate(fixture.data());
    assert_eq!(revoke.await.unwrap().ok(), revoke_answer());
    // The twin: after the revoke the same install passes.
    fixture.op_async(&install).await.done();
}

/// GC6: a swap that fails puts the row back and the grant stays in force.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_swap_keeps_the_grant() {
    let fixture = Arc::new(Fixture::with_sqluser(false));
    let serving = fixture.serving(&[("FERROBASE_TEST_GRANT_FAULT", "swap")]);
    assert_eq!(fixture.grants_op_async(&["revoke", "sqluser:sql"]).await.refused(), "grant_swap_failed");
    assert_eq!(fixture.grants("sqluser"), SQLUSER_GRANTED, "the row is back");
    assert_eq!(get_async(&serving.url(), "/api/sqluser/sql").await, granted_call());
    let lines = serving.exit();
    let failed = lines.iter().filter(|line| event("grant_swap_failed")(line)).count();
    assert_eq!(failed, 1, "{lines:#?}");
    assert!(!lines.iter().any(|line| event("grant_record_differs")(line)), "{lines:#?}");
}

/// GC7 (ruling 40): a `ferrobase dev` session has no `revoke` and `grant` ops; `package grants` answers beside it.
#[test]
fn dev_has_no_grant_ops() {
    let (dir, app, data) = dev_server::dev_copy();
    copy_dir(&Path::new(FIXTURE).join("packages/demo"), &app.join("packages/demo"));
    let server = dev_server::start_dev(&app, &data, &[]);
    let run = |args: &[&str]| {
        let mut command = ferrobase(&["package"]);
        command.args(args).arg("--data").arg(&data).arg("--json");
        Run::of(&mut command)
    };
    assert_eq!(run(&["revoke", "demo:sql"]).refused(), "operations_need_serve");
    assert_eq!(run(&["grant", "demo:sql"]).refused(), "operations_need_serve");
    let shown = run(&["grants", "demo"]).ok();
    assert_eq!(shown["grantedBy"], "app", "{shown}");
    assert_eq!(shown["package"], "demo", "{shown}");
    drop(server);
    drop(dir);
}
