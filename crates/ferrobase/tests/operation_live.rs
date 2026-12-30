//! A package operation on a running `serve` (plan 4c, Task 12): the control ops `package.*`, the live generation, the
//! swap under the hold of the writer, the close 4005, the drain of the old pool and the stop of `serve` during an
//! operation. The tests run the real binary on a copy of `tests/fixtures/ops` (the fixture of Task 11), and Q8 runs the
//! job runner with a pool source in this process.
//!
//! Test rules: no sleep, no poll, no time bound, no random input, no fixed port. Data and app directories are `tempdir`s
//! with mode 0700. A test waits on the ready line, a log line, the answer of a command, a frame or the exit of a process;
//! `HANG_GUARD` is a failure path only.
use crate::common;

use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, mpsc::Receiver},
};

use common::{Server, copy_dir, ferrobase, token_for};
use ferrobase_sync::test_support::{Client, HANG_GUARD, test_id};
use serde_json::{Value, json};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ops");
const PUBLIC_URL: &str = "http://localhost";
const TOKEN_ENV: (&str, &str) = ("FERROBASE_PKG_FBTEST_TOKEN", "t1");
/// The free bind of the listener `fbtest.greet` (a port that the OS gives; the ready line names it).
const BIND_FREE: &str = "listeners.bind=fbtest.greet=127.0.0.1:0/plain";

/// The actor of an operation through the control socket: the CLI and the uid of its peer (M5 of the review of Task 12).
fn cli_actor() -> String {
    format!("cli:{}", ferrobase_auth::control::own_uid())
}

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

    /// `ferrobase seed --env test --production-seed` through the server.
    fn seed(&self) -> Run {
        let mut command = ferrobase(&["seed", "--data", self.data().to_str().unwrap(), "--app", self.app().to_str().unwrap()]);
        command.args(["--env", "test", "--production-seed", "--json", "--test-held-limits"]).env("FERROBASE_HTTP_PUBLIC_URL", PUBLIC_URL);
        Run::of(&mut command)
    }

    /// Starts `ferrobase serve` with `env` and `args`.
    fn serve(&self, env: &[(&str, &str)], args: &[&str]) -> Serving {
        let args: Vec<&str> = ["--test-held-limits"].into_iter().chain(args.iter().copied()).collect();
        self.serve_of(ferrobase, env, &args)
    }

    /// Starts `serve` of the binary `binary` (`ferrobase-test` has the seam `--test-hold-seed`).
    fn serve_of(&self, binary: fn(&[&str]) -> Command, env: &[(&str, &str)], args: &[&str]) -> Serving {
        let mut command = binary(&["serve", "--app", self.app().to_str().unwrap(), "--data", self.data().to_str().unwrap()]);
        command.args(["--port", "0", "--public-url", PUBLIC_URL]).args(args).env("RUST_LOG", "info");
        for (name, value) in env {
            command.env(name, value);
        }
        Serving::start(command)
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

    /// The code of a refusal (the JSON `{status: error, code}` of the CLI).
    fn refused(&self) -> String {
        let value = self.json();
        assert_eq!((self.code, value["status"].as_str()), (Some(1), Some("error")), "{}\nstderr: {}", self.stdout, self.stderr);
        value["code"].as_str().unwrap_or_default().to_string()
    }
}

/// A `serve` that runs, its ready line and the lines of its log. Its drop stops it in order (`SIGTERM`).
struct Serving {
    server: Server,
    ready: Value,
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
        Serving { server: Server { child, url }, ready, lines, seen: Vec::new() }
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

    /// Sends `signal` to the process.
    fn signal(&self, signal: nix::sys::signal::Signal) {
        let pid = nix::unistd::Pid::from_raw(i32::try_from(self.server.child.id()).unwrap());
        nix::sys::signal::kill(pid, signal).unwrap();
    }

    /// Waits for the exit of the process, and gives each line of its log.
    fn exit(mut self) -> (std::process::ExitStatus, Vec<String>) {
        let status = common::wait_guarded(&mut self.server.child).unwrap();
        self.seen.extend(self.lines.iter());
        (status, std::mem::take(&mut self.seen))
    }

    /// The state of the live generation (the test route of `test-support`).
    fn live(&self) -> Value {
        get_json(&self.url("/_test/live")).1
    }
}

/// The status and the body of a `GET`.
fn get(url: &str) -> (u16, Vec<u8>) {
    let read = |response: ureq::Response| {
        let mut bytes = Vec::new();
        response.into_reader().read_to_end(&mut bytes).unwrap();
        bytes
    };
    match ureq::get(url).call() {
        Ok(response) => (response.status(), read(response)),
        Err(ureq::Error::Status(code, response)) => (code, read(response)),
        Err(error) => panic!("{url}: {error}"),
    }
}

/// The status of a `POST` of `body` as JSON.
fn post_json(url: &str, body: &Value) -> Result<u16, String> {
    match ureq::post(url).set("Content-Type", "application/json").send_string(&body.to_string()) {
        Ok(response) => Ok(response.status()),
        Err(ureq::Error::Status(code, response)) => Err(format!("{code}: {}", response.into_string().unwrap_or_default())),
        Err(error) => Err(error.to_string()),
    }
}

fn get_json(url: &str) -> (u16, Value) {
    let (status, body) = get(url);
    (status, serde_json::from_slice(&body).unwrap_or_else(|error| panic!("{url}: {error}: {}", String::from_utf8_lossy(&body))))
}

/// `line` is the `operation_step` line of `step`.
fn step_line(step: &str) -> impl Fn(&str) -> bool + '_ {
    move |line: &str| line.contains("operation_step") && line.contains(&format!("step=\"{step}\""))
}

