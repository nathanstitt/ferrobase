//! The operations of a start and of a `SIGHUP` (plan 4c, Task 13): the refusals of a start (`package_ahead`,
//! `package_removed`, `package_source_gone`) that change no byte, the start-time `base_set` operation of
//! `--allow-downgrade` and `--allow-uninstall`, the record of an operation that a kill cut, the `SIGHUP` that runs a
//! change of the base set as an operation, and the clean-up of `<data>/packages/ops/`. The tests run the real binary on a
//! copy of `tests/fixtures/ops` (the fixture of Task 11).
//!
//! Test rules: no sleep, no poll, no time bound, no random input, no fixed port. Data and app directories are `tempdir`s
//! with mode 0700. A test waits on the ready line, a log line, the answer of a command, a frame or the exit of a process;
//! `HANG_GUARD` is a failure path only.
use crate::common;

use std::{
    io::{BufRead as _, BufReader, Write as _},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, mpsc::Receiver},
};

use common::{Server, copy_dir, exit_output, ferrobase, token_for};
use ferrobase_sync::test_support::{Client, HANG_GUARD};
use serde_json::{Value, json};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ops");
const PUBLIC_URL: &str = "http://localhost";
/// The id of a row of `_package_ops` that a test writes as a process that died would leave it.
const CRASHED: &str = "01MA2F0000000000000000CRSH";

/// A copy of the fixture (the app and the operator directories) and an empty data directory.
struct Fixture {
    root: tempfile::TempDir,
    data: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Fixture {
        let root = ferrobase_testlog::private_tempdir();
        copy_dir(Path::new(FIXTURE), root.path());
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
        std::os::unix::fs::symlink(modules, root.path().join("app/node_modules")).unwrap();
        Fixture { root, data: ferrobase_testlog::private_tempdir() }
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

    /// Copies the directory `name` of the fixture into `app/packages/<package>`.
    fn add_package(&self, name: &str, package: &str) {
        copy_dir(&self.root.path().join(name), &self.app().join("packages").join(package));
    }

    /// Lays the files of demo 1.0.1 (a third migration, `demo_tags`) over demo 1.0.0.
    fn demo_1_0_1(&self) {
        copy_dir(&self.root.path().join("demo-1.0.1"), &self.app().join("packages/demo"));
    }

    /// Puts back the files of demo 1.0.0: the app is older than the data directory.
    fn demo_1_0_0(&self) {
        let demo = self.app().join("packages/demo");
        std::fs::remove_file(demo.join("migrations/0003_tags.sql")).unwrap();
        for file in ["manifest.ts", "schema.ts"] {
            std::fs::copy(Path::new(FIXTURE).join("app/packages/demo").join(file), demo.join(file)).unwrap();
        }
    }

    /// `ferrobase package <args> --app <app> --data <data> --json`, through the server that holds the data directory.
    fn op(&self, args: &[&str]) -> Run {
        let mut command = ferrobase(&["package"]);
        command.args(args).arg("--app").arg(self.app()).arg("--data").arg(self.data()).arg("--json");
        Run::of(&mut command)
    }

    /// [`Fixture::op`] on a blocking thread, for a test that keeps a socket open meanwhile.
    async fn op_async(self: &Arc<Self>, args: &[&str]) -> Run {
        let (fixture, args) = (self.clone(), args.iter().map(ToString::to_string).collect::<Vec<_>>());
        ferrobase_log::spawn_blocking(move || fixture.op(&args.iter().map(String::as_str).collect::<Vec<_>>())).await.unwrap()
    }

    fn serve_command(&self, env: &[(&str, &str)], args: &[&str]) -> Command {
        let mut command = ferrobase(&["serve", "--app", self.app().to_str().unwrap(), "--data", self.data().to_str().unwrap()]);
        command.args(["--port", "0", "--public-url", PUBLIC_URL, "--test-held-limits"]).args(args).env("RUST_LOG", "info");
        for (name, value) in env {
            command.env(name, value);
        }
        command
    }

    /// Starts `ferrobase serve` with `env` and `args` and waits for its ready line.
    fn serve(&self, env: &[(&str, &str)], args: &[&str]) -> Serving {
        Serving::start(self.serve_command(env, args))
    }

    /// A start of `serve` that must stop with no ready line: its exit status and its stderr.
    fn refused_start(&self, env: &[(&str, &str)], args: &[&str]) -> (std::process::ExitStatus, String) {
        let output = exit_output(&mut self.serve_command(env, args));
        (output.status, String::from_utf8(output.stderr).unwrap())
    }

    /// A start and an orderly stop: the database and its auth tables exist.
    fn started(self) -> Fixture {
        drop(self.serve(&[], &[]));
        self
    }

    /// The bytes of the database file and of its WAL file, and the rows of `_package_ops`: what a refused start must leave
    /// as it was.
    fn state(&self) -> (String, Option<String>, Vec<Vec<String>>) {
        let digest = |bytes: Vec<u8>| data_encoding::HEXLOWER.encode(&<sha2::Sha256 as sha2::Digest>::digest(bytes));
        let db = digest(std::fs::read(self.data().join("db/data.sqlite")).unwrap());
        // A read-only open (this check's own too) leaves an empty WAL file: empty and absent are the same state.
        let wal = std::fs::read(self.data().join("db/data.sqlite-wal")).ok().filter(|bytes| !bytes.is_empty()).map(digest);
        (db, wal, ops_rows(self.data()))
    }
}

/// The end of one command.
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Run {
    /// The end of `command`, under `HANG_GUARD`: a command that waits for ever fails the test.
    fn of(command: &mut Command) -> Run {
        let output = common::guarded_output(command);
        Run {
            code: output.status.code(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }

    /// The JSON of an operation that ended `done`.
    fn done(&self) -> Value {
        let value: Value = serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not one JSON document ({e}): {}\nstderr: {}", self.stdout, self.stderr));
        assert_eq!((self.code, value["state"].as_str()), (Some(0), Some("done")), "{}\nstderr: {}", self.stdout, self.stderr);
        value
    }
}

/// A `serve` that runs, its ready line and the lines of its log. Its drop stops it in order (`SIGTERM`).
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

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.server.url)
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

    /// Sends `SIGHUP` to the process.
    fn sighup(&self) {
        let pid = nix::unistd::Pid::from_raw(i32::try_from(self.server.child.id()).unwrap());
        nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGHUP).unwrap();
    }

