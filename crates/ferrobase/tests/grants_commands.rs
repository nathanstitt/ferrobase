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
use crate::common;
use crate::dev_server;

use std::{
    io::{BufRead as _, BufReader, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, mpsc::Receiver},
};

use common::{EXAMPLE, PUBLIC_URL, Server, copy_dir, exit_output, ferrobase};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/grants");
/// The operator directories of the fixture.
const OPERATOR_DIRS: [&str; 4] = ["fetcher-1.0.0", "holder-1.0.0", "seeder-1.0.0", "sqluser-1.0.0"];
/// The stored grants of `sqluser` after its grant.
const SQLUSER_GRANTED: &str = r#"{"fetch":[],"sql":true,"listen":[],"sessions":null}"#;
/// The same, after a revoke of `sql`.
const SQLUSER_REVOKED: &str = r#"{"fetch":[],"sql":false,"listen":[],"sessions":null}"#;
/// The answer of `package revoke sqluser:sql`.
fn revoke_answer() -> Value {
    json!({"package": "sqluser", "capability": "sql", "grants": {"fetch": [], "sql": false, "listen": [], "sessions": null}})
}
/// The secret that `fbtest` needs to be active.
const TOKEN_ENV: (&str, &str) = ("FERROBASE_PKG_FBTEST_TOKEN", "t1");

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
        ferrobase_log::spawn_blocking(move || fixture.grants_op(&args.iter().map(String::as_str).collect::<Vec<_>>())).await.unwrap()
    }

    /// [`Fixture::op`] on a blocking thread.
    async fn op_async(self: &Arc<Self>, args: &[&str]) -> Run {
        let (fixture, args) = (self.clone(), args.iter().map(ToString::to_string).collect::<Vec<_>>());
        ferrobase_log::spawn_blocking(move || fixture.op(&args.iter().map(String::as_str).collect::<Vec<_>>())).await.unwrap()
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
async fn get_async(url: &str, path: &str) -> Value {
    let (url, path) = (url.to_string(), path.to_string());
    ferrobase_log::spawn_blocking(move || get_json(&url, &path)).await.unwrap()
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
    // The install builds a new pool (no `server_code_swapped` line), so the one swap line is the swap of the revoke, and it
    // is before the `grant_changed` line of the revoke.
    let swaps: Vec<usize> = (0..lines.len()).filter(|&at| lines[at].contains("server_code_swapped")).collect();
    let changed = lines.iter().position(|line| line.contains("event=\"grant_changed\"")).unwrap();
    assert_eq!(swaps.len(), 1, "one swap, the swap of the revoke: {lines:#?}");
    assert!(swaps[0] < changed, "the swap of the revoke is before the end of the change: {lines:#?}");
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
        "capabilities": {"fetch": [], "sql": true, "listen": [], "sessions": null},
        "grants": {"fetch": [], "sql": true, "listen": [], "sessions": null},
        "grantedBy": "operator",
    });
    assert_eq!(fixture.grants_op_async(&["grants", "sqluser"]).await.ok(), sqluser);
    let demo = fixture.grants_op_async(&["grants", "demo"]).await.ok();
    assert_eq!(demo["grantedBy"], "app", "{demo}");
    assert_eq!(demo["capabilities"], json!({"fetch": ["127.0.0.1"], "sql": true, "listen": [], "sessions": null}), "{demo}");
    assert_eq!(fixture.grants_op_async(&["grants", "ghost"]).await.refused(), "package_not_installed");
}