fn database(data: &Path) -> rusqlite::Connection {
    ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

fn strings(conn: &rusqlite::Connection, sql: &str, bound: impl rusqlite::Params) -> Vec<Vec<String>> {
    let mut statement = conn.prepare(sql).unwrap();
    let width = statement.column_count();
    statement
        .query_map(bound, |row| {
            (0..width)
                .map(|index| match row.get_ref(index)? {
                    rusqlite::types::ValueRef::Null => Ok(String::new()),
                    rusqlite::types::ValueRef::Integer(int) => Ok(int.to_string()),
                    rusqlite::types::ValueRef::Real(real) => Ok(real.to_string()),
                    rusqlite::types::ValueRef::Text(text) | rusqlite::types::ValueRef::Blob(text) => {
                        Ok(String::from_utf8_lossy(text).into_owned())
                    }
                })
                .collect()
        })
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

/// What a failed operation must leave as it was: the schema text of the objects of `demo` and `extra`, the rows of
/// `demo_notes` and `_packages` (each table by its own static `SELECT`).
fn dump(data: &Path) -> Vec<Vec<String>> {
    let conn = database(data);
    let mut dump = strings(
        &conn,
        "SELECT name, coalesce(sql, '') FROM sqlite_schema WHERE (name >= 'demo_' AND name < 'demo`') OR (name >= 'extra' AND name < 'extrb') ORDER BY name",
        [],
    );
    dump.extend(strings(&conn, "SELECT id, title, _seq FROM demo_notes ORDER BY id", []));
    dump.extend(strings(
        &conn,
        "SELECT name, kind, origin, version, source, manifest, coalesce(schema, '') FROM _packages ORDER BY name",
        [],
    ));
    dump
}

/// The (name, kind, origin, version) of each row of `_packages`.
fn packages(data: &Path) -> Vec<Vec<String>> {
    strings(&database(data), "SELECT name, kind, origin, version FROM _packages ORDER BY name", [])
}

/// The (kind, state, actor) of each row of `_package_ops`, newest first.
fn ops_rows(data: &Path) -> Vec<Vec<String>> {
    strings(&database(data), "SELECT kind, state, actor FROM _package_ops ORDER BY rowid DESC", [])
}

/// A socket with `hello` of `token` and the fields `fields` (`schemaVersion`, `build`, `platform`), and its first answer.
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

/// The schema version that the server gives now (a `hello` with no field).
async fn schema_version(port: u16, token: &str) -> String {
    let (_, ready) = ready(port, token, json!({})).await;
    ready["schemaVersion"].as_str().unwrap().to_string()
}

/// A `ping` on `client` gets its `pong`: the socket is open (ruling 45; an absence of 4005 shown by an event).
async fn ping_pong(client: &mut Client) {
    client.send(json!({"t": "ping"})).await;
    let answer = client.next().await;
    assert_eq!(answer["t"], "pong", "{answer}");
}

/// The close of `client` is 4005 `generation_changed`.
async fn closed_4005(client: &mut Client) {
    let close = client.read_close().await;
    assert_eq!(close.as_ref().map(|(code, reason)| (*code, reason.as_str())), Some((4005, "generation_changed")), "{close:?}");
}

/// A `hello` with the schema version `version` is refused with 4005.
async fn stale_hello(port: u16, token: &str, version: &str) {
    let (mut client, answer) = hello(port, token, json!({"schemaVersion": version})).await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("generation_changed")), "{answer}");
    closed_4005(&mut client).await;
}

/// The gate of a test hook: connects to `<data>/test-gate.sock` and sends one line, which lets the held step go on.
fn open_gate(data: &Path) {
    let mut stream = std::os::unix::net::UnixStream::connect(data.join("test-gate.sock")).unwrap();
    stream.write_all(b"go\n").unwrap();
}

/// S1: an install on a running server serves the new collection; the client gets 4005, and the new schema version.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_install_on_a_running_server_serves_the_new_collection() {
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&[], &[]);
    let token = ferrobase_log::spawn_blocking({
        let data = fixture.data().to_path_buf();
        move || token_for(&data, "ann")
    })
    .await
    .unwrap();
    let old = schema_version(serving.port(), &token).await;
    let (mut client, _) = ready(serving.port(), &token, json!({"schemaVersion": old})).await;
    assert_eq!(get(&serving.url("/api/extra/hello")).0, 404, "no route of extra before the install");

    fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await.done();
    closed_4005(&mut client).await;
    stale_hello(serving.port(), &token, &old).await;
    let new = schema_version(serving.port(), &token).await;
    assert_ne!(new, old, "the install changes the schema version");
    let (mut again, _) = ready(serving.port(), &token, json!({"schemaVersion": new})).await;
    let row = json!({"id": test_id("item"), "title": "live"});
    let written = again.write("w1", json!([{"op": "insert", "collection": "extra/items", "row": row}])).await;
    assert_eq!(written["ok"], true, "{written}");
    assert_eq!(get(&serving.url("/api/extra/hello")), (200, b"extra 1.0.0".to_vec()));
}

/// G67: a stop of `serve` cuts the build hook of an operation that runs after the swap. The hook never ends by itself
/// (`--test-held-limits`), so it is the stop that ends it: its write rolls back, it leaves no mark, and the operation is
/// done.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_cuts_the_build_hook_of_an_operation() {
    let fixture = Arc::new(Fixture::new());
    let code = fixture.root.path().join("extra-1.0.0/server/index.ts");
    let hooked = std::fs::read_to_string(&code).unwrap().replace("import { routes }", "import { hooks, routes }")
        + "hooks.build(async ({ db }) => { await db.create('extra/items', { title: 'cut' }); console.log('hook_spins'); for (;;) {} })\n";
    std::fs::write(&code, hooked).unwrap();
    let mut serving = fixture.serve(&[], &[]);
    let install = ferrobase_log::spawn({
        let fixture = fixture.clone();
        async move { fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await }
    });
    serving.wait_line(|line| line.contains("hook_spins"));
    serving.signal(nix::sys::signal::Signal::SIGTERM);
    let (status, log) = serving.exit();
    assert!(status.success(), "{status}");
    drop(install.await.unwrap());
    let failed: Vec<&String> = log.iter().filter(|line| line.contains("build_hook_failed")).collect();
    assert!(failed.is_empty(), "the stop cut the hook, the hook did not run to a limit: {failed:?}");
    assert_eq!(ops_rows(fixture.data()), [vec!["install".to_string(), "done".into(), cli_actor()]]);
    let conn = database(fixture.data());
    assert_eq!(strings(&conn, "SELECT title FROM extra_items", []), Vec::<Vec<String>>::new());
    assert_eq!(strings(&conn, "SELECT package FROM _package_builds", []), Vec::<Vec<String>>::new());
}

/// G67: an install on a running server runs the build hook of a package of the new build, after the swap.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_operation_runs_the_hook_of_the_new_build() {
    let fixture = Arc::new(Fixture::new());
    let code = fixture.root.path().join("extra-1.0.0/server/index.ts");
    let hooked = std::fs::read_to_string(&code).unwrap().replace("import { routes }", "import { hooks, routes }")
        + "hooks.build(async ({ db, previousBuildId }) => { await db.create('extra/items', { title: previousBuildId ?? 'first' }) })\n";
    std::fs::write(&code, hooked).unwrap();
    let mut serving = fixture.serve(&[], &[]);
    fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await.done();
    serving.wait_line(|line| line.contains("ferrobase.build_hook"));
    let conn = database(fixture.data());
    assert_eq!(strings(&conn, "SELECT title FROM extra_items", []), [["first"]]);
    assert_eq!(strings(&conn, "SELECT package FROM _package_builds", []), [["extra"]]);
}

/// S2 (ruling 43): a write that waits behind the hold of the writer commits against the new schema, after the swap.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_write_held_by_the_hold_commits_against_the_new_schema() {
    let fixture = Arc::new(Fixture::new());
    let mut serving = fixture.serve(&[("FERROBASE_TEST_OP_FAULT", "hold-gate")], &[]);
    let token = ferrobase_log::spawn_blocking({
        let data = fixture.data().to_path_buf();
        move || token_for(&data, "ann")
    })
    .await
    .unwrap();
    let (_, before) = ready(serving.port(), &token, json!({})).await;
    let seq_before = before["seq"].as_u64().unwrap();
    let install = ferrobase_log::spawn({
        let fixture = fixture.clone();
        async move { fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await }
    });
    serving.wait_line(|line| line.contains("operation_hold_gate"));
    let note = test_id("held-note");
    let write = ferrobase_log::spawn_thread({
        let url = serving.url("/api/demo/note");
        let note = note.clone();
        move || post_json(&url, &json!({"id": note, "title": "held"}))
    });
    serving.wait_line(|line| line.contains("demo_note_sending"));
    open_gate(fixture.data());
    serving.wait_line(step_line("swap"));
    serving.wait_line(|line| line.contains("demo_note_written"));
    assert_eq!(write.join().unwrap().unwrap(), 200);
    install.await.unwrap().done();
    let rows = strings(&database(fixture.data()), "SELECT id, _seq FROM demo_notes WHERE id = ?1", [&note]);
    assert_eq!(rows.len(), 1, "the held write is in demo_notes: {rows:?}");
    let seq: u64 = rows[0][1].parse().unwrap();
    assert!(seq > seq_before, "the commit of the held write ({seq}) is above the seq before the operation ({seq_before})");
}