    /// Waits for the exit of the process (it was not asked to stop), and gives its status.
    fn exit(mut self) -> std::process::ExitStatus {
        common::wait_guarded(&mut self.server.child).unwrap()
    }
}

/// The status and the body of a `GET`.
fn get(url: &str) -> (u16, Vec<u8>) {
    let read = |response: ureq::Response| {
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut response.into_reader(), &mut bytes).unwrap();
        bytes
    };
    match ureq::get(url).call() {
        Ok(response) => (response.status(), read(response)),
        Err(ureq::Error::Status(code, response)) => (code, read(response)),
        Err(error) => panic!("{url}: {error}"),
    }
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

/// The names of `sqlite_schema` that start with `prefix` (a bound range, no SQL text from a value).
fn objects(data: &Path, prefix: &str) -> Vec<String> {
    let end = format!("{prefix}\u{10FFFF}");
    strings(&database(data), "SELECT name FROM sqlite_schema WHERE name >= ?1 AND name < ?2 ORDER BY name", [prefix, end.as_str()])
        .into_iter()
        .map(|row| row[0].clone())
        .collect()
}

/// The (name, origin, version) of each row of `_packages`.
fn packages(data: &Path) -> Vec<Vec<String>> {
    strings(&database(data), "SELECT name, origin, version FROM _packages ORDER BY name", [])
}

/// The (kind, state, actor) of each row of `_package_ops`, newest first.
fn ops_rows(data: &Path) -> Vec<Vec<String>> {
    strings(&database(data), "SELECT kind, state, actor FROM _package_ops ORDER BY rowid DESC", [])
}

/// The error code of each row of `_package_ops`, newest first.
fn ops_codes(data: &Path) -> Vec<String> {
    strings(&database(data), "SELECT coalesce(json_extract(error, '$.code'), '') FROM _package_ops ORDER BY rowid DESC", [])
        .into_iter()
        .map(|row| row[0].clone())
        .collect()
}

/// The database file of the backup set of the newest row of `_package_ops`; the set has its seal.
fn backup_db(data: &Path) -> PathBuf {
    let backup = strings(&database(data), "SELECT coalesce(backup, '') FROM _package_ops ORDER BY rowid DESC LIMIT 1", []);
    let backup: Value = serde_json::from_str(&backup[0][0]).unwrap_or_else(|error| panic!("no backup ({error}): {backup:?}"));
    let set = data.join("backups/pre-migration/sets").join(backup["set"].as_str().unwrap());
    assert!(set.join("seal").is_file(), "{backup}");
    set.join("db.sqlite")
}

/// Writes a row of `_package_ops` that a process that died in the hold would leave: `running`, step `migrate`.
fn crashed_row(data: &Path) {
    ferrobase_data::connection::open(data.join("db/data.sqlite"))
        .unwrap()
        .execute(
            "INSERT INTO _package_ops (id, kind, plan, state, started_at, actor, step) VALUES (?1, 'install', '{}', 'running', 0, 'cli', 'migrate')",
            [CRASHED],
        )
        .unwrap();
}

/// A socket with `hello` of `token` and the fields `fields`, and its first answer.
async fn hello(port: u16, token: &str, fields: Value) -> (Client, Value) {
    let mut client = Client::connect_raw(port).await;
    let mut frame = json!({"t": "hello", "protocol": 9, "token": token});
    for (key, value) in fields.as_object().unwrap() {
        frame[key] = value.clone();
    }
    client.send(frame).await;
    let answer = client.next().await;
    (client, answer)
}

/// A socket whose `hello` with `fields` got `ready`.
async fn ready(port: u16, token: &str, fields: Value) -> (Client, Value) {
    let (client, answer) = hello(port, token, fields).await;
    assert_eq!(answer["t"], "ready", "{answer}");
    (client, answer)
}

/// The token of a user `ann`, made through the server that runs.
async fn token(data: &Path) -> String {
    let data = data.to_path_buf();
    ferrobase_log::spawn_blocking(move || token_for(&data, "ann")).await.unwrap()
}

/// The close of `client` is 4005 `generation_changed`.
async fn closed_4005(client: &mut Client) {
    let close = client.read_close().await;
    assert_eq!(close.as_ref().map(|(code, reason)| (*code, reason.as_str())), Some((4005, "generation_changed")), "{close:?}");
}

/// The gate of a test hook: connects to `<data>/test-gate.sock` and sends one line, which lets the held step go on.
fn open_gate(data: &Path) {
    let mut stream = std::os::unix::net::UnixStream::connect(data.join("test-gate.sock")).unwrap();
    stream.write_all(b"go\n").unwrap();
}

/// `line` is the last line of a reload: it reloaded, it ran an operation, or it was refused.
fn reload_end(line: &str) -> bool {
    ["reloaded", "reload_operation", "base_set_changed", "base_set_refused", "schema_changed", "reload_failed"]
        .iter()
        .any(|event| line.contains(&format!("event=\"{event}\"")))
}

/// The client build id that the page `/` of `serving` names (its meta tag).
fn page_build(serving: &Serving) -> String {
    let page = String::from_utf8(get(&serving.url("/")).1).unwrap();
    let marker = "<meta name=\"ferrobase-build\" content=\"";
    let start = page.find(marker).unwrap_or_else(|| panic!("no build meta tag: {page}")) + marker.len();
    page[start..].split('"').next().unwrap().to_string()
}