/// `<data>/ferrobase.toml` with the roles `owner, admin, member, guest`, the first role `owner` and the manager roles
/// `managers` (a TOML list body).
fn write_roles(data: &Path, managers: &str) {
    let settings = data.join("ferrobase.toml");
    let text =
        format!("[auth]\nroles = [\"owner\", \"admin\", \"member\", \"guest\"]\nmanagerRoles = [{managers}]\nfirstRole = \"owner\"\n");
    std::fs::write(&settings, text).unwrap();
    std::fs::set_permissions(&settings, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
}

/// `package grant <pkg>:sessions` checks the role bounds of the settings, with no server and on a running server: after a
/// revoke, `guest` becomes a manager role, and the grant of `start: [member, guest]` is `grant_invalid` and writes
/// nothing. The start passes, because the revoked grant is not in force.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sessions_grant_checks_the_role_bounds() {
    let fixture = Arc::new(Fixture::new());
    copy_dir(&Path::new(FIXTURE).join("sessioner-1.0.0"), &fixture.root.path().join("sessioner-1.0.0"));
    write_roles(fixture.data(), "\"admin\"");
    drop(start_once(&fixture));
    fixture.op(&["install", &fixture.spec("sessioner-1.0.0"), "--grant", "sessioner:sessions"]).done();
    fixture.grants_op_async(&["revoke", "sessioner:sessions"]).await.ok();
    write_roles(fixture.data(), "\"admin\", \"guest\"");
    let before = fixture.rows();

    let check = |run: Run| {
        let value = run.json();
        assert_eq!((run.code, value["code"].as_str()), (Some(1), Some("grant_invalid")), "{}\n{}", run.stdout, run.stderr);
        let detail = value["details"][0].as_str().unwrap_or_default().to_owned();
        assert!(detail.contains("sessioner") && detail.contains("guest") && detail.contains("auth.managerRoles"), "{value}");
    };
    check(fixture.grants_op_async(&["grant", "sessioner:sessions"]).await);
    assert_eq!(fixture.rows(), before, "with no server: a refusal writes nothing");

    let serving = fixture.serving(&[]);
    check(fixture.grants_op_async(&["grant", "sessioner:sessions"]).await);
    assert_eq!(fixture.rows(), before, "on a running server: a refusal writes nothing");
    drop(serving);

    // The twin: with the first settings the grant passes.
    write_roles(fixture.data(), "\"admin\"");
    fixture.grants_op_async(&["grant", "sessioner:sessions"]).await.ok();
    assert_ne!(fixture.rows(), before);
}

/// A `SIGHUP` reload of a manifest whose `sessions` breaks a role bound is refused with `grant_invalid`; the running build
/// serves.
#[test]
fn a_reload_refuses_a_bad_sessions_ask() {
    let fixture = Fixture::new();
    write_roles(fixture.data(), "\"admin\"");
    let mut serving = fixture.serving(&[]);
    let manifest = fixture.app().join("packages/plain/manifest.ts");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let changed =
        text.replace("server: 'server/index.ts',", "server: 'server/index.ts',\n    capabilities: { sessions: { start: ['admin'] } },");
    assert_ne!(text, changed, "the manifest of the fixture changed");
    std::fs::write(&manifest, changed).unwrap();
    serving.sighup();
    let line = serving.wait_line(reload_end);
    assert!(line.contains("event=\"reload_failed\"") && line.contains("grant_invalid"), "{line}");
    assert!(line.contains("plain") && line.contains("auth.managerRoles"), "{line}");
    drop(serving);
}