/// S3: an upgrade and a downgrade on a running server: each ends `done`, closes the client with 4005, and changes the
/// schema version of `ready`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upgrade_and_a_downgrade_on_a_running_server() {
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&[], &[]);
    let token = ferrobase_log::spawn_blocking({
        let data = fixture.data().to_path_buf();
        move || token_for(&data, "ann")
    })
    .await
    .unwrap();
    fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await.done();
    let mut versions = vec![schema_version(serving.port(), &token).await];
    let steps: [Vec<String>; 2] = [
        vec!["upgrade".into(), fixture.spec("extra-1.1.0")],
        vec!["downgrade".into(), fixture.spec("extra-1.0.0"), "--allow-data-loss".into()],
    ];
    for args in steps {
        let version = versions.last().unwrap().clone();
        let (mut client, _) = ready(serving.port(), &token, json!({"schemaVersion": version})).await;
        fixture.op_async(&args.iter().map(String::as_str).collect::<Vec<_>>()).await.done();
        closed_4005(&mut client).await;
        let new = schema_version(serving.port(), &token).await;
        assert_ne!(Some(&new), versions.last(), "{args:?}: the schema version changes");
        versions.push(new);
    }
    // The downgrade gives back the schema of 1.0.0.
    assert_eq!(versions[2], versions[0], "{versions:?}");
    assert_eq!(packages(fixture.data()).iter().find(|row| row[0] == "extra").map(|row| row[3].clone()), Some("1.0.0".to_string()));
    assert_eq!(get(&serving.url("/api/extra/hello")), (200, b"extra 1.0.0".to_vec()));
}

/// S4: an uninstall on a running server while a second client writes `demo/notes`: the objects of `extra` are gone, the
/// writes of `demo` all committed, no foreign key is broken, and the route of `extra` answers 404.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uninstall_on_a_running_server() {
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&[], &[]);
    let token = ferrobase_log::spawn_blocking({
        let data = fixture.data().to_path_buf();
        move || token_for(&data, "ann")
    })
    .await
    .unwrap();
    fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await.done();
    let (mut client, _) = ready(serving.port(), &token, json!({})).await;
    for index in 0..3 {
        let row = json!({"id": test_id(&format!("item{index}")), "title": "gone soon"});
        let written = client.write(&format!("w{index}"), json!([{"op": "insert", "collection": "extra/items", "row": row}])).await;
        assert_eq!(written["ok"], true, "{written}");
    }
    assert!(!objects(fixture.data(), "extra_").is_empty());

    let notes: Vec<String> = (0..12).map(|index| test_id(&format!("note{index}"))).collect();
    let writer = ferrobase_log::spawn_thread({
        let (url, notes) = (serving.url("/api/demo/note"), notes.clone());
        move || notes.iter().map(|note| post_json(&url, &json!({"id": note, "title": "beside"})).unwrap()).collect::<Vec<u16>>()
    });
    let uninstall = fixture.op_async(&["uninstall", "extra"]).await;
    let statuses = writer.join().unwrap();
    uninstall.done();
    assert_eq!(statuses, vec![200; notes.len()]);
    assert!(objects(fixture.data(), "extra_").is_empty(), "{:?}", objects(fixture.data(), "extra_"));
    let conn = database(fixture.data());
    for note in &notes {
        assert_eq!(strings(&conn, "SELECT id FROM demo_notes WHERE id = ?1", [note]).len(), 1, "{note} committed");
    }
    assert!(strings(&conn, "SELECT * FROM pragma_foreign_key_check", []).is_empty());
    assert_eq!(get(&serving.url("/api/extra/hello")).0, 404);
}

/// S5: a fault at each step leaves the last good state: the answer is `failed` with that step (a refusal for the plan),
/// the tables, `_packages`, `GET /` and the generation are those of before, and the client socket stays open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fault_at_each_step_leaves_the_last_good_state() {
    for fault in ["plan", "build", "load", "memory", "backup", "migrate"] {
        let fixture = Arc::new(Fixture::new());
        let serving = fixture.serve(&[("FERROBASE_TEST_OP_FAULT", fault)], &[]);
        let token = ferrobase_log::spawn_blocking({
            let data = fixture.data().to_path_buf();
            move || token_for(&data, "ann")
        })
        .await
        .unwrap();
        let (mut client, _) = ready(serving.port(), &token, json!({})).await;
        let (dump_before, page_before, live_before) = (dump(fixture.data()), get(&serving.url("/")), serving.live());
        assert!(!dump_before.is_empty());
        assert_eq!(live_before["buildId"], serving.ready["buildId"], "{live_before}");

        let run = fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await;
        if fault == "plan" {
            assert_eq!(run.refused(), "plan_failed", "{fault}");
        } else {
            let value = run.json();
            assert_eq!((run.code, value["state"].as_str()), (Some(1), Some("failed")), "{fault}: {value}");
            let step = if fault == "migrate" { "migrate" } else { fault };
            assert_eq!(value["error"]["step"], step, "{fault}: {value}");
        }
        assert_eq!(dump(fixture.data()), dump_before, "{fault}: the tables and _packages are those of before");
        assert_eq!(get(&serving.url("/")), page_before, "{fault}: the web files are those of before");
        assert_eq!(serving.live(), live_before, "{fault}: the generation is the one of before");
        assert_eq!(get(&serving.url("/api/extra/hello")).0, 404, "{fault}");
        ping_pong(&mut client).await;
    }
}

/// S6: one operation at a time, and a seed run beside it: the holder of the one-run mutex names the refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_operation_at_a_time_and_seed_runs() {
    let fixture = Arc::new(Fixture::new());
    let mut serving = fixture.serve_of(common::ferrobase_test, &[("FERROBASE_TEST_OP_FAULT", "hold-gate")], &["--test-hold-seed"]);
    let first = ferrobase_log::spawn({
        let fixture = fixture.clone();
        async move { fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await }
    });
    serving.wait_line(|line| line.contains("operation_hold_gate"));
    let before = dump(fixture.data());
    assert_eq!(fixture.op_async(&["install", &fixture.spec("withkeys")]).await.refused(), "operation_running");
    let seed = ferrobase_log::spawn_blocking({
        let fixture = fixture.clone();
        move || fixture.seed()
    })
    .await
    .unwrap();
    assert!(seed.code != Some(0) && seed.stderr.contains("operation_running"), "{}\n{}", seed.stdout, seed.stderr);
    assert_eq!(dump(fixture.data()), before, "a refusal changes nothing");
    open_gate(fixture.data());
    first.await.unwrap().done();

    // A seed run after the operation passes; a held one refuses an install with `seed_running`.
    let held = ferrobase_log::spawn_thread({
        let fixture = fixture.clone();
        move || fixture.seed()
    });
    serving.wait_line(|line| line.contains("seed_run_held"));
    assert_eq!(fixture.op_async(&["install", &fixture.spec("withkeys")]).await.refused(), "seed_running");
    let stdin = serving.server.child.stdin.as_mut().unwrap();
    stdin.write_all(b"\n").unwrap();
    stdin.flush().unwrap();
    let seeded = held.join().unwrap();
    assert_eq!(seeded.code, Some(0), "{}\n{}", seeded.stdout, seeded.stderr);
    assert_eq!(seeded.json()["state"], "done", "{}", seeded.stdout);
}