/// T1 (ruling 9): an app older than the data directory stops the start with `package_ahead` and changes no byte; with
/// `--allow-downgrade demo` the start runs the down of 0003 from the ledger as a `base_set` operation with a backup.
#[test]
fn an_older_app_stops_with_package_ahead() {
    let fixture = Fixture::new();
    fixture.demo_1_0_1();
    let fixture = fixture.started();
    assert_eq!(objects(fixture.data(), "demo_tags"), ["demo_tags"]);
    fixture.demo_1_0_0();

    let before = fixture.state();
    let (status, stderr) = fixture.refused_start(&[], &[]);
    assert!(!status.success(), "{stderr}");
    assert!(stderr.contains("package_ahead") && stderr.contains("demo") && stderr.contains("--allow-downgrade demo"), "{stderr}");
    assert_eq!(fixture.state(), before, "a refused start writes nothing");

    let mut serving = fixture.serve(&[], &["--allow-downgrade", "demo"]);
    // Ruling 9: the start prints the loss list in its log (the lines of the start come before the ready line).
    let loss = serving.wait_line(|line| line.contains("start_data_loss"));
    assert!(loss.contains("demo_tags") && loss.contains("0003_tags"), "{loss}");
    drop(serving);
    assert_eq!(ops_rows(fixture.data()), [vec!["base_set".to_string(), "done".into(), "start".into()]]);
    assert!(objects(fixture.data(), "demo_tags").is_empty(), "the down of 0003 ran");
    assert_eq!(packages(fixture.data()).iter().find(|row| row[0] == "demo").map(|row| row[2].clone()), Some("1.0.0".to_string()));
    let ledger = strings(&database(fixture.data()), "SELECT name FROM _migrations WHERE package = 'demo' ORDER BY name", []);
    assert_eq!(ledger, [vec!["0001_init.sql".to_string()], vec!["0002_search.sql".to_string()]]);
    let set = backup_db(fixture.data());
    let kept = strings(&database_file(&set), "SELECT name FROM sqlite_schema WHERE name = 'demo_tags'", []);
    assert_eq!(kept.len(), 1, "the backup holds the table of 0003");
}

/// A read-only connection to the database file `file`.
fn database_file(file: &Path) -> rusqlite::Connection {
    ferrobase_data::connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

/// T2 (ruling 8): an app that lost a package directory stops the start with `package_removed` and changes no byte; with
/// `--allow-uninstall applater` the start drops it as a `base_set` operation, with a backup that holds its rows.
#[test]
fn a_lost_directory_stops_with_package_removed() {
    let fixture = Fixture::new().started();
    ferrobase_data::connection::open(fixture.data().join("db/data.sqlite"))
        .unwrap()
        .execute("INSERT INTO applater_things (id, name) VALUES ('thing1', 'kept in the backup')", [])
        .unwrap();
    std::fs::remove_dir_all(fixture.app().join("packages/applater")).unwrap();

    let before = fixture.state();
    let (status, stderr) = fixture.refused_start(&[], &[]);
    assert!(!status.success(), "{stderr}");
    assert!(
        stderr.contains("package_removed") && stderr.contains("start with --allow-uninstall applater to drop its data, or restore it"),
        "{stderr}"
    );
    assert_eq!(fixture.state(), before, "a refused start writes nothing");

    drop(fixture.serve(&[], &["--allow-uninstall", "applater"]));
    assert_eq!(ops_rows(fixture.data()), [vec!["base_set".to_string(), "done".into(), "start".into()]]);
    assert!(objects(fixture.data(), "applater_").is_empty(), "{:?}", objects(fixture.data(), "applater_"));
    assert!(!packages(fixture.data()).iter().any(|row| row[0] == "applater"), "{:?}", packages(fixture.data()));
    let set = backup_db(fixture.data());
    let kept = strings(&database_file(&set), "SELECT name FROM applater_things", []);
    assert_eq!(kept, [vec!["kept in the backup".to_string()]], "the backup restores the rows of applater");
}

/// R19: an app package that starts sessions and leaves the app between two starts: the second start ends its live
/// sessions with the reason `package_revoked` before it serves. A session of another kind stays live.
#[test]
fn a_removed_app_package_ends_its_sessions() {
    let fixture = Fixture::new();
    let grants = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/grants");
    copy_dir(&grants.join("starter-1.0.0"), &fixture.app().join("packages/starter"));
    common::write_session_roles(fixture.data());
    let serving = fixture.serve(&[], &[]);
    let (session, _) = common::demo_session(&serving.server.url, fixture.data(), "starter", "rma");
    token_for(fixture.data(), "rmb");
    drop(serving);
    assert_eq!(common::session_end(fixture.data(), &session), None, "a stop ends no session");

    std::fs::remove_dir_all(fixture.app().join("packages/starter")).unwrap();
    let serving = fixture.serve(&[], &["--allow-uninstall", "starter"]);
    assert_eq!(common::session_end(fixture.data(), &session).as_deref(), Some("package_revoked"));
    let live: i64 = database(fixture.data())
        .query_row("SELECT count(*) FROM _sessions WHERE kind <> 'package' AND ended_at IS NULL", [], |row| row.get(0))
        .unwrap();
    assert!(live >= 1, "the session of the token stays live");
    drop(serving);
}

/// T3 (ruling 4): an operator directory that moved stops the start with `package_source_gone` and changes no byte; the
/// twin: back in its place, the start passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_moved_operator_directory_stops_the_start() {
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&[], &[]);
    fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await.done();
    drop(serving);
    let (home, moved) = (fixture.root.path().join("extra-1.0.0"), fixture.root.path().join("extra-moved"));
    std::fs::rename(&home, &moved).unwrap();

    let before = fixture.state();
    let (status, stderr) = fixture.refused_start(&[], &[]);
    assert!(!status.success(), "{stderr}");
    assert!(stderr.contains("package_source_gone") && stderr.contains("extra"), "{stderr}");
    assert_eq!(fixture.state(), before, "a refused start writes nothing");

    std::fs::rename(&moved, &home).unwrap();
    let serving = fixture.serve(&[], &[]);
    assert_eq!(get(&serving.url("/api/extra/hello")), (200, b"extra 1.0.0".to_vec()));
}