/// A `dev` start whose app package asks for a manager role in `sessions` stops with `grant_invalid`.
#[test]
fn dev_refuses_a_bad_sessions_ask() {
    let (dir, app, data) = dev_server::dev_copy();
    copy_dir(&Path::new(FIXTURE).join("packages/plain"), &app.join("packages/plain"));
    let manifest = app.join("packages/plain/manifest.ts");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let changed =
        text.replace("server: 'server/index.ts',", "server: 'server/index.ts',\n    capabilities: { sessions: { start: ['admin'] } },");
    assert_ne!(text, changed, "the manifest of the fixture changed");
    std::fs::write(&manifest, changed).unwrap();
    std::fs::create_dir(&data).unwrap();
    std::fs::set_permissions(&data, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    write_roles(&data, "\"admin\"");
    let refused = exit_output(&mut dev_server::dev_command(&app, &data));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_ne!(refused.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains("grant_invalid") && stderr.contains("plain"), "{stderr}");
    drop(dir);
}

/// The grant listing has a `sessions` line with its asked value, for a package of the app and for an operator package;
/// the JSON has the same values.
#[test]
fn the_listing_shows_sessions() {
    let fixture = Fixture::new();
    copy_dir(&Path::new(FIXTURE).join("sessioner-1.0.0"), &fixture.root.path().join("sessioner-1.0.0"));
    write_roles(fixture.data(), "\"admin\"");
    let manifest = fixture.app().join("packages/plain/manifest.ts");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let changed =
        text.replace("server: 'server/index.ts',", "server: 'server/index.ts',\n    capabilities: { sessions: { start: ['member'] } },");
    assert_ne!(text, changed, "the manifest of the fixture changed");
    std::fs::write(&manifest, changed).unwrap();
    drop(start_once(&fixture));
    fixture.op(&["install", &fixture.spec("sessioner-1.0.0"), "--grant", "sessioner:sessions"]).done();

    let plain = json!({"start": ["member"], "create": null, "demo": null});
    let sessioner = json!({"start": ["member", "guest"], "create": "guest", "demo": {"maxStartsPerHour": null}});
    for (package, asked) in [("plain", &plain), ("sessioner", &sessioner)] {
        let shown = fixture.grants_op(&["grants", package]).ok();
        assert_eq!((&shown["capabilities"]["sessions"], &shown["grants"]["sessions"]), (asked, asked), "{shown}");
        let listed = Run::of(ferrobase(&["package", "grants", package, "--data"]).arg(fixture.data()));
        assert_eq!(listed.code, Some(0), "{}", listed.stderr);
        let line = format!("  sessions  asked {asked}  granted {asked}");
        assert!(listed.stdout.lines().any(|text| text == line), "{line:?} in {}", listed.stdout);
    }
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
    assert_eq!(
        granted,
        json!({"package": "sqluser", "capability": "sql", "grants": {"fetch": [], "sql": true, "listen": [], "sessions": null}})
    );
    assert_eq!(get_async(&serving.url(), "/api/sqluser/sql").await, granted_call());
    assert_eq!(fixture.grants("sqluser"), SQLUSER_GRANTED);

    // After a restart the state of the row is the one in force.
    drop(serving);
    let mut serving = fixture.serving(&[]);
    assert_eq!(get_async(&serving.url(), "/api/sqluser/sql").await, granted_call());

    // Ruling 27: a seed run and a same-set `SIGHUP` do not undo a revoke.
    fixture.grants_op_async(&["revoke", "sqluser:sql"]).await.ok();
    let seeded = ferrobase_log::spawn_blocking({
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

/// R19: `package revoke <pkg>:sessions` on a running server ends the live sessions of the package with the reason
/// `package_revoked`, after the swap; a revoke of another package leaves them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_revoke_of_sessions_ends_them() {
    let fixture = Fixture::with_sqluser(false);
    copy_dir(&Path::new(FIXTURE).join("starter-1.0.0"), &fixture.root.path().join("starter-1.0.0"));
    common::write_session_roles(fixture.data());
    fixture.op(&["install", &fixture.spec("starter-1.0.0"), "--grant", "starter:sessions"]).done();
    let fixture = Arc::new(fixture);
    let serving = fixture.serving(&[]);
    let (url, data) = (serving.url(), fixture.data().to_path_buf());
    let (session, _) = ferrobase_log::spawn_blocking(move || common::demo_session(&url, &data, "starter", "rva")).await.unwrap();

    fixture.grants_op_async(&["revoke", "sqluser:sql"]).await.ok();
    assert_eq!(common::session_end(fixture.data(), &session), None, "a revoke of another package keeps the session");
    fixture.grants_op_async(&["revoke", "starter:sessions"]).await.ok();
    assert_eq!(common::session_end(fixture.data(), &session).as_deref(), Some("package_revoked"));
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
    let install = ferrobase_log::spawn({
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
    let revoke = ferrobase_log::spawn({
        let fixture = fixture.clone();
        async move { fixture.grants_op_async(&["revoke", "sqluser:sql"]).await }
    });
    serving.wait_line(event("grant_change_gate"));
    let seeded = ferrobase_log::spawn_blocking({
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
/// One request on the control socket of the server on `data`.
async fn control_call(data: &Path, op: &str, args: Value) -> Value {
    let path = ferrobase_auth::control::socket_path_with(data, &ferrobase_auth::test_support::process_home().short_dirs())
        .unwrap()
        .expect("a control socket");
    let stream = std::os::unix::net::UnixStream::connect(path).unwrap();
    ferrobase_auth::control::call(stream, &json!({"v": 1, "op": op, "args": args})).await.unwrap()
}

/// A listener on the loopback address that takes one connection, reads its request, tells the test (`arrived`) and
/// answers `200` when the test sends on `release`: a fetch of the package waits on it.
fn held_listener() -> (u16, Receiver<()>, std::sync::mpsc::Sender<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (arrived, arrived_rx) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0u8; 1024];
        let _ = std::io::Read::read(&mut stream, &mut request).unwrap();
        arrived.send(()).unwrap();
        release_rx.recv().unwrap();
        stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok").unwrap();
    });
    (port, arrived_rx, release)
}

/// Ruling 20: a call that runs when a grant is revoked keeps the old grant until it ends, and the next call has the new
/// one. The call of `holder` runs `sql`, waits on a fetch that the test holds, and runs `sql` again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_in_flight_keeps_the_old_grant() {
    let fixture = Arc::new(Fixture::new());
    drop(start_once(&fixture));
    let serving = fixture.serving(&[]);
    fixture.op_async(&["install", &fixture.spec("holder-1.0.0"), "--grant-all"]).await.done();
    assert_eq!(get_async(&serving.url(), "/api/holder/sql").await, json!({"n": 1}));
    let (port, arrived, release) = held_listener();
    let held = ferrobase_log::spawn_blocking({
        let url = serving.url();
        move || get_json(&url, &format!("/api/holder/held?port={port}"))
    });
    ferrobase_log::spawn_blocking(move || arrived.recv_timeout(HANG_GUARD)).await.unwrap().expect("the call reached its fetch");
    fixture.grants_op_async(&["revoke", "holder:sql"]).await.ok();
    assert_eq!(get_async(&serving.url(), "/api/holder/sql").await, json!({"n": "capability_missing"}), "the next call");
    release.send(()).unwrap();
    assert_eq!(held.await.unwrap(), json!({"first": 1, "status": 200, "second": 1}), "the call in flight");
    drop(serving);
}

/// R19, review I2: a route call of the old pool that starts a session after a revoke of `sessions` is refused
/// (`capability_missing`) and writes no row. The call of `waiter` waits on a fetch that the test holds until the revoke
/// answered, then starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_in_flight_across_a_revoke_is_refused() {
    let fixture = Fixture::new();
    copy_dir(&Path::new(FIXTURE).join("waiter-1.0.0"), &fixture.root.path().join("waiter-1.0.0"));
    common::write_session_roles(fixture.data());
    drop(start_once(&fixture));
    let fixture = Arc::new(fixture);
    let serving = fixture.serving(&[]);
    fixture.op_async(&["install", &fixture.spec("waiter-1.0.0"), "--grant-all"]).await.done();
    let data = fixture.data().to_path_buf();
    let user = ferrobase_log::spawn_blocking(move || common::demo_user(&data, "waiter", "wta")).await.unwrap();
    let (port, arrived, release) = held_listener();
    let held = ferrobase_log::spawn_blocking({
        let (url, body) = (serving.url(), json!({"user": user}).to_string());
        move || {
            let answer = ureq::post(&format!("{url}/api/waiter/start-held?port={port}"))
                .set("content-type", "application/json")
                .send_string(&body)
                .unwrap();
            serde_json::from_str::<Value>(&answer.into_string().unwrap()).unwrap()
        }
    });
    ferrobase_log::spawn_blocking(move || arrived.recv_timeout(HANG_GUARD)).await.unwrap().expect("the call reached its fetch");
    fixture.grants_op_async(&["revoke", "waiter:sessions"]).await.ok();
    release.send(()).unwrap();
    let answer = held.await.unwrap();
    assert_eq!(answer["code"], "capability_missing", "{answer}");
    assert_eq!(common::package_sessions_of(fixture.data(), &user), Vec::<String>::new(), "no row");
    drop(serving);
}

/// A revoke of `fetch` on a running server is seen by the next call (`Place::side_context` reads the generation that the
/// swap made), and a grant gives it back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_fetch_revoke_is_seen_by_the_next_call() {
    let fixture = Arc::new(Fixture::new());
    drop(start_once(&fixture));
    let serving = fixture.serving(&[]);
    fixture.op_async(&["install", &fixture.spec("fetcher-1.0.0"), "--grant-all"]).await.done();
    let (port, arrived, release) = held_listener();
    release.send(()).unwrap();
    let path = format!("/api/fetcher/fetch?port={port}");
    let first = ferrobase_log::spawn_blocking({
        let (url, path) = (serving.url(), path.clone());
        move || get_json(&url, &path)
    });
    ferrobase_log::spawn_blocking(move || arrived.recv_timeout(HANG_GUARD)).await.unwrap().expect("the fetch arrived");
    assert_eq!(first.await.unwrap(), json!({"status": 200}));
    fixture.grants_op_async(&["revoke", "fetcher:fetch"]).await.ok();
    assert_eq!(get_async(&serving.url(), &path).await, json!({"code": "capability_missing"}));
    drop(serving);
}

/// GC2, seed part (F3): the seed pool of a running server has the revoked grant. The seed of `seeder` runs `sql`: it
/// fails after a revoke, and it ends when the grant is given again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_seed_run_has_the_revoked_grant() {
    let fixture = Arc::new(Fixture::new());
    drop(start_once(&fixture));
    let serving = fixture.serving(&[]);
    fixture.op_async(&["install", &fixture.spec("seeder-1.0.0"), "--grant-all"]).await.done();
    fixture.grants_op_async(&["revoke", "seeder:sql"]).await.ok();
    let run_seed = |fixture: &Arc<Fixture>| {
        let fixture = fixture.clone();
        ferrobase_log::spawn_blocking(move || fixture.seed())
    };
    let refused = run_seed(&fixture).await.unwrap();
    assert_ne!(refused.code, Some(0), "the seed ran with no grant: {}\n{}", refused.stdout, refused.stderr);
    assert!(
        refused.stdout.contains("capability_missing") || refused.stderr.contains("capability_missing"),
        "{}\n{}",
        refused.stdout,
        refused.stderr
    );
    fixture.grants_op_async(&["grant", "seeder:sql"]).await.ok();
    let seeded = run_seed(&fixture).await.unwrap();
    assert_eq!(seeded.code, Some(0), "{}\n{}", seeded.stdout, seeded.stderr);
    drop(serving);
}

/// M2 of the final review: a same-version `SIGHUP` that changes the `capabilities` of the manifest of an app package puts
/// the new grant in the pool and in its row, so `package grants` shows what is in force.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reload_records_the_grants_of_an_app_package() {
    let fixture = Arc::new(Fixture::new());
    drop(start_once(&fixture));
    let mut serving = fixture.serving(&[]);
    assert_eq!(get_async(&serving.url(), "/api/plain/sql").await, missing_call());
    let manifest = fixture.app().join("packages/plain/manifest.ts");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let changed = text.replace("server: 'server/index.ts',", "server: 'server/index.ts',\n    capabilities: { sql: true },");
    assert_ne!(text, changed, "the manifest of the fixture changed");
    std::fs::write(&manifest, changed).unwrap();
    serving.sighup();
    let line = serving.wait_line(reload_end);
    assert!(line.contains("event=\"reloaded\""), "{line}");
    assert_eq!(get_async(&serving.url(), "/api/plain/sql").await, json!({"n": 1}), "the pool");
    let shown = fixture.grants_op_async(&["grants", "plain"]).await.ok();
    assert_eq!(shown["capabilities"], json!({"fetch": [], "sql": true, "listen": [], "sessions": null}), "{shown}");
    assert_eq!(shown["grants"], json!({"fetch": [], "sql": true, "listen": [], "sessions": null}), "{shown}");
    assert_eq!(fixture.grants("plain"), r#"{"fetch":[],"sql":true,"listen":[],"sessions":null}"#, "the row");
}

/// M1 of the final review: the grant that a live change puts in the pool comes from the manifest of the directory, as a
/// reload has it. `holder` asks for `fetch` and `sql`; its directory is edited to ask for `fetch` only and the server
/// reloads; a revoke of `fetch` must not give `sql` back to code that no longer asks for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_change_does_not_exceed_the_manifest_of_the_directory() {
    let fixture = Arc::new(Fixture::new());
    drop(start_once(&fixture));
    let mut serving = fixture.serving(&[]);
    fixture.op_async(&["install", &fixture.spec("holder-1.0.0"), "--grant-all"]).await.done();
    assert_eq!(get_async(&serving.url(), "/api/holder/sql").await, json!({"n": 1}));
    let manifest = fixture.root.path().join("holder-1.0.0/manifest.ts");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let narrowed = text.replace("capabilities: { fetch: ['127.0.0.1'], sql: true }", "capabilities: { fetch: ['127.0.0.1'] }");
    assert_ne!(text, narrowed, "the manifest of the fixture changed");
    std::fs::write(&manifest, narrowed).unwrap();
    serving.sighup();
    let line = serving.wait_line(reload_end);
    assert!(line.contains("event=\"reloaded\""), "{line}");
    assert_eq!(get_async(&serving.url(), "/api/holder/sql").await, json!({"n": "capability_missing"}), "the reload");
    fixture.grants_op_async(&["revoke", "holder:fetch"]).await.ok();
    assert_eq!(get_async(&serving.url(), "/api/holder/sql").await, json!({"n": "capability_missing"}), "after the revoke");
}