/// S7 (ruling 7): a Rust package installed on a running server is inactive with `restartNeeded` until a restart; after a
/// restart with its secret, it is active.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_rust_install_is_inactive_until_restart() {
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&[TOKEN_ENV], &[]);
    fixture.op_async(&["install", "fbtest"]).await.done();
    let (status, body) = get_json(&serving.url("/api/fbtest/state"));
    assert_eq!((status, &body["error"]["code"]), (503, &json!("package_inactive")), "{body}");
    assert_eq!(body["error"]["restartNeeded"], true, "{body}");
    drop(serving);
    let again = fixture.serve(&[TOKEN_ENV], &[]);
    assert_eq!(get_json(&again.url("/api/fbtest/state")), (200, json!({"greeting": "hello", "tokens": 0})));
}

/// S8 (ruling 19): a `SIGHUP` reload closes only the stale sockets: a server-only change keeps the web client, a change
/// of a client file closes it with 4005.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sighup_reload_closes_only_stale_sockets() {
    let fixture = Arc::new(Fixture::new());
    std::fs::create_dir_all(fixture.app().join("app")).unwrap();
    std::fs::write(fixture.app().join("app/index.tsx"), "export default function Index() {\n    return null\n}\n").unwrap();
    let mut serving = fixture.serve(&[], &[]);
    let token = ferrobase_log::spawn_blocking({
        let data = fixture.data().to_path_buf();
        move || token_for(&data, "ann")
    })
    .await
    .unwrap();
    let page = String::from_utf8(get(&serving.url("/")).1).unwrap();
    let marker = "<meta name=\"ferrobase-build\" content=\"";
    let start = page.find(marker).unwrap_or_else(|| panic!("no build meta tag: {page}")) + marker.len();
    let build = page[start..].split('"').next().unwrap().to_string();
    let (mut client, _) = ready(serving.port(), &token, json!({"platform": "web", "build": build})).await;

    let server_file = fixture.app().join("packages/demo/server/index.ts");
    let code = std::fs::read_to_string(&server_file).unwrap();
    std::fs::write(&server_file, format!("{code}\n// a server-only change\n")).unwrap();
    serving.signal(nix::sys::signal::Signal::SIGHUP);
    serving.wait_line(|line| line.contains("reloaded"));
    ping_pong(&mut client).await;

    std::fs::write(fixture.app().join("app/index.tsx"), "export default function Index() {\n    return 'changed'\n}\n").unwrap();
    serving.signal(nix::sys::signal::Signal::SIGHUP);
    serving.wait_line(|line| line.contains("reloaded"));
    closed_4005(&mut client).await;
}

/// The operation `args` of `fixture` while `serving` runs with the fault `build-gate`: `before` runs while the operation
/// waits at the gate of step 3 (after the plan of step 1, before the hold).
async fn op_through_build_gate(fixture: &Arc<Fixture>, serving: &mut Serving, args: &[&str], before: impl AsyncFnOnce()) -> Run {
    let op = ferrobase_log::spawn({
        let (fixture, args) = (fixture.clone(), args.iter().map(ToString::to_string).collect::<Vec<_>>());
        async move { fixture.op_async(&args.iter().map(String::as_str).collect::<Vec<_>>()).await }
    });
    serving.wait_line(|line| line.contains("operation_build_gate"));
    before().await;
    open_gate(fixture.data());
    op.await.unwrap()
}

/// I2 of the final review: the data-loss check runs again in the hold of the writer, with the counts of the hold. A
/// downgrade whose plan found no row to lose is refused with `data_loss_needs_permission` when a client wrote a row after
/// the plan and before the hold: the row, the column and `_packages` stay. The twin: with `--allow-data-loss` the same
/// downgrade goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_row_written_after_the_plan_needs_the_permission_of_data_loss() {
    let fixture = Arc::new(Fixture::new());
    let mut serving = fixture.serve(&[("FERROBASE_TEST_OP_FAULT", "build-gate")], &[]);
    let token = ferrobase_log::spawn_blocking({
        let data = fixture.data().to_path_buf();
        move || token_for(&data, "ann")
    })
    .await
    .unwrap();
    for args in [vec!["install".to_string(), fixture.spec("extra-1.0.0")], vec!["upgrade".to_string(), fixture.spec("extra-1.1.0")]] {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        op_through_build_gate(&fixture, &mut serving, &args, async || {}).await.done();
    }
    let rows = strings(&database(fixture.data()), "SELECT id FROM extra_items", []);
    assert!(rows.is_empty(), "the plan of the downgrade finds no row to lose: {rows:?}");

    let (item, port) = (test_id("late-item"), serving.port());
    let downgrade = ["downgrade", &fixture.spec("extra-1.0.0")];
    let run = op_through_build_gate(&fixture, &mut serving, &downgrade, async || {
        let (mut client, _) = ready(port, &token, json!({})).await;
        let row = json!({"id": item, "title": "written after the plan", "pinned": true});
        let written = client.write("w1", json!([{"op": "insert", "collection": "extra/items", "row": row}])).await;
        assert_eq!(written["ok"], true, "{written}");
    })
    .await;
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(1), Some("failed")), "{value}\n{}", run.stderr);
    assert_eq!(value["error"]["code"], "data_loss_needs_permission", "{value}");
    assert!(value["error"]["message"].as_str().unwrap_or_default().contains("extra_items"), "{value}");
    assert_eq!(strings(&database(fixture.data()), "SELECT id FROM extra_items", []), [vec![item.clone()]], "the row stays");
    assert_eq!(
        strings(&database(fixture.data()), "SELECT count(*) FROM pragma_table_info('extra_items') WHERE name = 'pinned'", []),
        [vec!["1".to_string()]]
    );
    assert_eq!(packages(fixture.data()).iter().find(|row| row[0] == "extra").map(|row| row[3].clone()), Some("1.1.0".to_string()));

    let allowed = ["downgrade", &fixture.spec("extra-1.0.0"), "--allow-data-loss"];
    op_through_build_gate(&fixture, &mut serving, &allowed, async || {}).await.done();
    assert_eq!(packages(fixture.data()).iter().find(|row| row[0] == "extra").map(|row| row[3].clone()), Some("1.0.0".to_string()));
}