/// T4 (ruling 28): a kill inside the migration transaction of an install leaves a `running` row; the next start marks it
/// `interrupted`, and SQLite rolled the change back. The twin: a start-time `base_set` operation killed the same way runs
/// again at the next start and ends `done`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kill_in_the_hold_is_interrupted_at_the_next_start() {
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&[("FERROBASE_TEST_OP_FAULT", "kill-in-hold")], &[]);
    let install = ferrobase_log::spawn({
        let fixture = fixture.clone();
        async move { fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await }
    });
    let status = ferrobase_log::spawn_blocking(move || serving.exit()).await.unwrap();
    assert!(!status.success(), "the process aborted: {status}");
    drop(install.await.unwrap());
    assert_eq!(ops_rows(fixture.data()), [vec!["install".to_string(), "running".into(), cli_actor()]]);

    drop(fixture.serve(&[], &[]));
    assert_eq!(ops_rows(fixture.data()), [vec!["install".to_string(), "interrupted".into(), cli_actor()]]);
    assert_eq!(ops_codes(fixture.data()), ["interrupted"]);
    assert!(objects(fixture.data(), "extra_").is_empty(), "{:?}", objects(fixture.data(), "extra_"));
    assert!(!packages(fixture.data()).iter().any(|row| row[0] == "extra"), "{:?}", packages(fixture.data()));

    // The twin: a start that adds `more` is killed in its hold; the next start runs the change again.
    fixture.add_package("more", "more");
    let (status, stderr) = fixture.refused_start(&[("FERROBASE_TEST_OP_FAULT", "kill-in-hold")], &[]);
    assert!(!status.success(), "{stderr}");
    assert!(objects(fixture.data(), "more_").is_empty(), "SQLite rolled the kill back");
    let serving = fixture.serve(&[], &[]);
    assert_eq!(get(&serving.url("/api/more/hello")), (200, b"more 1.0.0".to_vec()));
    drop(serving);
    let rows = ops_rows(fixture.data());
    assert_eq!(
        rows[..2],
        [vec!["base_set".to_string(), "done".into(), "start".into()], vec!["base_set".to_string(), "interrupted".into(), "start".into()]]
    );
    assert_eq!(objects(fixture.data(), "more_items"), ["more_items"]);
}

/// T4b (ruling 28): a kill after the commit and before the end of the row: the next start marks the row
/// `done_with_errors` with `interrupted_after_commit`, and the package is installed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kill_after_the_commit_is_done_with_errors() {
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&[("FERROBASE_TEST_OP_FAULT", "kill-after-commit")], &[]);
    let install = ferrobase_log::spawn({
        let fixture = fixture.clone();
        async move { fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await }
    });
    let status = ferrobase_log::spawn_blocking(move || serving.exit()).await.unwrap();
    assert!(!status.success(), "the process aborted: {status}");
    drop(install.await.unwrap());

    let serving = fixture.serve(&[], &[]);
    assert_eq!(ops_rows(fixture.data()), [vec!["install".to_string(), "done_with_errors".into(), cli_actor()]]);
    assert_eq!(ops_codes(fixture.data()), ["interrupted_after_commit"]);
    assert!(packages(fixture.data()).iter().any(|row| row[0] == "extra" && row[1] == "operator"), "{:?}", packages(fixture.data()));
    assert_eq!(get(&serving.url("/api/extra/hello")), (200, b"extra 1.0.0".to_vec()));
}

/// The actor of an operation through the control socket: the CLI and the uid of its peer (M5 of the review of Task 12).
fn cli_actor() -> String {
    format!("cli:{}", ferrobase_auth::control::own_uid())
}

/// T4c (row 46): a refused start does not mark a `running` row (no byte changes); the next good start marks it.
#[test]
fn a_refused_start_does_not_mark_the_row() {
    let fixture = Fixture::new().started();
    crashed_row(fixture.data());
    std::fs::remove_dir_all(fixture.app().join("packages/applater")).unwrap();
    let before = fixture.state();
    let (status, stderr) = fixture.refused_start(&[], &[]);
    assert!(!status.success() && stderr.contains("package_removed"), "{stderr}");
    assert_eq!(fixture.state(), before, "a refused start writes nothing");
    assert_eq!(ops_rows(fixture.data()), [vec!["install".to_string(), "running".into(), "cli".into()]]);

    copy_dir(&Path::new(FIXTURE).join("app/packages/applater"), &fixture.app().join("packages/applater"));
    drop(fixture.serve(&[], &[]));
    assert_eq!(ops_rows(fixture.data()), [vec!["install".to_string(), "interrupted".into(), "cli".into()]]);
}

/// T5: a `SIGHUP` that finds a new package runs a `base_set` operation (actor `sighup`): the client gets 4005 and the
/// package serves. A `SIGHUP` is no operation request: its plan logs no `native_check_skipped` (M5 of the review of Task
/// 15 of plan 4e). The twin: with `--prebuilt`, the reload is refused with `base_set_changed` as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sighup_runs_a_base_set_change_as_an_operation() {
    let fixture = Arc::new(Fixture::new());
    let mut serving = fixture.serve(&[], &[]);
    let token = token(fixture.data()).await;
    let (mut client, _) = ready(serving.port(), &token, json!({})).await;
    assert_eq!(get(&serving.url("/api/more/hello")).0, 404);
    fixture.add_package("more", "more");
    serving.sighup();
    let line = serving.wait_line(reload_end);
    assert!(line.contains("event=\"reload_operation\""), "{line}");
    let skipped: Vec<&String> = serving.seen.iter().filter(|line| line.contains("native_check_skipped")).collect();
    assert!(skipped.is_empty(), "{skipped:?}");
    closed_4005(&mut client).await;
    assert_eq!(ops_rows(fixture.data()), [vec!["base_set".to_string(), "done".into(), "sighup".into()]]);
    assert_eq!(get(&serving.url("/api/more/hello")), (200, b"more 1.0.0".to_vec()));
    drop(serving);

    // The twin with `--prebuilt`: the build of the app without `more`.
    let fixture = Fixture::new();
    let out = ferrobase_testlog::private_tempdir();
    let built = ferrobase(&["build", "--app", fixture.app().to_str().unwrap(), "--out", out.path().to_str().unwrap()]).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut serving = fixture.serve(&[], &["--prebuilt", out.path().to_str().unwrap()]);
    fixture.add_package("more", "more");
    serving.sighup();
    let line = serving.wait_line(reload_end);
    assert!(line.contains("event=\"base_set_changed\""), "{line}");
    assert!(ops_rows(fixture.data()).is_empty(), "{:?}", ops_rows(fixture.data()));
    assert_eq!(get(&serving.url("/api/more/hello")).0, 404);
}