/// The swap of a revoke takes the bundle that the pool serves, not the one of the start: after a `SIGHUP` with changed code
/// and then a revoke, the new code still serves, and the grant is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoke_after_a_reload_keeps_the_new_code() {
    let fixture = Arc::new(Fixture::new());
    drop(start_once(&fixture));
    let mut serving = fixture.serving(&[]);
    fixture.op_async(&["install", &fixture.spec("sqluser-1.0.0"), "--grant-all"]).await.done();
    let route = fixture.app().join("packages/demo/server/index.ts");
    let mut code = std::fs::read_to_string(&route).unwrap();
    code.push_str("\nroutes.get('/changed', async () => Response.json({ v: 2 }), { public: true })\n");
    std::fs::write(&route, code).unwrap();
    serving.sighup();
    let line = serving.wait_line(reload_end);
    assert!(line.contains("event=\"reloaded\""), "{line}");
    assert_eq!(get_async(&serving.url(), "/api/demo/changed").await, json!({"v": 2}), "the reload took the new code");
    fixture.grants_op_async(&["revoke", "sqluser:sql"]).await.ok();
    assert_eq!(get_async(&serving.url(), "/api/demo/changed").await, json!({"v": 2}), "the new code serves after the revoke");
    assert_eq!(get_async(&serving.url(), "/api/sqluser/sql").await, missing_call());
    // A later reload keeps both.
    serving.sighup();
    let line = serving.wait_line(reload_end);
    assert!(line.contains("event=\"reloaded\""), "{line}");
    assert_eq!(get_async(&serving.url(), "/api/demo/changed").await, json!({"v": 2}));
    assert_eq!(get_async(&serving.url(), "/api/sqluser/sql").await, missing_call());
}

/// The op on the server refuses a grant text that is not `<package>:<capability>` with `invalid_grant`, and writes nothing
/// (the CLI refuses it first, so this call goes to the control socket).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_server_op_refuses_a_bad_grant_text() {
    let fixture = Arc::new(Fixture::with_sqluser(false));
    let serving = fixture.serving(&[]);
    let before = fixture.rows();
    for text in ["sqluser:net", "sqluser", ":sql"] {
        let answer = control_call(fixture.data(), "package.revoke", json!({"grant": text})).await;
        assert_eq!(answer["ok"], true, "{text}: {answer}");
        assert_eq!(answer["result"]["refused"]["code"], "invalid_grant", "{text}: {answer}");
        assert_eq!(fixture.rows(), before, "{text}: a refusal writes nothing");
    }
    drop(serving);
}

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