/// I1 of the final review: an operation that keeps the schema version and the client build id (the install of a package
/// with server code only) closes only the stale and the unproven sockets. A web socket that proved its build and its
/// schema version stays open, also after a second such operation. The twin: an operation that changes the schema version
/// closes the same socket with 4005.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_code_only_operation_keeps_a_current_web_socket() {
    let fixture = Arc::new(Fixture::new());
    std::fs::create_dir_all(fixture.app().join("app")).unwrap();
    std::fs::write(fixture.app().join("app/index.tsx"), "export default function Index() {\n    return null\n}\n").unwrap();
    let serving = fixture.serve(&[], &[]);
    let token = ferrobase_log::spawn_blocking({
        let data = fixture.data().to_path_buf();
        move || token_for(&data, "ann")
    })
    .await
    .unwrap();
    let page = String::from_utf8(get(&serving.url("/")).1).unwrap();
    let marker = "<meta name=\"ferrobase-build\" content=\"";
    let start = page.find(marker).unwrap_or_else(|| panic!("no build meta tag: {page}")) + marker.len();
    let build = page[start..].split('"').next().unwrap().to_string();
    let version = schema_version(serving.port(), &token).await;
    let current = json!({"platform": "web", "build": build, "schemaVersion": version});
    let (mut client, _) = ready(serving.port(), &token, current.clone()).await;

    // Two operations of server code only in a row: the install and the uninstall of `withkeys`.
    let steps: [Vec<String>; 2] = [vec!["install".into(), fixture.spec("withkeys")], vec!["uninstall".into(), "withkeys".into()]];
    for args in steps {
        let number = serving.live()["number"].clone();
        fixture.op_async(&args.iter().map(String::as_str).collect::<Vec<_>>()).await.done();
        assert_ne!(serving.live()["number"], number, "{args:?}: the operation made a new generation");
        assert_eq!(schema_version(serving.port(), &token).await, version, "{args:?}: the schema version stays");
        ping_pong(&mut client).await;
        ready(serving.port(), &token, current.clone()).await;
    }

    fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await.done();
    closed_4005(&mut client).await;
}

/// S9 (ruling 30): a stream route of the old pool that stays open ends at the drain deadline (`FERROBASE_TEST_DRAIN_MS=0`);
/// the `pool_retired` line names the old generation, and the old pool has no thread.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_stream_route_ends_at_the_drain_deadline() {
    let fixture = Arc::new(Fixture::new());
    let mut serving = fixture.serve(&[("FERROBASE_TEST_DRAIN_MS", "0")], &[]);
    let response = ureq::get(&serving.url("/api/demo/hold")).call().unwrap();
    let mut reader = BufReader::new(response.into_reader());
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    assert_eq!(first, "open\n");
    let stream = ferrobase_log::spawn_thread(move || {
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).map(|_| rest.len())
    });
    fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await.done();
    let retired = serving.wait_line(|line| line.contains("pool_retired"));
    assert!(retired.contains("generation=0"), "{retired}");
    assert!(stream.join().unwrap().is_err(), "the held stream ends with an error, not a clean end");
    let live = serving.live();
    let old = live["retired"].as_array().unwrap().iter().find(|pool| pool["generation"] == 0).cloned();
    let old = old.unwrap_or_else(|| panic!("no retired pool of generation 0: {live}"));
    assert_eq!(old["retired"], true, "{live}");
    assert_eq!((&old["writeThreads"], &old["sharedThreads"], &old["sharedCalls"]), (&json!(0), &json!(0), &json!(0)), "{live}");
}

/// S10 (row 55): a Rust package reaches the current pool after a swap: its `PoolSource` gives the new pool.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rust_package_reaches_the_current_pool_after_a_swap() {
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&[TOKEN_ENV], &[]);
    fixture.op_async(&["install", "fbtest"]).await.done();
    drop(serving);
    let serving = fixture.serve(&[TOKEN_ENV], &[]);
    assert_eq!(get_json(&serving.url("/api/fbtest/echo?text=x")), (200, json!([])));
    fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await.done();
    assert_eq!(get_json(&serving.url("/api/fbtest/echo?text=x")), (200, json!([])), "the pool after the swap answers");
    fixture.op_async(&["install", &fixture.spec("echoer")]).await.done();
    assert_eq!(
        get_json(&serving.url("/api/fbtest/echo?text=x")),
        (200, json!([{"package": "echoer", "answer": {"text": "echoer:x"}}])),
        "the registry of the new pool"
    );
}

/// S11 (ruling 50): a `SIGHUP` after an operation reloads with the operator package: no `schema_changed`, no `base_set`
/// operation, and `extra` stays in `_packages`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sighup_after_an_operation_keeps_the_operator_package() {
    let fixture = Arc::new(Fixture::new());
    let mut serving = fixture.serve(&[], &[]);
    fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await.done();
    let server_file = fixture.app().join("packages/demo/server/index.ts");
    let code = std::fs::read_to_string(&server_file).unwrap();
    std::fs::write(&server_file, format!("{code}\n// a server-only change\n")).unwrap();
    serving.signal(nix::sys::signal::Signal::SIGHUP);
    let line =
        serving.wait_line(|line| ["reloaded", "schema_changed", "base_set_changed", "reload_failed"].iter().any(|w| line.contains(w)));
    assert!(line.contains("reloaded") && !line.contains("reload_failed"), "{line}");
    assert!(packages(fixture.data()).iter().any(|row| row[0] == "extra"), "{:?}", packages(fixture.data()));
    assert_eq!(ops_rows(fixture.data()), [vec!["install".to_string(), "done".into(), cli_actor()]]);
    assert_eq!(get(&serving.url("/api/extra/hello")), (200, b"extra 1.0.0".to_vec()));
}

/// S12 (ruling 41): a package installed on a running server gets its settings and its secrets.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_install_gets_its_settings_and_secrets() {
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&[], &[]);
    fixture.op_async(&["install", &fixture.spec("withkeys")]).await.done();
    let mut command = ferrobase(&["config", "secret", "set", "pkg.withkeys.apiKey", "--value-stdin", "--json"]);
    command.args(["--data", fixture.data().to_str().unwrap(), "--public-url", PUBLIC_URL, "--app", fixture.app().to_str().unwrap()]);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"k1\n").unwrap();
    let output = child.wait_with_output().unwrap();
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    assert_eq!(answer["ok"], true, "{answer}\n{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(get_json(&serving.url("/api/withkeys/read")), (200, json!({"color": "blue", "apiKey": "k1"})));
}

/// The help values of `serving` for the user `token` (`GET /api/packages/help-values`, plan 4e ruling 28).
fn help_values(serving: &Serving, token: &str) -> Value {
    let response = ureq::get(&serving.url("/api/packages/help-values")).set("Authorization", &format!("Bearer {token}")).call();
    let response = response.unwrap_or_else(|error| panic!("help-values: {error}"));
    serde_json::from_str(&response.into_string().unwrap()).unwrap()
}

/// S13 (plans 4c and 4e): the help values follow the live generation. A help token of a package installed on a running
/// server is in the answer after the install, and out of it after the uninstall.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_help_values_follow_a_live_install_and_uninstall() {
    let fixture = Arc::new(Fixture::new());
    // The copy of `withkeys` declares a help token of its setting `color` (default `blue`).
    let manifest = fixture.root.path().join("withkeys/manifest.ts");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let with_token =
        text.replace("    secrets: {", "    client: { helpTokens: { 'withkeys-color': { setting: 'color' } } },\n    secrets: {");
    assert_ne!(with_token, text, "the manifest of withkeys has the line that the test extends");
    std::fs::write(&manifest, with_token).unwrap();
    let serving = fixture.serve(&[], &[]);
    let token = ferrobase_log::spawn_blocking({
        let data = fixture.data().to_path_buf();
        move || token_for(&data, "ann")
    })
    .await
    .unwrap();
    let none = json!({ "tokens": {}, "conditions": {} });
    assert_eq!(help_values(&serving, &token), none, "no token before the install");

    fixture.op_async(&["install", &fixture.spec("withkeys")]).await.done();
    let installed = json!({ "tokens": { "withkeys-color": "blue" }, "conditions": {} });
    assert_eq!(help_values(&serving, &token), installed, "the token of the installed package");

    fixture.op_async(&["uninstall", "withkeys"]).await.done();
    assert_eq!(help_values(&serving, &token), none, "no token after the uninstall");
}