/// T6: a start with no change of the set writes no operation row (the first start of a database included).
#[test]
fn a_start_with_no_change_writes_no_operation() {
    let fixture = Fixture::new().started();
    drop(fixture.serve(&[], &[]));
    assert!(!packages(fixture.data()).is_empty());
    assert!(ops_rows(fixture.data()).is_empty(), "{:?}", ops_rows(fixture.data()));
}

/// T7 (ruling 50): a `SIGHUP` during an install waits for it; its `base_set` operation then runs and ends `done`, and it
/// keeps the operator package.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sighup_waits_for_an_operation_and_keeps_operator_packages() {
    let fixture = Arc::new(Fixture::new());
    let mut serving = fixture.serve(&[("FERROBASE_TEST_OP_FAULT", "hold-gate")], &[]);
    let install = ferrobase_log::spawn({
        let fixture = fixture.clone();
        async move { fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await }
    });
    serving.wait_line(|line| line.contains("operation_hold_gate"));
    fixture.add_package("more", "more");
    serving.sighup();
    serving.wait_line(|line| line.contains("reload_requested"));
    open_gate(fixture.data());
    install.await.unwrap().done();
    // The operation of the reload comes after the install, and holds the same gate.
    serving.wait_line(|line| line.contains("operation_hold_gate"));
    open_gate(fixture.data());
    let line = serving.wait_line(reload_end);
    assert!(line.contains("event=\"reload_operation\""), "{line}");
    assert_eq!(
        ops_rows(fixture.data()),
        [vec!["base_set".to_string(), "done".into(), "sighup".into()], vec!["install".to_string(), "done".into(), cli_actor()]]
    );
    let rows = packages(fixture.data());
    assert!(rows.iter().any(|row| row[0] == "more" && row[1] == "app"), "{rows:?}");
    assert!(rows.iter().any(|row| row[0] == "extra" && row[1] == "operator"), "{rows:?}");
}

/// T8 (ruling 20): a start removes each ULID-named directory of `<data>/packages/ops/`, and keeps a ULID-named link (and
/// its target) and a directory of another name, with one `warn` line each.
#[test]
fn the_start_removes_only_ulid_directories() {
    let fixture = Fixture::new();
    let ops = fixture.data().join("packages/ops");
    std::fs::create_dir_all(&ops).unwrap();
    for dir in [fixture.data().join("packages"), ops.clone()] {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let (built, linked) = ("01MA2F0000000000000000ABC1", "01MA2F0000000000000000ABC2");
    std::fs::create_dir(ops.join(built)).unwrap();
    std::fs::write(ops.join(built).join("index.html"), "old").unwrap();
    let outside = ferrobase_testlog::private_tempdir();
    std::fs::write(outside.path().join("kept.txt"), "kept").unwrap();
    std::os::unix::fs::symlink(outside.path(), ops.join(linked)).unwrap();
    std::fs::create_dir(ops.join("keep")).unwrap();

    let mut serving = fixture.serve(&[], &[]);
    assert!(!ops.join(built).exists(), "the ULID directory is removed");
    assert!(std::fs::symlink_metadata(ops.join(linked)).is_ok_and(|meta| meta.file_type().is_symlink()), "the link stays");
    assert!(outside.path().join("kept.txt").is_file(), "the target of the link stays");
    assert!(ops.join("keep").is_dir(), "a directory of another name stays");
    // One `warn` line for each kept entry, in the order of the directory listing.
    let kept = [serving.wait_line(|line| line.contains("ops_entry_kept")), serving.wait_line(|line| line.contains("ops_entry_kept"))];
    for name in [linked, "keep"] {
        assert_eq!(kept.iter().filter(|line| line.contains(&format!("ops/{name}\""))).count(), 1, "{name}: {kept:?}");
    }
}

/// I3 (review of Task 9): a ledger that does not give the schema version of the migration files of the app stops the
/// start with `schema_version_mismatch`; the twin: the same app with its own ledger starts.
#[test]
fn a_ledger_of_another_set_stops_the_start() {
    let fixture = Fixture::new().started();
    drop(fixture.serve(&[], &[]));
    ferrobase_data::connection::open(fixture.data().join("db/data.sqlite"))
        .unwrap()
        .execute(
            "INSERT INTO _migrations (package, name, checksum, applied_at, down, down_step, data_step) VALUES ('ghost', '0001_ghost.sql', 'ghost', 0, NULL, NULL, 0)",
            [],
        )
        .unwrap();
    let (status, stderr) = fixture.refused_start(&[], &[]);
    assert!(!status.success(), "{stderr}");
    assert!(stderr.contains("schema_version_mismatch"), "{stderr}");
}

/// I4 (review of Task 9): after a `SIGHUP` that changes a client file, the new page names the new client build, and a web
/// `hello` with it gets `ready` (the hub has the client build id of the new build).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_page_after_a_sighup_is_not_stale() {
    let fixture = Fixture::new();
    std::fs::create_dir_all(fixture.app().join("app")).unwrap();
    std::fs::write(fixture.app().join("app/index.tsx"), "export default function Index() {\n    return null\n}\n").unwrap();
    let mut serving = fixture.serve(&[], &[]);
    let token = token(fixture.data()).await;
    let old = page_build(&serving);
    std::fs::write(fixture.app().join("app/index.tsx"), "export default function Index() {\n    return 'changed'\n}\n").unwrap();
    serving.sighup();
    serving.wait_line(|line| line.contains("reloaded"));
    let new = page_build(&serving);
    assert_ne!(new, old, "the client build changed");
    ready(serving.port(), &token, json!({"platform": "web", "build": new})).await;
}

/// A `ping` on `client` gets its `pong`: the socket is open (ruling 45; an absence of 4005 shown by an event).
async fn ping_pong(client: &mut Client) {
    client.send(json!({"t": "ping"})).await;
    let answer = client.next().await;
    assert_eq!(answer["t"], "pong", "{answer}");
}

/// The number of backup sets of `<data>/backups/pre-migration` (0 when the directory is not there).
fn backup_sets(data: &Path) -> usize {
    std::fs::read_dir(data.join("backups/pre-migration/sets")).map_or(0, Iterator::count)
}

/// I1 of the review of Task 13: when the database of the start-time operation does not stop, the start records the row
/// and stops; it never opens the database a second time. The next start begins from a new process and finds the change.
#[test]
fn a_stop_failure_of_the_start_operation_stops_the_start() {
    let fixture = Fixture::new().started();
    fixture.add_package("more", "more");
    let (status, stderr) = fixture.refused_start(&[("FERROBASE_TEST_OP_FAULT", "stop-fail")], &[]);
    assert!(!status.success(), "{stderr}");
    assert!(stderr.contains("stop_failed"), "{stderr}");
    assert!(!stderr.contains("database open"), "the start opened the database a second time: {stderr}");
    assert_eq!(ops_rows(fixture.data()), [vec!["base_set".to_string(), "done_with_errors".into(), "start".into()]]);
    assert_eq!(ops_codes(fixture.data()), ["stop_failed"]);
    let serving = fixture.serve(&[], &[]);
    assert_eq!(get(&serving.url("/api/more/hello")), (200, b"more 1.0.0".to_vec()));
    drop(serving);
    assert_eq!(ops_rows(fixture.data()).len(), 1, "the change is in: no second operation");
}

/// M1 of the review of Task 13: an `--allow-uninstall` or `--allow-downgrade` that names a package with nothing to do is
/// named in one `warn` line, so a flag left in a service unit is seen.
#[test]
fn an_unused_allow_flag_is_named_in_a_warn_line() {
    let fixture = Fixture::new().started();
    let mut serving = fixture.serve(&[], &["--allow-uninstall", "demo", "--allow-downgrade", "applater"]);
    let first = serving.wait_line(|line| line.contains("allow_flag_unused"));
    let second = serving.wait_line(|line| line.contains("allow_flag_unused"));
    let lines = [first, second];
    for (flag, package) in [("--allow-uninstall", "demo"), ("--allow-downgrade", "applater")] {
        let named = lines.iter().filter(|line| line.contains(flag) && line.contains(&format!("package=\"{package}\""))).count();
        assert_eq!(named, 1, "{flag} {package}: {lines:?}");
    }
    drop(serving);
    assert!(ops_rows(fixture.data()).is_empty(), "{:?}", ops_rows(fixture.data()));
}

/// M5 of the review of Task 13: a `SIGHUP` operation whose task panics is reported as a failed operation, not as a stop.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_panicked_sighup_operation_is_failed() {
    let fixture = Fixture::new();
    let mut serving = fixture.serve(&[("FERROBASE_TEST_OP_FAULT", "task-panic")], &[]);
    fixture.add_package("more", "more");
    serving.sighup();
    let line = serving.wait_line(reload_end);
    assert!(line.contains("event=\"reload_operation\"") && line.contains("state=\"failed\""), "{line}");
    assert_eq!(ops_rows(fixture.data()), [vec!["base_set".to_string(), "failed".into(), "sighup".into()]]);
    assert_eq!(ops_codes(fixture.data()), ["operation_panicked"]);
}

/// M6 of the review of Task 13: a `SIGHUP` whose build has another schema version runs one web build (the operation's),
/// not a second one for the refused candidate. A change of rules only changes no table: the operation takes no backup.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sighup_with_new_rules_builds_the_app_once() {
    let fixture = Fixture::new();
    let mut serving = fixture.serve(&[], &[]);
    let token = token(fixture.data()).await;
    let (_, before) = ready(serving.port(), &token, json!({})).await;
    let schema = fixture.app().join("packages/applater/schema.ts");
    let text = std::fs::read_to_string(&schema).unwrap();
    let changed = text
        .replace("import { and, collection,", "import { and, collection, eq, user,")
        .replace("delete: () => and()", "delete: () => eq(user.role, 'admin')");
    assert_ne!(changed, text);
    std::fs::write(&schema, changed).unwrap();
    let sets = backup_sets(fixture.data());
    serving.sighup();
    serving.wait_line(|line| line.contains("reload_requested"));
    let mut builds = 0;
    let line = loop {
        let line = serving.wait_line(|line| line.contains("react compiler") || reload_end(line));
        if !reload_end(&line) {
            builds += 1;
            continue;
        }
        break line;
    };
    assert!(line.contains("event=\"reload_operation\"") && line.contains("state=\"done\""), "{line}");
    assert_eq!(builds, 1, "one web build for the reload");
    assert_eq!(backup_sets(fixture.data()), sets, "a change of rules takes no backup");
    let (_, after) = ready(serving.port(), &token, json!({})).await;
    assert_ne!(after["schemaVersion"], before["schemaVersion"], "the rules are in the schema version");
}