/// S13 (ruling 7): a live uninstall of an active Rust package stops its services before the backup; its listener is
/// closed after the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_uninstall_stops_the_rust_package_first() {
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&[TOKEN_ENV], &[]);
    fixture.op_async(&["install", "fbtest"]).await.done();
    drop(serving);
    let mut serving = fixture.serve(&[TOKEN_ENV], &["--set", BIND_FREE]);
    let port = u16::try_from(serving.ready["listeners"]["fbtest.greet"].as_u64().unwrap()).unwrap();
    let mut greeting = String::new();
    std::net::TcpStream::connect(("127.0.0.1", port)).unwrap().read_to_string(&mut greeting).unwrap();
    assert!(!greeting.is_empty(), "the listener answers before the uninstall");

    fixture.op_async(&["uninstall", "fbtest"]).await.done();
    let stopped = serving.wait_line(|line| line.contains("package_stopped") || step_line("backup")(line));
    assert!(stopped.contains("package_stopped") && stopped.contains("fbtest"), "the stop comes first: {stopped}");
    serving.wait_line(step_line("backup"));
    let refused = std::net::TcpStream::connect(("127.0.0.1", port)).map(drop);
    assert_eq!(refused.map_err(|error| error.kind()), Err(std::io::ErrorKind::ConnectionRefused));
    assert!(objects(fixture.data(), "fbtest_").is_empty());
}

/// Plan mail-1b, ruling 14: a live uninstall of a Rust package removes its typed handles before its services stop. The
/// probe `fbitipprobe` (no peer) gets the `ItipReceiver` of `fbtest` before the uninstall, and `None` after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_uninstall_removes_the_handles_of_the_package() {
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&[TOKEN_ENV], &[]);
    fixture.op_async(&["install", "fbtest"]).await.done();
    fixture.op_async(&["install", "fbitipprobe"]).await.done();
    drop(serving);
    let serving = fixture.serve(&[TOKEN_ENV], &[]);
    let probe = serving.url("/api/fbitipprobe/receive?package=fbtest");
    assert_eq!(get_json(&probe), (200, json!({ "handle": "received" })), "fbtest gives its handle before the uninstall");

    fixture.op_async(&["uninstall", "fbtest"]).await.done();
    assert_eq!(get_json(&probe), (200, json!({ "handle": "none" })), "no handle after the uninstall");
}

/// S14 (ruling 51): a stop of `serve` during an operation never cuts the hold (the operation ends `done`, then the process
/// exits); a stop during the build ends the row `failed` with `stopped`, and no object of the package exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_during_an_operation() {
    let fixture = Arc::new(Fixture::new());
    let mut serving = fixture.serve(&[("FERROBASE_TEST_OP_FAULT", "hold-gate")], &[]);
    let install = ferrobase_log::spawn({
        let fixture = fixture.clone();
        async move { fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await }
    });
    serving.wait_line(|line| line.contains("operation_hold_gate"));
    serving.signal(nix::sys::signal::Signal::SIGTERM);
    serving.wait_line(|line| line.contains("stopping"));
    open_gate(fixture.data());
    let (status, _) = serving.exit();
    assert!(status.success(), "{status}");
    drop(install.await.unwrap());
    assert_eq!(ops_rows(fixture.data()), [vec!["install".to_string(), "done".into(), cli_actor()]]);
    assert!(!objects(fixture.data(), "extra_").is_empty(), "the hold was not cut");

    let fixture = Arc::new(Fixture::new());
    let mut serving = fixture.serve(&[("FERROBASE_TEST_OP_FAULT", "build-gate")], &[]);
    let install = ferrobase_log::spawn({
        let fixture = fixture.clone();
        async move { fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await }
    });
    serving.wait_line(|line| line.contains("operation_build_gate"));
    serving.signal(nix::sys::signal::Signal::SIGTERM);
    let (status, _) = serving.exit();
    assert!(status.success(), "{status}");
    drop(install.await.unwrap());
    assert_eq!(ops_rows(fixture.data()), [vec!["install".to_string(), "failed".into(), cli_actor()]]);
    let error = strings(&database(fixture.data()), "SELECT error FROM _package_ops", []);
    let error: Value = serde_json::from_str(&error[0][0]).unwrap();
    assert_eq!(error["code"], "stopped", "{error}");
    assert!(objects(fixture.data(), "extra_").is_empty());
}

/// I2 of the review of Task 12: an operation that ends `done_with_errors` after its swap (the swap panics after its last
/// replacement: the commit and the swap stand) keeps the build output that the live site owns and serves from; the new
/// generation serves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_done_with_errors_operation_keeps_the_build_that_serves() {
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&[("FERROBASE_TEST_OP_FAULT", "swap-panic")], &[]);
    let run = fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await;
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(1), Some("done_with_errors")), "{value}\n{}", run.stderr);
    let id = value["operation"].as_str().unwrap();
    assert!(fixture.data().join("packages/ops").join(id).is_dir(), "the site of the new generation owns its build output");
    assert_eq!(serving.live()["number"], 1, "the new generation serves");
    assert_eq!(get(&serving.url("/")).0, 200);
    assert_eq!(get(&serving.url("/api/extra/hello")), (200, b"extra 1.0.0".to_vec()));
}

/// M1 of the final review: a swap that panics before its first replacement (`swap-panic-early`) leaves the commit and the
/// old generation: the operation ends `done_with_errors` and asks for a restart, the old generation serves, and the drain
/// does not retire its pool (the twin is `a_done_with_errors_operation_keeps_the_build_that_serves`, whose swap ran).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_swap_that_did_not_run_keeps_the_served_pool() {
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&[("FERROBASE_TEST_OP_FAULT", "swap-panic-early")], &[]);
    let run = fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await;
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(1), Some("done_with_errors")), "{value}\n{}", run.stderr);
    assert_eq!((&value["error"]["code"], &value["error"]["step"]), (&json!("swap_failed"), &json!("swap")), "{value}");
    assert!(value["error"]["message"].as_str().unwrap_or_default().contains("Restart serve"), "{value}");
    let live = serving.live();
    assert_eq!(live["number"], 0, "the old generation serves: {live}");
    let retired = live["retired"].as_array().cloned().unwrap_or_default();
    assert!(!retired.iter().any(|pool| pool["generation"] == 0), "the served pool is not retired: {live}");
    let note = json!({"id": test_id("after-swap"), "title": "the served pool answers"});
    assert_eq!(post_json(&serving.url("/api/demo/note"), &note), Ok(200), "the served pool answers");
}

/// M2 of the final review: a panic of the task of the operation after the commit (`panic-after-commit`) ends the row
/// `done_with_errors` with `operation_panicked`: the change is in the database and the new generation serves. The twin
/// (a panic before the steps ends `failed`) is `a_panicked_sighup_operation_is_failed` of `operation_start.rs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_panic_after_the_commit_ends_done_with_errors() {
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&[("FERROBASE_TEST_OP_FAULT", "panic-after-commit")], &[]);
    let run = fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await;
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(1), Some("done_with_errors")), "{value}\n{}", run.stderr);
    assert_eq!(value["error"]["code"], "operation_panicked", "{value}");
    assert_eq!(ops_rows(fixture.data()), [vec!["install".to_string(), "done_with_errors".into(), cli_actor()]]);
    assert_eq!(get(&serving.url("/api/extra/hello")), (200, b"extra 1.0.0".to_vec()));
}