/// The ruling of the controller on Task 13: a `SIGHUP` operation that changes neither the data nor the schema version nor
/// the client build (here: a new setting of a package) takes no backup and closes no socket.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sighup_with_no_change_of_the_data_keeps_the_socket_and_takes_no_backup() {
    let fixture = Fixture::new();
    let mut serving = fixture.serve(&[], &[]);
    let token = token(fixture.data()).await;
    let (_, first) = ready(serving.port(), &token, json!({})).await;
    let version = first["schemaVersion"].as_str().unwrap().to_string();
    let (mut client, _) = ready(serving.port(), &token, json!({"schemaVersion": version})).await;
    let manifest = fixture.app().join("packages/demo/manifest.ts");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let changed = text.replace(
        "    server: 'server/index.ts',\n",
        "    server: 'server/index.ts',\n    config: { color: { type: 'string', default: 'blue', description: 'A color' } },\n",
    );
    assert_ne!(changed, text);
    std::fs::write(&manifest, changed).unwrap();
    let sets = backup_sets(fixture.data());
    serving.sighup();
    let line = serving.wait_line(reload_end);
    assert!(line.contains("event=\"reload_operation\"") && line.contains("state=\"done\""), "{line}");
    ping_pong(&mut client).await;
    assert_eq!(backup_sets(fixture.data()), sets, "no backup set");
    let backup = strings(&database(fixture.data()), "SELECT coalesce(backup, '') FROM _package_ops", []);
    assert_eq!(backup, [vec![String::new()]], "the row names no backup");
}

/// A database at core migration 0004 (no group tables, no `app_passwords`, no `users.deleted`, no `users.demo_package`,
/// and so none of the auth triggers that name those columns, no `audit`) that starts with a change of the package set:
/// the hold opens the database and runs `install` before the core migrations make those tables and the columns. SQLite
/// makes a trigger that names a missing column, and fails only a statement that runs it. The start ends `done`, the core
/// migrations 0005 to 0010 are in the ledger, both name triggers of `user_groups` exist, the revoke trigger of
/// `app_passwords` exists, `users` has the columns `deleted` and `demo_package`, `audit` exists, and each auth trigger
/// on `users` has its text.
#[test]
fn a_database_before_the_group_tables_starts_with_a_base_set_change() {
    let fixture = Fixture::new().started();
    // SQLite refuses to drop a column that a trigger names, so the triggers that name `deleted` or `demo_package` go
    // first, as in a database of before 0007.
    #[expect(
        clippy::disallowed_methods,
        reason = "a database of before 0008 has no audit, and the authorizer of ferrobase_data refuses a drop of audit"
    )]
    let plain = rusqlite::Connection::open(fixture.data().join("db/data.sqlite")).unwrap();
    plain
        .execute_batch(
            "DROP TABLE audit; DROP TABLE app_passwords; DROP TABLE group_members; DROP TABLE user_groups; \
             DROP INDEX \"ix_users:role,id\"; \
             DROP TRIGGER users_auth_columns_insert; DROP TRIGGER users_auth_change_deleted; DROP TRIGGER users_deleted_final; \
             ALTER TABLE users DROP COLUMN demo_package; ALTER TABLE users DROP COLUMN deleted; \
             DELETE FROM _migrations WHERE package = 'ferrobase' \
             AND name IN ('0005_groups.sql', '0006_app_passwords.sql', '0007_users_deleted.sql', '0008_audit.sql', \
             '0009_users_demo_package.sql', '0010_users_role_id.sql');",
        )
        .unwrap();
    drop(plain);
    let has_column = |data: &Path, column: &str| {
        strings(&database(data), "SELECT name FROM pragma_table_info('users') WHERE name = ?1", [column]).len() == 1
    };
    let has_deleted = |data: &Path| has_column(data, "deleted");
    assert!(!has_deleted(fixture.data()), "the database is at core 0004");
    assert!(!has_column(fixture.data(), "demo_package"), "the database is at core 0004");
    let audit = |data: &Path| objects(data, "audit");
    assert!(audit(fixture.data()).is_empty(), "the database is at core 0004");
    let groups = |data: &Path| objects(data, "user_groups");
    let app_passwords = |data: &Path| objects(data, "app_passwords");
    assert!(groups(fixture.data()).is_empty(), "the database is at core 0004");
    assert!(app_passwords(fixture.data()).is_empty(), "the database is at core 0004");
    fixture.add_package("more", "more");
    let serving = fixture.serve(&[], &[]);
    assert_eq!(get(&serving.url("/api/more/hello")), (200, b"more 1.0.0".to_vec()));
    drop(serving);
    assert_eq!(ops_rows(fixture.data()), [vec!["base_set".to_string(), "done".into(), "start".into()]]);
    let ledger = strings(
        &database(fixture.data()),
        "SELECT name FROM _migrations WHERE package = 'ferrobase' \
         AND name IN ('0005_groups.sql', '0006_app_passwords.sql', '0007_users_deleted.sql', '0008_audit.sql', \
         '0009_users_demo_package.sql', '0010_users_role_id.sql') ORDER BY name",
        [],
    );
    assert_eq!(
        ledger,
        [
            vec!["0005_groups.sql".to_string()],
            vec!["0006_app_passwords.sql".to_string()],
            vec!["0007_users_deleted.sql".to_string()],
            vec!["0008_audit.sql".to_string()],
            vec!["0009_users_demo_package.sql".to_string()],
            vec!["0010_users_role_id.sql".to_string()]
        ],
        "core 0005 to 0010 ran"
    );
    assert!(has_deleted(fixture.data()), "core 0007 adds users.deleted");
    assert!(audit(fixture.data()).contains(&"audit".to_string()), "core 0008 makes audit");
    assert!(has_column(fixture.data(), "demo_package"), "core 0009 adds users.demo_package");
    let mut expected: Vec<Vec<String>> = ferrobase_auth::schema::TRIGGERS
        .iter()
        .filter(|(name, _)| name.starts_with("users_"))
        .map(|(name, text)| vec![(*name).to_string(), (*text).to_string()])
        .collect();
    expected.sort();
    let made = strings(
        &database(fixture.data()),
        "SELECT name, sql FROM sqlite_schema WHERE type = 'trigger' AND tbl_name = 'users' ORDER BY name",
        [],
    );
    assert_eq!(made, expected, "each auth trigger on users, with its text");
    assert_eq!(
        groups(fixture.data()),
        ["user_groups", "user_groups_name_check_insert", "user_groups_name_check_update"],
        "the table and both name triggers"
    );
    assert_eq!(app_passwords(fixture.data()), ["app_passwords", "app_passwords_revoke"], "the table and its revoke trigger");
}