/// M8 of the review of Task 12 (ruling 27): `serve --prebuilt` refuses each operation with `needs_app_source`, and writes
/// nothing. The twin is S1 (a server of the app source installs).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prebuilt_server_refuses_an_operation() {
    let fixture = Arc::new(Fixture::new());
    let out = ferrobase_testlog::private_tempdir();
    let web = out.path().join("web");
    let built = ferrobase(&["build", "--app", fixture.app().to_str().unwrap(), "--out", web.to_str().unwrap()]).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let _serving = fixture.serve(&[], &["--prebuilt", web.to_str().unwrap()]);
    let before = dump(fixture.data());
    assert_eq!(fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await.refused(), "needs_app_source");
    assert_eq!(dump(fixture.data()), before, "a refusal writes nothing");
    assert!(ops_rows(fixture.data()).is_empty());
}

/// Owner ruling 2 of g105 after a live operation: the pool of the new set keeps the default of 2 idle runtimes when a JS
/// package of the set has a `listen` grant (the listener rule of plan 3c-2 is gone). The twin
/// `the_pool_after_an_operation_keeps_two_idle_runtimes_with_no_listen_grant` installs a package with no such grant.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_pool_after_an_operation_keeps_two_idle_runtimes_with_a_listen_grant() {
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&[], &[]);
    assert_eq!(
        serving.live()["idleRuntimes"],
        2,
        "the start set has no JS package with a listen grant, and its pool keeps the default of 2 idle runtimes all the same"
    );
    fixture.op_async(&["install", &fixture.spec("listening"), "--grant", "listening:listen"]).await.done();
    let live = serving.live();
    assert_eq!((&live["number"], &live["idleRuntimes"]), (&json!(1), &json!(2)), "{live}");
}

/// The twin of `the_pool_after_an_operation_keeps_two_idle_runtimes_with_a_listen_grant`: with no `listen` grant in the
/// new set, the pool after the operation keeps the same 2 idle runtimes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_pool_after_an_operation_keeps_two_idle_runtimes_with_no_listen_grant() {
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&[], &[]);
    fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await.done();
    let live = serving.live();
    assert_eq!((&live["number"], &live["idleRuntimes"]), (&json!(1), &json!(2)), "{live}");
}

/// M8 of the review of Task 12 (ruling 27): `ferrobase dev` runs no package operation: the op is `unknown_op`, which the
/// CLI shows as `operations_need_serve`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dev_runs_no_operation() {
    let fixture = Arc::new(Fixture::new());
    let (app, data) = (fixture.app(), fixture.data().to_str().unwrap().to_string());
    let dev = Serving::start(ferrobase(&["dev", "--app", app.to_str().unwrap(), "--data", &data, "--port", "0"]));
    assert_eq!(fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await.refused(), "operations_need_serve");
    drop(dev);
}

/// M8 of the review of Task 12 (ruling 7): a live uninstall that fails after it stopped an active Rust package leaves the
/// package stopped and inactive with `restartNeeded` until a restart, with the line `package_stopped_by_failed_operation`;
/// `package list` names it inactive (M2).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_uninstall_leaves_the_rust_package_stopped() {
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&[TOKEN_ENV], &[]);
    fixture.op_async(&["install", "fbtest"]).await.done();
    drop(serving);
    let mut serving = fixture.serve(&[TOKEN_ENV, ("FERROBASE_TEST_OP_FAULT", "migrate")], &[]);
    assert_eq!(get_json(&serving.url("/api/fbtest/state")).0, 200, "active before the uninstall");
    let run = fixture.op_async(&["uninstall", "fbtest"]).await;
    assert_eq!(run.json()["state"], "failed", "{}", run.stdout);
    serving.wait_line(|line| line.contains("package_stopped_by_failed_operation") && line.contains("fbtest"));
    let (status, body) = get_json(&serving.url("/api/fbtest/state"));
    assert_eq!(
        (status, &body["error"]["code"], &body["error"]["restartNeeded"]),
        (503, &json!("package_inactive"), &json!(true)),
        "{body}"
    );
    let listed = ferrobase(&["package", "list", "--data", fixture.data().to_str().unwrap(), "--json"]).output().unwrap();
    let listed: Value = serde_json::from_slice(&listed.stdout).unwrap();
    let row = listed["packages"].as_array().unwrap().iter().find(|row| row["name"] == "fbtest").cloned().unwrap_or(Value::Null);
    assert_eq!((&row["state"], &row["stateSource"]), (&json!("inactive"), &json!("server")), "{listed}");
    assert!(!objects(fixture.data(), "fbtest_").is_empty(), "the failed uninstall dropped nothing");
}

/// The job runner with a pool source, in this process (fact B8, Q8).
mod jobs {
    use std::sync::{Arc, RwLock};

    use ferrobase_data::{Authority, CollectionName, Database, Durability, NewJob, Options, Origin, PackageName, Schema, TestClock, Value};
    use ferrobase_js::{Bundle, JobSettings, Jobs, Pool, PoolSettings};
    use ferrobase_sync::test_support::HANG_GUARD;

    const SCHEMA: &str = r#"{
        "formatVersion": 7,
        "collections": {
            "results": {
                "fields": { "name": { "type": "text", "required": true } },
                "indexes": [],
                "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
            }
        }
    }"#;

    /// The table of `notes/results`, in the form of the migration generator (static text).
    const DDL: &str = "CREATE TABLE \"notes_results\" (\"id\" TEXT PRIMARY KEY, \"name\" TEXT NOT NULL, \"_version\" INTEGER NOT NULL DEFAULT 1, \"_seq\" INTEGER NOT NULL DEFAULT 0) STRICT;