/// A start that changes the package set (a new package) with a pending app file: the start runs the operation, the
/// app file runs in it (in the hold, after `install` set the auth guard), and the plan names no package `app`.
#[test]
fn an_app_file_and_a_new_package_in_one_start() {
    let fixture = Fixture::new().started();
    std::fs::write(
        fixture.app().join("users.ts"),
        "import { and, extendUsers, text } from '@ferrobase/client/schema'\n\
         export default extendUsers({ fields: { nickname: text() }, fieldRules: { nickname: { read: () => and() } } })\n",
    )
    .unwrap();
    let generated = Run::of(&mut ferrobase(&[
        "migrate",
        "generate",
        "--app",
        fixture.app().to_str().unwrap(),
        "--package",
        "app",
        "--name",
        "nickname",
    ]));
    assert_eq!(generated.code, Some(0), "{}", generated.stderr);
    fixture.add_package("more", "more");
    let serving = fixture.serve(&[], &[]);
    assert_eq!(get(&serving.url("/api/more/hello")), (200, b"more 1.0.0".to_vec()));
    drop(serving);
    assert_eq!(ops_rows(fixture.data()), [vec!["base_set".to_string(), "done".into(), "start".into()]]);
    let plan = strings(&database(fixture.data()), "SELECT plan FROM _package_ops ORDER BY rowid DESC LIMIT 1", []);
    let plan: Value = serde_json::from_str(&plan[0][0]).unwrap();
    let changes = plan["changes"].to_string();
    assert!(changes.contains("more") && !changes.contains("\"app\""), "the plan installs more and no package app: {plan}");
    let order: Vec<&str> = plan["order"].as_array().unwrap_or_else(|| panic!("{plan}")).iter().filter_map(Value::as_str).collect();
    assert!(order.contains(&"more") && !order.contains(&"app"), "{plan}");
    assert!(plan["up"].as_array().unwrap().contains(&json!(["app", "0001_nickname"])), "the app file runs up: {plan}");
    assert_eq!(plan["down"], json!([]), "{plan}");
    let ledger = strings(&database(fixture.data()), "SELECT package, name FROM _migrations WHERE package IN ('app', 'more')", []);
    assert!(ledger.contains(&vec!["app".to_string(), "0001_nickname.sql".to_string()]), "{ledger:?}");
    assert!(ledger.iter().any(|row| row[0] == "more"), "{ledger:?}");
    let columns = strings(&database(fixture.data()), "SELECT name FROM pragma_table_info('users')", []);
    assert!(columns.contains(&vec!["nickname".to_string()]), "{columns:?}");
}

/// A data directory that an older Ferrobase made (its built-in package was named `core`) stops the start with
/// `ledger_old_builtin_name` and changes no byte. The app set is unchanged, so the start takes the `after_open` path.
#[test]
fn an_old_data_directory_is_refused_at_start() {
    let fixture = Fixture::new().started();
    let conn = ferrobase_data::connection::open(fixture.data().join("db/data.sqlite")).unwrap();
    conn.execute("UPDATE _migrations SET package = 'core' WHERE package = 'ferrobase'", []).unwrap();
    drop(conn);
    let before = fixture.state();
    let (status, stderr) = fixture.refused_start(&[], &[]);
    assert!(!status.success(), "{stderr}");
    assert!(stderr.contains("ledger_old_builtin_name"), "{stderr}");
    assert_eq!(fixture.state(), before, "the refused start changed nothing");
}

/// `package install` with no server on a data directory that an older Ferrobase made is refused in its plan with
/// `ledger_old_builtin_name`: no operation row, no fetch, no build, and no byte of the database changes.
#[test]
fn an_old_data_directory_is_refused_by_a_package_install_with_no_server() {
    let fixture = Fixture::new().started();
    let conn = ferrobase_data::connection::open(fixture.data().join("db/data.sqlite")).unwrap();
    conn.execute("UPDATE _migrations SET package = 'core' WHERE package = 'ferrobase'", []).unwrap();
    drop(conn);
    let before = fixture.state();
    let run = fixture.op(&["install", &fixture.spec("extra-1.0.0")]);
    let value: Value = serde_json::from_str(&run.stdout)
        .unwrap_or_else(|e| panic!("stdout is not one JSON document ({e}): {}\nstderr: {}", run.stdout, run.stderr));
    assert_eq!((run.code, value["code"].as_str()), (Some(1), Some("ledger_old_builtin_name")), "{}\nstderr: {}", run.stdout, run.stderr);
    assert_eq!(fixture.state(), before, "the refused install changed nothing");
}

/// A package named `core` is a package like any other: its migration runs at start, its table is `core_things`, its
/// ledger rows are its own (beside those of the built-in `ferrobase`), and `migrate status` lists it as applied.
#[test]
fn a_package_core_starts() {
    let fixture = Fixture::new();
    fixture.add_package("core", "core");
    drop(fixture.serve(&[], &[]));
    let ledger: std::collections::BTreeSet<String> =
        strings(&database(fixture.data()), "SELECT DISTINCT package FROM _migrations ORDER BY package", [])
            .into_iter()
            .map(|row| row[0].clone())
            .collect();
    let wanted: std::collections::BTreeSet<String> = ["applater", "core", "demo", "ferrobase"].map(String::from).into();
    assert_eq!(ledger, wanted, "the packages of the ledger");
    assert!(objects(fixture.data(), "core_things").contains(&"core_things".to_string()), "the table of the package core");
    let output =
        ferrobase(&["migrate", "status", "--app", fixture.app().to_str().unwrap(), "--data", fixture.data().to_str().unwrap(), "--json"])
            .output()
            .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let status: Value = serde_json::from_slice(&output.stdout).unwrap();
    let packages = status["packages"].as_array().unwrap();
    let core = packages.iter().find(|entry| entry["package"] == "core").unwrap_or_else(|| panic!("no package core: {status}"));
    let applied: Vec<&str> = core["applied"].as_array().unwrap().iter().map(|item| item["name"].as_str().unwrap()).collect();
    assert_eq!(applied, ["0001_init.sql"], "{status}");
    assert_eq!(core["pending"], json!([]), "{status}");
}