CREATE INDEX \"ix_notes_results:_seq\" ON \"notes_results\" (\"_seq\");";

    fn schema() -> Schema {
        Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
    }

    fn settings() -> PoolSettings {
        PoolSettings {
            write_runtimes: 2,
            server_sessions: 1,
            shared_threads: 1,
            shared_call_memory_bytes: 16 << 20,
            shared_thread_memory_bytes: 8 * (16 << 20),
            ..PoolSettings::default()
        }
    }

    fn pool(code: &str, build: &str) -> Arc<Pool> {
        let bundle = Bundle::single(
            PackageName::parse("notes").unwrap(),
            format!("import {{ jobs, db }} from 'ferrobase:server'\n{code}"),
            None,
            build,
        );
        Pool::start_with_timer(bundle, Arc::new(schema()), settings(), Arc::new(ferrobase_data::FrozenTimer::new())).unwrap()
    }

    fn enqueue(db: &Database, name: &str) {
        let origin = Origin::new("q8".to_string(), None);
        let job = NewJob { package: "notes".to_string(), name: name.to_string(), payload: "{}".to_string(), key: None, delay_ms: 0 };
        db.enqueue_job(&origin, job, None).unwrap();
    }

    fn names(db: &Database) -> Vec<String> {
        let collection = CollectionName::parse("notes/results").unwrap();
        let mut names: Vec<String> = db
            .find_records(&Authority::Full, &collection, None, &[], None)
            .unwrap()
            .into_iter()
            .filter_map(|row| match row.get("name") {
                Some(Value::Text(text)) => Some(text.clone()),
                _ => None,
            })
            .collect();
        names.sort();
        names
    }

    /// Q8 `jobs_follow_the_current_pool` (B8, ruling 16): a job enqueued after the swap of the source runs on the new
    /// pool; a job that runs on the old pool at the swap ends once (one attempt, one end), and the runner counts it on the
    /// old pool until it ends (the drain waits for that count). No restart of the runner and no recovery of jobs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn jobs_follow_the_current_pool() {
        let dir = ferrobase_testlog::private_tempdir();
        let options = Options { durability: Durability::Off, clock: Arc::new(TestClock::at(1_767_225_600_000)), ..Options::default() };
        let db = Arc::new(Database::open(&dir.path().join("data"), schema(), options).unwrap());
        db.with_writer(|conn| conn.execute_batch(DDL)).unwrap().unwrap();
        let old = pool(
            "jobs.define('a', async () => { await __test.wait('held'); await db.create('notes/results', { name: 'a-old' }) })
jobs.define('b', async () => { await db.create('notes/results', { name: 'b-old' }) })
",
            "old",
        );
        old.attach(db.clone());
        // The ids of the pools, as `serve` gives them: one start id, and the number of the generation of each.
        let start = 0x5eed;
        old.set_id(ferrobase_js::PoolId { start, index: 1 });
        let current = Arc::new(RwLock::new(old.clone()));
        let source: Arc<dyn Fn() -> Arc<Pool> + Send + Sync> = {
            let current = current.clone();
            Arc::new(move || current.read().unwrap().clone())
        };
        let jobs =
            Jobs::start_with_source(source, db.clone(), JobSettings { concurrency: 2, ..JobSettings::for_pool(&settings()) }).unwrap();
        enqueue(&db, "a");
        old.wait_for_request_for_tests("wait:held");
        assert_eq!(jobs.running_on(&old), 1, "the held run is counted on the old pool");

        let new = pool(
            "jobs.define('a', async () => { await db.create('notes/results', { name: 'a-new' }) })
jobs.define('b', async () => { await db.create('notes/results', { name: 'b-new' }) })
",
            "new",
        );
        new.attach(db.clone());
        new.set_id(ferrobase_js::PoolId { start, index: 2 });
        *current.write().unwrap() = new.clone();
        enqueue(&db, "b");
        let ended = jobs.ended_for_tests(1);
        if tokio::time::timeout(HANG_GUARD, ended).await.is_err() {
            panic!("the job enqueued after the swap did not run");
        }
        assert_eq!(names(&db), ["b-new"], "the job after the swap runs on the new pool");
        assert_eq!(jobs.running_on(&old), 1, "the drain still waits for the run of the old pool");

        old.open_for_tests("held");
        if tokio::time::timeout(HANG_GUARD, jobs.idle()).await.is_err() {
            panic!("the jobs did not become idle");
        }
        assert_eq!(names(&db), ["a-old", "b-new"], "the held run ends once, on its pool");
        // Not `running()`: `idle` read it at 0, and the runner counts its next claim there before it finds no row.
        assert_eq!(jobs.running_on(&old), 0);
        assert_eq!(jobs.ended(), 2, "one end for each job: no second attempt");
        let left: i64 = db.read_for_tests(|conn| conn.query_row("SELECT count(*) FROM _jobs", [], |row| row.get(0))).unwrap();
        assert_eq!(left, 0, "each run ended its row: no row waits for a second attempt");
    }
}

/// `ferrobase auth create-user --email <email> --role member --invite --json`, through the socket of a running server,
/// else directly.
fn invite_by_cli(data: &Path, email: &str) -> Run {
    let mut command = ferrobase(&["auth", "create-user", "--email", email, "--role", "member", "--invite", "--json"]);
    command.args(["--data", data.to_str().unwrap(), "--public-url", PUBLIC_URL]).stdin(Stdio::null());
    Run::of(&mut command)
}

/// The seat rule of a package that a live install adds (gap G62): the next auth write with no session of its own (the
/// control op `user.create`) runs the rule of the new generation, not the retired pool of the start, and is
/// `seat_refused`. After the stop, the direct CLI says that it does not check the rule.
#[test]
fn a_live_install_of_a_seat_rule_checks_the_next_auth_write() {
    const NOT_CHECKED: &str = "seat rule not checked: server not running";
    let fixture = Fixture::new();
    let serving = fixture.serve(&[], &[]);
    let first = invite_by_cli(fixture.data(), "one@example.test");
    assert_eq!((first.code, first.json()["ok"].as_bool()), (Some(0), Some(true)), "{}", first.stderr);
    fixture.op(&["install", &fixture.spec("seatrule")]).done();

    let refused = invite_by_cli(fixture.data(), "two@example.test");
    let answer = refused.json();
    assert_eq!(refused.code, Some(1), "{answer}");
    assert_eq!(answer["error"], json!({"code": "seat_refused", "message": "one seat after the install"}), "{answer}");
    assert!(!refused.stderr.lines().any(|line| line == NOT_CHECKED), "{}", refused.stderr);

    serving.signal(nix::sys::signal::Signal::SIGTERM);
    let (status, _) = serving.exit();
    assert!(status.success(), "{status}");
    let direct = invite_by_cli(fixture.data(), "three@example.test");
    assert_eq!(direct.json()["ok"], true, "the direct CLI writes: {}", direct.stdout);
    assert_eq!(direct.stderr.lines().filter(|line| *line == NOT_CHECKED).count(), 1, "{}", direct.stderr);
}

/// A `SIGHUP` that changes the base set drops a stored value that the new version refuses, as the next start does (lane
/// D, Task 3).
#[test]
fn a_sighup_of_a_base_set_drops_a_stored_value_that_the_new_version_refuses() {
    let fixture = Fixture::new();
    let manifest = fixture.app().join("packages/demo/manifest.ts");
    let original = std::fs::read_to_string(&manifest).unwrap();
    let declared = |kind: &str, default: &str| {
        let line = format!("    config: {{ size: {{ type: '{kind}', default: {default}, description: 'A size' }} }},\n    server: ");
        original.replace("    server: ", &line)
    };
    std::fs::write(&manifest, declared("string", "'x'")).unwrap();
    drop(fixture.serve(&[], &[]));
    crate::stored_settings::row(fixture.data(), "pkg.demo.size", r#""red""#);
    let mut serving = fixture.serve(&[], &[]);
    std::fs::write(&manifest, declared("int", "3").replace("version: '1.0.0'", "version: '1.1.0'")).unwrap();
    serving.signal(nix::sys::signal::Signal::SIGHUP);
    // A change of a version is a change of the base set: it runs as an operation.
    let line = serving.wait_line(|line| ["reload_operation", "base_set_refused", "reload_failed"].iter().any(|w| line.contains(w)));
    assert!(line.contains("reload_operation") && line.contains(r#"state="done""#), "{line}");
    let drops = |line: &&String| line.contains("stored_settings_ignored") && line.contains("pkg.demo.size");
    assert!(serving.seen.iter().any(|line| drops(&line)), "{:?}", serving.seen);
}
