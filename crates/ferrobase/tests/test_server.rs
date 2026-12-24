//! `ferrobase test-server`: the real binary of the test build (`--features test-support`) on a copy of the example app
//! with the server code of the harness fixture (`client/tests/fixtures/harness/packages/notes/server/index.ts`, which the client tests
//! of `@ferrobase/client/testing` use too), and the control router on its own.
use crate::common;

use crate::key_routes;

use std::{
    future::Future,
    io::{BufRead, BufReader},
    net::SocketAddr,
    path::{Path, PathBuf},
    pin::Pin,
    process::{Child, ChildStdin, ChildStdout, Stdio},
    sync::{Arc, OnceLock},
};

use axum::extract::connect_info::MockConnectInfo;
use common::{EXAMPLE, copy_dir, exit_output, ferrobase, seed::fixture_app, start_app_with, wait_guarded};
use ferrobase::test_server::{Control, NewUser, UserRefusal, control_router};
use ferrobase_data::seed::{seed_row_id, seed_user_id};
use serde_json::{Value, json};

/// The app of these tests and its web build: the example, one more package (`kinds`, which the client tests use too) and
/// the server code of the harness fixture. Made once for each test process, in a private directory of that process: a
/// test runner that starts one process for each test (nextest) runs these setups at the same time.
struct Harness {
    _root: tempfile::TempDir,
    app: PathBuf,
    web: PathBuf,
}

fn client_fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../client/tests/fixtures")
}

fn run_ok(args: &[&str]) {
    let output = ferrobase(args).output().unwrap();
    assert!(output.status.success(), "ferrobase {args:?}: {}", String::from_utf8_lossy(&output.stderr));
}

fn harness() -> &'static Harness {
    static HARNESS: OnceLock<Harness> = OnceLock::new();
    HARNESS.get_or_init(|| {
        let root = ferrobase_testlog::private_tempdir();
        let app = root.path().join("app");
        for entry in std::fs::read_dir(EXAMPLE).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name();
            if name == "node_modules" || name == "dist" || name == "vite.config.ts" {
                continue;
            }
            if entry.path().is_dir() {
                copy_dir(&entry.path(), &app.join(&name));
            } else {
                std::fs::create_dir_all(&app).unwrap();
                std::fs::copy(entry.path(), app.join(&name)).unwrap();
            }
        }
        std::os::unix::fs::symlink(Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap(), app.join("node_modules")).unwrap();
        common::manifest::write_manifest(&app, "kinds", &[]);
        // The example's seeds (of `notes`, `drive` and `calendar`) are left out, as `client/tests/global-setup.ts` does:
        // with one, each start makes or restores a seed snapshot.
        std::fs::remove_file(app.join("packages/notes/seed.ts")).unwrap();
        std::fs::remove_file(app.join("packages/drive/seed.ts")).unwrap();
        std::fs::remove_file(app.join("packages/calendar/seed.ts")).unwrap();
        std::fs::copy(client_fixtures().join("kinds/schema.ts"), app.join("packages/kinds/schema.ts")).unwrap();
        std::fs::copy(client_fixtures().join("harness/packages/notes/server/index.ts"), app.join("packages/notes/server/index.ts"))
            .unwrap();
        // The harness code hooks `kinds/words`, so `notes` needs `kinds` as a peer: a hook reaches only the collections of
        // its peers.
        // The manifest below has no client part, so the example's help goes too: it uses the token `notes-host` and the
        // setting `hideTips`, which only the client part of the example's manifest declares.
        std::fs::remove_dir_all(app.join("packages/notes/help")).unwrap();
        std::fs::write(
            app.join("packages/notes/manifest.ts"),
            "export default { name: 'notes', version: '1.0.0', description: 'Notes of the harness', peerVersions: { ferrobase: '*', kinds: '*' }, server: 'server/index.ts' }\n",
        )
        .unwrap();
        common::remove_drive_slot_entry(&app);
        let app_arg = app.to_str().unwrap();
        run_ok(&["migrate", "generate", "--app", app_arg, "--package", "kinds", "--name", "init"]);
        run_ok(&["types", "--app", app_arg]);
        let web = root.path().join("web");
        run_ok(&["build", "--app", app_arg, "--out", web.to_str().unwrap()]);
        Harness { _root: root, app, web }
    })
}

fn json_of(response: ureq::Response) -> Value {
    serde_json::from_str(&response.into_string().unwrap()).unwrap()
}

/// A running `test-server`: its stdin is the pipe that ends it.
struct TestServer {
    child: Child,
    stdin: Option<ChildStdin>,
    _stdout: BufReader<ChildStdout>,
    url: String,
    ready: Value,
}

/// `ferrobase test-server` on the harness app, with `TMPDIR` set to `tmp` (the temporary data directory is made in it).
fn start_test_server(tmp: &Path) -> TestServer {
    let harness = harness();
    start_test_server_on(&harness.app, &harness.web, tmp)
}

/// As `start_test_server`, on the app `app` and its build `web` (the server code is the one of the build).
fn start_test_server_on(app: &Path, web: &Path, tmp: &Path) -> TestServer {
    start_test_server_with_env(app, web, tmp, &[])
}

/// As `start_test_server_on`, with more variables in the environment of the child.
fn start_test_server_with_env(app: &Path, web: &Path, tmp: &Path, env: &[(&str, &str)]) -> TestServer {
    start_test_server_with(app, web, tmp, env, &[], Stdio::inherit())
}

/// As `start_test_server_with_env`, with more arguments, and the stderr of the child where `stderr` says.
fn start_test_server_with(app: &Path, web: &Path, tmp: &Path, env: &[(&str, &str)], more: &[&str], stderr: Stdio) -> TestServer {
    let mut child = ferrobase(&["test-server", "--app", app.to_str().unwrap(), "--prebuilt", web.to_str().unwrap()])
        .args(more)
        .env("TMPDIR", tmp)
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(stderr)
        .spawn()
        .unwrap();
    let stdin = child.stdin.take();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    let url = ready["url"].as_str().unwrap().to_string();
    TestServer { child, stdin, _stdout: stdout, url, ready }
}

impl TestServer {
    /// The end of the stdin of the child, and its exit status.
    fn end_stdin(&mut self) -> std::process::ExitStatus {
        drop(self.stdin.take());
        wait_guarded(&mut self.child).unwrap()
    }

    fn control(&self, path: &str, body: &Value) -> Value {
        let response = ureq::post(&format!("{}{path}", self.url)).set("Content-Type", "application/json").send_string(&body.to_string());
        json_of(response.unwrap_or_else(|error| panic!("{path}: {error}")))
    }

    fn get(&self, path: &str) -> Value {
        json_of(ureq::get(&format!("{}{path}", self.url)).call().unwrap_or_else(|error| panic!("{path}: {error}")))
    }

    fn post(&self, path: &str) -> Value {
        let response = ureq::post(&format!("{}{path}", self.url)).set("Content-Type", "application/json").send_string("{}");
        json_of(response.unwrap_or_else(|error| panic!("{path}: {error}")))
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        drop(self.stdin.take());
        if let Err(message) = wait_guarded(&mut self.child)
            && !std::thread::panicking()
        {
            panic!("{message}");
        }
    }
}

/// X1: one ready line with the url and the build id; the data directory that it made is in `TMPDIR` while it runs and
/// gone after the end of its stdin, and the exit status is 0.
#[test]
fn test_server_prints_its_ready_line_and_stops_at_the_end_of_stdin_and_removes_its_data() {
    let tmp = ferrobase_testlog::private_tempdir();
    let mut server = start_test_server(tmp.path());
    assert_eq!(server.ready["event"], "ready");
    assert!(server.url.starts_with("http://127.0.0.1:"), "{}", server.url);
    assert!(server.ready["buildId"].as_str().is_some_and(|id| !id.is_empty()), "{}", server.ready);
    let made = std::fs::read_dir(tmp.path()).unwrap().count();
    assert_eq!(made, 1, "it made one data directory in TMPDIR");
    assert_eq!(server.get("/api/notes/ping")["pong"], true);
    let status = server.end_stdin();
    assert!(status.success(), "{status}");
    let left: Vec<_> = std::fs::read_dir(tmp.path()).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert!(left.is_empty(), "the data directory is removed: {left:?}");
}

/// SIGTERM stops it too, with the same clean end.
#[test]
fn test_server_stops_at_sigterm_and_removes_its_data() {
    let tmp = ferrobase_testlog::private_tempdir();
    let mut server = start_test_server(tmp.path());
    let pid = i32::try_from(server.child.id()).unwrap();
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGTERM).unwrap();
    let status = wait_guarded(&mut server.child).unwrap();
    assert!(status.success(), "{status}");
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0, "the data directory is removed");
}

/// X2: a job with `delay: 60_000` has not run; `/_test/clock` moves the clock by 60 s, `/_test/jobs-idle` waits for the
/// run, and a public route reads its KV row.
#[test]
fn the_clock_route_moves_a_delayed_job_to_its_run() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    assert_eq!(server.post("/api/notes/later/j1")["queued"], true);
    assert_eq!(server.control("/_test/jobs-idle", &json!({})), json!({}), "no job is due: idle at once");
    assert_eq!(server.get("/api/notes/mark/j1")["value"], Value::Null, "the job waits for its time");
    let before = server.control("/_test/clock", &json!({"advanceMs": 0}))["now"].as_i64().unwrap();
    let after = server.control("/_test/clock", &json!({"advanceMs": 60_000}))["now"].as_i64().unwrap();
    assert!(after >= before + 60_000, "{before} then {after}");
    assert_eq!(server.control("/_test/jobs-idle", &json!({})), json!({}));
    assert_eq!(server.get("/api/notes/mark/j1")["value"], "done", "the run of the job wrote its row");
}

/// `Date.now()` and `new Date()` of server code read the clock that `/_test/clock` moves (the ruling of the review of
/// Task 16); the difference of two reads is the advance, plus the real time between the reads (below one minute).
#[test]
fn date_in_server_code_follows_the_shifted_clock() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let first = server.get("/api/notes/now");
    let advance = 3_600_000;
    server.control("/_test/clock", &json!({"advanceMs": advance}));
    let second = server.get("/api/notes/now");
    for field in ["now", "date"] {
        let moved = second[field].as_i64().unwrap() - first[field].as_i64().unwrap();
        assert!((advance..advance + 60_000).contains(&moved), "{field} moved by {moved}");
    }
    assert_eq!(second["text"], true, "`Date()` still gives a text");
}

/// The requests that X3 sends while the gate of the hook is closed.
const PROBES_WHILE_GATED: usize = 200;

/// The call limit of an `after` hook (10 s by default) ends a hook that waits at its gate. On a slow machine the probes
/// of X3 took longer than that (the hook's reads of its gate share the one shared thread with the probes), so X3 gives
/// the server a limit far above the time-out of the test: only the gate ends the hook.
const NO_CALL_LIMIT: (&str, &str) = ("FERROBASE_SERVER_CODE_CALL_LIMIT_MS", "3600000");

/// X3: after a write, `/_test/settled` answers when its `after` hook ended. The hook of the fixture runs until the test
/// opens its gate, which the test does after it sent `settled`: no time is in the proof.
#[test]
fn settled_waits_for_the_after_hook_of_a_write() {
    let tmp = ferrobase_testlog::private_tempdir();
    let harness = harness();
    let server = start_test_server_with_env(&harness.app, &harness.web, tmp.path(), &[NO_CALL_LIMIT]);
    assert_eq!(server.post("/api/notes/write/w1")["written"], true);
    // The hook is running (and waits at its gate) when it has set its `started` mark.
    while server.get("/api/notes/mark/started-w1")["value"].is_null() {}
    std::thread::scope(|scope| {
        let settled = ferrobase_log::spawn_scoped(scope, || server.control("/_test/settled", &json!({})));
        // The gate is closed, so `settled` has not answered while the server serves this many other requests (a count of
        // requests, not a time: a `settled` that answers at once has answered by then).
        for _ in 0..PROBES_WHILE_GATED {
            server.get("/api/notes/mark/started-w1");
        }
        assert!(!settled.is_finished(), "settled answered while the hook waits at its gate");
        assert_eq!(server.post("/api/notes/open/w1")["opened"], true);
        assert_eq!(settled.join().unwrap(), json!({}));
    });
    assert_eq!(server.get("/api/notes/mark/w1")["value"], "done", "the after hook ended before settled answered");
}

/// `test-server` reads a setting of server code from its environment, as `serve` does: the start event of the settings
/// of server code has the call limit of the environment. The twin: with no such variable it has the default, 10 s.
#[test]
fn test_server_reads_the_call_limit_of_its_environment() {
    let harness = harness();
    for (env, expected) in
        [(&[("RUST_LOG", "info"), ("FERROBASE_SERVER_CODE_CALL_LIMIT_MS", "1234")][..], "1234"), (&[("RUST_LOG", "info")][..], "10000")]
    {
        let tmp = ferrobase_testlog::private_tempdir();
        let log = tmp.path().join("stderr.log");
        let stderr = Stdio::from(std::fs::File::create(&log).unwrap());
        let mut server = start_test_server_with(&harness.app, &harness.web, tmp.path(), env, &[], stderr);
        server.end_stdin();
        let text = std::fs::read_to_string(&log).unwrap();
        let line = text.lines().find(|line| line.contains("server_code_settings")).unwrap_or_else(|| panic!("no settings event: {text}"));
        assert!(line.contains(&format!("call_limit_ms={expected}")), "{line}");
    }
}

fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// M2: the data directory and its `db` directory are 0700, and the key file and each database file (the WAL and its shared
/// memory file too) 0600. The mode is set, not left to the umask of the machine.
#[test]
fn the_temporary_data_directory_and_its_files_are_private() {
    let tmp = ferrobase_testlog::private_tempdir();
    let mut server = start_test_server(tmp.path());
    // A write makes the WAL and its shared memory file.
    assert_eq!(server.post("/api/notes/write/p1")["written"], true);
    assert_eq!(server.post("/api/notes/open/p1")["opened"], true);
    server.control("/_test/settled", &json!({}));
    let data = std::fs::read_dir(tmp.path()).unwrap().next().unwrap().unwrap().path();
    assert_eq!(mode_of(&data), 0o700, "the data directory");
    assert_eq!(mode_of(&data.join("db")), 0o700, "the database directory");
    assert_eq!(mode_of(&data.join("secret.key")), 0o600, "the master key file: the keys of tokens and codes come from it");
    assert!(!data.join("server-code.key").exists(), "no key file of its own for tokens and codes");
    let files: Vec<_> = std::fs::read_dir(data.join("db")).unwrap().map(|entry| entry.unwrap().path()).collect();
    assert!(files.iter().any(|file| file.to_string_lossy().ends_with("-wal")), "a write made the WAL: {files:?}");
    for file in files {
        assert_eq!(mode_of(&file), 0o600, "{}", file.display());
    }
    server.end_stdin();
}

/// `test-server` always captures its push (plan 1e-7, ruling 7): the env names `FERROBASE_PUSH_*` have no effect, so it
/// opens the capture file. (The twin is in `tests/push_serve.rs`: `serve` with the same transport opens none.)
#[test]
fn the_push_env_names_are_ignored() {
    let tmp = ferrobase_testlog::private_tempdir();
    let harness = harness();
    let mut server = start_test_server_with_env(&harness.app, &harness.web, tmp.path(), &[("FERROBASE_PUSH_TRANSPORT", "send")]);
    let data = std::fs::read_dir(tmp.path()).unwrap().next().unwrap().unwrap().path();
    assert!(
        data.join("captured-push.jsonl").exists(),
        "the capture transport: {:?}",
        std::fs::read_dir(&data).unwrap().collect::<Vec<_>>()
    );
    server.end_stdin();
}

/// L5 (plan 1e-7, Task 11): `test-server` has the push ops and no backup ops: `push captured` answers an empty list; the
/// twin: `backup now` is `unknown_op`.
#[test]
fn the_test_server_has_the_push_ops() {
    let tmp = ferrobase_testlog::private_tempdir();
    let harness = harness();
    let mut server = start_test_server_on(&harness.app, &harness.web, tmp.path());
    let data = std::fs::read_dir(tmp.path()).unwrap().next().unwrap().unwrap().path();
    let data = data.to_str().unwrap();

    let captured = ferrobase(&["push", "captured", "--data", data, "--json"]).output().unwrap();
    assert_eq!(captured.status.code(), Some(0), "{}", String::from_utf8_lossy(&captured.stderr));
    let document: Value = serde_json::from_slice(&captured.stdout).unwrap();
    assert_eq!(document, json!({ "transport": "capture", "pushes": [] }));

    let backup = ferrobase(&["backup", "now", "--data", data, "--json"]).output().unwrap();
    assert_eq!(backup.status.code(), Some(1), "{}", String::from_utf8_lossy(&backup.stdout));
    let answer: Value = serde_json::from_slice(&backup.stdout).unwrap();
    assert_eq!(answer["error"]["code"], "unknown_op", "{answer}");

    // M8 of the review of Task 12 of plan 4c (ruling 27): `test-server` runs no package operation; the CLI shows its
    // `unknown_op` as `operations_need_serve`.
    let app = harness.app.to_str().unwrap();
    let install = ferrobase(&["package", "install", "./nothing", "--app", app, "--data", data, "--json"]).output().unwrap();
    assert_eq!(install.status.code(), Some(1), "{}", String::from_utf8_lossy(&install.stderr));
    let answer: Value = serde_json::from_slice(&install.stdout).unwrap();
    assert_eq!(answer["code"], "operations_need_serve", "{answer}");
    server.end_stdin();
}

/// I1 of the review of Task 18: `test-server` attaches the key of tokens and codes (the master key of its temporary data
/// directory): a route signs and verifies a token, and issues and redeems a code.
#[test]
fn the_test_server_gives_tokens_and_codes_a_key() {
    let harness = harness();
    let app = ferrobase_testlog::private_tempdir();
    for entry in std::fs::read_dir(&harness.app).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "node_modules" {
            continue;
        }
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &app.path().join(&name));
        } else {
            std::fs::copy(entry.path(), app.path().join(&name)).unwrap();
        }
    }
    std::os::unix::fs::symlink(Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap(), app.path().join("node_modules")).unwrap();
    key_routes::add_key_routes(app.path());
    let tmp = ferrobase_testlog::private_tempdir();
    let web = ferrobase_testlog::private_tempdir();
    run_ok(&["build", "--app", app.path().to_str().unwrap(), "--out", web.path().to_str().unwrap()]);
    let mut server = start_test_server_on(app.path(), web.path(), tmp.path());
    key_routes::assert_keys_work(&format!("{}/api/notes", server.url));
    server.end_stdin();
}

/// X4: `serve` has none of the control routes.
#[test]
fn the_control_routes_are_not_on_serve() {
    let harness = harness();
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app_with(&harness.app, data.path(), &["--prebuilt", harness.web.to_str().unwrap()]);
    for path in ["/_test/settled", "/_test/jobs-idle", "/_test/clock", "/_test/mail"] {
        let answer = ureq::post(&format!("{}{path}", server.url)).set("Content-Type", "application/json").send_string("{\"advanceMs\":1}");
        // The static-file fallback of `serve` answers a method that is not GET or HEAD with 405 and its `Allow`.
        match answer {
            Err(ureq::Error::Status(code, response)) => {
                assert_eq!(code, 405, "{path}");
                assert_eq!(response.header("Allow"), Some("GET, HEAD"), "{path}");
            }
            other => panic!("{path} is not a route of serve: {other:?}"),
        }
    }
}

/// X7: no option names a data directory.
#[test]
fn test_server_has_no_data_option() {
    let harness = harness();
    let output = exit_output(&mut ferrobase(&["test-server", "--app", harness.app.to_str().unwrap(), "--data", "/tmp/x"]));
    assert_eq!(output.status.code(), Some(2), "a usage error");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("unexpected argument '--data'"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// `--trusted-proxy` is a flag of the key `http.trustedProxy`: a value that is no range is refused with that key. The twin:
/// a range starts the server.
#[test]
fn test_server_takes_the_trusted_proxy_flag_as_the_key() {
    let harness = harness();
    let output = exit_output(&mut ferrobase(&[
        "test-server",
        "--app",
        harness.app.to_str().unwrap(),
        "--prebuilt",
        harness.web.to_str().unwrap(),
        "--trusted-proxy",
        "not-a-range",
    ]));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("http.trustedProxy"), "{stderr}");
    let tmp = ferrobase_testlog::private_tempdir();
    let mut server =
        start_test_server_with(&harness.app, &harness.web, tmp.path(), &[], &["--trusted-proxy", "127.0.0.1/32"], Stdio::inherit());
    assert_eq!(server.ready["event"], "ready");
    assert!(server.end_stdin().success());
}

struct Stub;

impl Control for Stub {
    fn settled(&self) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async {})
    }

    fn jobs_idle(&self) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async {})
    }

    fn advance(&self, by_ms: i64) -> Option<i64> {
        (by_ms != i64::MAX).then(|| 1_000 + by_ms)
    }

    fn user(&self, _role: String, _superuser: bool) -> Pin<Box<dyn Future<Output = Result<NewUser, UserRefusal>> + Send>> {
        Box::pin(async { Ok(NewUser { id: "u1".to_string(), token: "t1".to_string() }) })
    }

    fn session(&self, _email: String) -> Pin<Box<dyn Future<Output = Result<NewUser, UserRefusal>> + Send>> {
        Box::pin(async { Ok(NewUser { id: "u1".to_string(), token: "t1".to_string() }) })
    }

    fn mails(&self) -> Pin<Box<dyn Future<Output = Result<Value, UserRefusal>> + Send>> {
        Box::pin(async { Ok(json!({"transport": "capture", "mails": []})) })
    }
}

/// The real control router, served on a socket of the test with the peer address `peer` for each connection.
async fn serve_control(peer: &str) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let peer: SocketAddr = peer.parse().unwrap();
    let router = control_router(Arc::new(Stub), port).layer(MockConnectInfo(peer));
    ferrobase_log::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    port
}

const CONTROL_ROUTES: [(&str, &str); 6] = [
    ("/_test/settled", "{}"),
    ("/_test/jobs-idle", "{}"),
    ("/_test/clock", "{\"advanceMs\":5}"),
    ("/_test/user", "{\"role\":\"member\"}"),
    ("/_test/session", "{\"email\":\"ann@example.test\"}"),
    ("/_test/mail", "{}"),
];

async fn post(port: u16, path: &str, body: &str, host: Option<&str>, content_type: &str) -> (u16, String) {
    let mut request = ferrobase_client_tls::builder()
        .unwrap()
        .build()
        .unwrap()
        .post(format!("http://127.0.0.1:{port}{path}"))
        .header("Content-Type", content_type)
        .body(body.to_string());
    if let Some(host) = host {
        request = request.header("Host", host);
    }
    let response = request.send().await.unwrap();
    (response.status().as_u16(), response.text().await.unwrap())
}

/// X5b: the router itself refuses a peer that is not loopback, a wrong host and a type that is not JSON, and answers the
/// twin with each header right: a router with no guard fails here, where the table of `control_guard` cannot see it.
#[tokio::test]
async fn the_control_router_refuses_a_peer_that_is_not_loopback_and_a_bad_host_or_content_type() {
    let outside = serve_control("203.0.113.7:4000").await;
    for (path, body) in CONTROL_ROUTES {
        let host = format!("127.0.0.1:{outside}");
        let (status, text) = post(outside, path, body, Some(&host), "application/json").await;
        assert_eq!(status, 403, "{path} from a peer that is not loopback: {text}");
        assert!(text.contains("forbidden"), "{text}");
    }
    let port = serve_control("127.0.0.1:4000").await;
    for (path, body) in CONTROL_ROUTES {
        let (status, text) = post(port, path, body, Some("evil.example:80"), "application/json").await;
        assert_eq!(status, 403, "{path} with a wrong host: {text}");
        let host = format!("127.0.0.1:{port}");
        let (status, text) = post(port, path, body, Some(&host), "text/plain").await;
        assert_eq!(status, 403, "{path} with a type that is not JSON: {text}");
        let (status, text) = post(port, path, body, Some(&host), "application/json").await;
        assert_eq!(status, 200, "{path} with each header right: {text}");
        let host = format!("localhost:{port}");
        let (status, _) = post(port, path, body, Some(&host), "application/json").await;
        assert_eq!(status, 200, "{path} by the name localhost");
    }
    let host = format!("127.0.0.1:{port}");
    let (_, text) = post(port, "/_test/clock", "{\"advanceMs\":5}", Some(&host), "application/json").await;
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), json!({"now": 1_005}));
    let (status, _) = post(port, "/_test/clock", "{\"advanceMs\":-1}", Some(&host), "application/json").await;
    assert_eq!(status, 400, "a negative advance is refused");
    let overflow = format!("{{\"advanceMs\":{}}}", i64::MAX);
    let (status, text) = post(port, "/_test/clock", &overflow, Some(&host), "application/json").await;
    assert_eq!(status, 400, "an advance that overflows the clock is refused: {text}");
    let (_, text) = post(port, "/_test/mail", "{}", Some(&host), "application/json").await;
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), json!({"transport": "capture", "mails": []}));
}

/// The status and the body of an answer; a body that is not JSON is its text, so that an assertion shows it.
fn answer_of(answer: Result<ureq::Response, ureq::Error>) -> (u16, Value) {
    let (status, response) = match answer {
        Ok(response) => (response.status(), response),
        Err(ureq::Error::Status(code, response)) => (code, response),
        Err(error) => panic!("no answer: {error}"),
    };
    let text = response.into_string().unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

fn get_with(url: &str, token: Option<&str>) -> (u16, Value) {
    let mut request = ureq::get(url);
    if let Some(token) = token {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    answer_of(request.call())
}

fn post_user(server: &TestServer, body: &str) -> (u16, Value) {
    answer_of(ureq::post(&format!("{}/_test/user", server.url)).set("Content-Type", "application/json").send_string(body))
}

/// X8: `/_test/user` makes a user and an access token of a new session of it (1c's `user_create` and `session_token`). The
/// private route `/whoami` of the fixture answers 401 with no token and, with the token, the user that the route made, in the
/// role that was asked; a second call makes another user; the superuser flag reaches the user; a role that is not a role name is a 422.
#[test]
fn the_user_route_makes_a_user_whose_token_reaches_a_private_route() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let whoami = format!("{}/api/notes/whoami", server.url);
    assert_eq!(get_with(&whoami, None).0, 401, "the route is private");

    let (status, member) = post_user(&server, "{\"role\":\"member\"}");
    assert_eq!(status, 200, "{member}");
    let (id, token) = (member["id"].as_str().unwrap().to_string(), member["token"].as_str().unwrap().to_string());
    let (status, who) = get_with(&whoami, Some(&token));
    assert_eq!(status, 200, "{who}");
    assert_eq!(who, json!({"id": id, "role": "member"}));
    let (_, me) = get_with(&format!("{}/api/auth/me", server.url), Some(&token));
    assert_eq!(me["user"]["superuser"], false, "{me}");

    let (_, other) = post_user(&server, "{\"role\":\"admin\"}");
    assert_ne!(other["id"], member["id"]);
    let (_, who) = get_with(&whoami, other["token"].as_str());
    assert_eq!(who["role"], "admin");

    let (status, boss) = post_user(&server, "{\"role\":\"member\",\"superuser\":true}");
    assert_eq!(status, 200, "{boss}");
    let (_, me) = get_with(&format!("{}/api/auth/me", server.url), boss["token"].as_str());
    assert_eq!(me["user"]["superuser"], true, "{me}");

    let (status, refused) = post_user(&server, "{\"role\":\"Not A Role\"}");
    assert_eq!(status, 422, "{refused}");
    assert_eq!(refused["error"]["code"], "invalid_role", "{refused}");
    let (status, refused) = post_user(&server, "{\"role\":\"member\",\"extra\":1}");
    assert_eq!(status, 422, "an unknown field is refused: {refused}");
}

/// The test server listens on a free port: a signed URL of a file carries that port, so a client of the test server can
/// fetch it (final review of 1e-2, finding 2).
#[test]
fn a_signed_url_of_the_test_server_has_the_port_of_its_listener() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let (_, member) = post_user(&server, "{\"role\":\"member\"}");
    let token = member["token"].as_str().unwrap().to_string();
    let (status, uploaded) =
        answer_of(ureq::post(&format!("{}/api/files", server.url)).set("Authorization", &format!("Bearer {token}")).send_bytes(b"hello"));
    assert_eq!(status, 200, "{uploaded}");
    let id = uploaded["id"].as_str().unwrap().to_string();
    let (status, signed) = answer_of(
        ureq::post(&format!("{}/api/files/sign", server.url))
            .set("Authorization", &format!("Bearer {token}"))
            .set("Content-Type", "application/json")
            .send_string(&json!({ "ids": [&id] }).to_string()),
    );
    assert_eq!(status, 200, "{signed}");
    let url = signed["urls"][&id].as_str().unwrap();
    assert!(url.starts_with(&format!("{}/api/files/{id}?", server.url)), "{url} is not on {}", server.url);
    let response = ureq::get(url).call().unwrap();
    assert_eq!(response.into_string().unwrap(), "hello");
}

/// X9: `serve` has no `/_test/user`: its static-file fallback answers a POST with 405, as for the other control routes.
#[test]
fn the_user_route_is_not_on_serve() {
    let harness = harness();
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app_with(&harness.app, data.path(), &["--prebuilt", harness.web.to_str().unwrap()]);
    let answer = ureq::post(&format!("{}/_test/user", server.url))
        .set("Content-Type", "application/json")
        .send_string("{\"role\":\"member\",\"superuser\":true}");
    match answer {
        Err(ureq::Error::Status(code, response)) => {
            assert_eq!(code, 405);
            assert_eq!(response.header("Allow"), Some("GET, HEAD"));
        }
        other => panic!("/_test/user is not a route of serve: {other:?}"),
    }
}

/// X10: `serve` has no `/_test/session`. A route of `serve` that is not there falls to its static-file fallback, which
/// answers a POST with 405 and its `Allow` (as X4 and X9), so a route that mints a session for any email is not there.
#[test]
fn the_session_route_is_not_on_serve() {
    let harness = harness();
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app_with(&harness.app, data.path(), &["--prebuilt", harness.web.to_str().unwrap()]);
    let answer = ureq::post(&format!("{}/_test/session", server.url))
        .set("Content-Type", "application/json")
        .send_string("{\"email\":\"ann@example.test\"}");
    match answer {
        Err(ureq::Error::Status(code, response)) => {
            assert_eq!(code, 405);
            assert_eq!(response.header("Allow"), Some("GET, HEAD"));
        }
        other => panic!("/_test/session is not a route of serve: {other:?}"),
    }
}

/// `serve` has no `/_test/mail`: its static-file fallback answers a POST with 405 and its `Allow`, as for the other control
/// routes (X4, X9, X10).
#[test]
fn the_mail_route_is_not_on_serve() {
    let harness = harness();
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app_with(&harness.app, data.path(), &["--prebuilt", harness.web.to_str().unwrap()]);
    let answer = ureq::post(&format!("{}/_test/mail", server.url)).set("Content-Type", "application/json").send_string("{}");
    match answer {
        Err(ureq::Error::Status(code, response)) => {
            assert_eq!(code, 405);
            assert_eq!(response.header("Allow"), Some("GET, HEAD"));
        }
        other => panic!("/_test/mail is not a route of serve: {other:?}"),
    }
}

/// `/_test/mail` gives the captured mails of the test server in the form of the capture file: the bcc only under
/// `recipients.bcc`, the headers (`Auto-Submitted`, the origin, the app header), the SHA-256 of each attachment. It gives
/// the last 100, the oldest first. Each send takes one slot and `mail.sendsPerMinute` is 60: the 101 sends are more than one
/// window holds, so the test moves the clock by a minute after each 20 sends (the mail service counts on the shifted clock).
#[test]
fn the_mail_route_gives_the_captured_mails() {
    use sha2::Digest as _;
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let sent = server.post("/api/notes/mail");
    assert_eq!(sent["recipients"], 3, "{sent}");
    let captured = server.control("/_test/mail", &json!({}));
    assert_eq!(captured["transport"], "capture", "{captured}");
    let mails = captured["mails"].as_array().unwrap();
    assert_eq!(mails.len(), 1, "{captured}");
    let mail = &mails[0];
    assert_eq!(mail["to"], "ann@example.test", "{mail}");
    assert_eq!(mail["subject"], "Hello", "{mail}");
    assert_eq!(mail["recipients"]["to"], json!([{"address": "ann@example.test", "name": "Ann"}]), "{mail}");
    assert_eq!(mail["recipients"]["cc"], json!([{"address": "cat@example.test"}]), "{mail}");
    assert_eq!(mail["recipients"]["bcc"], json!([{"address": "bob@example.test"}]), "{mail}");
    let headers = json!({"Auto-Submitted": "auto-replied", "X-Ferrobase-Origin": "package/notes", "X-Harness-Loop": "h.example"});
    assert_eq!(mail["headers"], headers, "{mail}");
    assert_eq!(mail["from_name"], "Harness", "{mail}");
    let sha: String = sha2::Sha256::digest(b"hi").iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(mail["attachments"], json!([{"name": "a.txt", "type": "text/plain", "bytes": 2, "sha256": sha}]), "{mail}");
    // 100 more sends, 101 in all: the list holds the last 100, the oldest first, so the first one is gone.
    for n in 1..=100 {
        if n % 20 == 0 {
            server.control("/_test/clock", &json!({"advanceMs": 60_000}));
        }
        let sent = server.post(&format!("/api/notes/mail?n={n}"));
        assert_eq!(sent["recipients"], 3, "send {n}: {sent}");
    }
    let captured = server.control("/_test/mail", &json!({}));
    let subjects: Vec<&str> = captured["mails"].as_array().unwrap().iter().map(|mail| mail["subject"].as_str().unwrap()).collect();
    let expected: Vec<String> = (1..=100).map(|n| format!("Hello {n}")).collect();
    assert_eq!(subjects, expected, "the last 100, the oldest first");
}

/// A capture file with a line that is not JSON fails closed: `/_test/mail` answers 500 `server_error` with a fixed message,
/// and the body holds no text of the file.
#[test]
fn the_mail_route_answers_500_for_a_bad_capture_file() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    assert_eq!(server.post("/api/notes/mail")["recipients"], 3);
    let data = std::fs::read_dir(tmp.path()).unwrap().next().unwrap().unwrap().path();
    let mut file = std::fs::OpenOptions::new().append(true).open(data.join("captured-mail.jsonl")).unwrap();
    std::io::Write::write_all(&mut file, b"g14-marker-not-json\n").unwrap();
    let (status, body) =
        answer_of(ureq::post(&format!("{}/_test/mail", server.url)).set("Content-Type", "application/json").send_string("{}"));
    assert_eq!(status, 500, "{body}");
    assert_eq!(body, json!({"error": {"code": "server_error", "message": "the captured mails cannot be read"}}));
    let text = body.to_string();
    for value in ["g14-marker", "ann@example.test", "Hello"] {
        assert!(!text.contains(value), "{text}");
    }
}

/// The web build of the seed fixture of Task 6 (`demo` and `extra`), made once for each test process, in a private
/// directory of that process (as the harness). The build does not depend on the copy of the app that a test serves, so
/// each test copies the fixture itself: the cache of snapshots is in the copy.
fn seeded_web() -> &'static Path {
    static WEB: OnceLock<(tempfile::TempDir, PathBuf)> = OnceLock::new();
    &WEB.get_or_init(|| {
        let root = ferrobase_testlog::private_tempdir();
        let app = fixture_app();
        let web = root.path().join("web");
        run_ok(&["build", "--app", app.path().to_str().unwrap(), "--out", web.to_str().unwrap()]);
        (root, web)
    })
    .1
}

/// `test-server` on `app` with the arguments `more`; its stderr (at `info`) goes to the file `log`.
fn start_seeded(app: &Path, tmp: &Path, more: &[&str], log: &Path) -> TestServer {
    let stderr = Stdio::from(std::fs::File::create(log).unwrap());
    start_test_server_with(app, seeded_web(), tmp, &[("RUST_LOG", "info")], more, stderr)
}

fn session_of(server: &TestServer, email: &str) -> (u16, Value) {
    answer_of(
        ureq::post(&format!("{}/_test/session", server.url))
            .set("Content-Type", "application/json")
            .send_string(&json!({ "email": email }).to_string()),
    )
}

/// The id of the user `email` and the titles that the route of `demo` answers to its session.
fn titles_as(server: &TestServer, email: &str) -> (String, Value) {
    let (status, session) = session_of(server, email);
    assert_eq!(status, 200, "{session}");
    let token = session["token"].as_str().unwrap().to_string();
    assert!(!token.is_empty(), "{session}");
    let (status, titles) = get_with(&format!("{}/api/demo/titles", server.url), Some(&token));
    assert_eq!(status, 200, "{titles}");
    (session["id"].as_str().unwrap().to_string(), titles)
}

/// The titles of the seed of `env`, in the order of their ids: the id of a seeded row depends on its package and its env.
fn seeded_titles(env: &str, rows: &[(&str, &str, &str)]) -> Value {
    let mut pairs: Vec<(String, &str)> =
        rows.iter().map(|(package, key, title)| (seed_row_id(package, env, key).unwrap(), *title)).collect();
    pairs.sort();
    Value::from(pairs.into_iter().map(|(_, title)| title).collect::<Vec<_>>())
}

const TEST_ROWS: [(&str, &str, &str); 3] = [("demo", "n1", "first"), ("demo", "n2", "second"), ("extra", "e1", "extra")];

fn read_log(log: &Path) -> String {
    std::fs::read_to_string(log).unwrap()
}

/// T1: a test server of an app with seeds serves the seed of the environment `test`; `/_test/session` gives a session of the
/// seeded user, whose id is the id that the seed source derives from the email, and its token reads the seeded rows.
#[test]
fn a_test_server_serves_the_seed() {
    let (app, tmp, logs) = (fixture_app(), ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let mut server = start_seeded(app.path(), tmp.path(), &[], &logs.path().join("one.log"));
    let (id, titles) = titles_as(&server, "ann@example.test");
    assert_eq!(id, seed_user_id("ann@example.test"));
    assert_eq!(titles, seeded_titles("test", &TEST_ROWS));
    server.end_stdin();
}

/// T2: a second test server on the same app reuses the snapshot of the first (and the first made it); the rows are the same.
#[test]
fn a_second_test_server_reuses_the_snapshot() {
    let (app, tmp, logs) = (fixture_app(), ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let (first_log, second_log) = (logs.path().join("one.log"), logs.path().join("two.log"));
    let mut first = start_seeded(app.path(), tmp.path(), &[], &first_log);
    let (_, titles) = titles_as(&first, "ann@example.test");
    first.end_stdin();
    assert!(read_log(&first_log).contains("seed_snapshot_made"), "{}", read_log(&first_log));
    assert!(!read_log(&first_log).contains("seed_snapshot_reused"), "{}", read_log(&first_log));

    let mut second = start_seeded(app.path(), tmp.path(), &[], &second_log);
    let (_, again) = titles_as(&second, "ann@example.test");
    second.end_stdin();
    assert!(read_log(&second_log).contains("seed_snapshot_reused"), "{}", read_log(&second_log));
    assert!(!read_log(&second_log).contains("seed_snapshot_made"), "{}", read_log(&second_log));
    assert_eq!(titles, again);
}

/// T3: `--env demo` seeds the environment `demo` (its seed writes a row that `test` does not), and the cache holds one
/// snapshot for each environment.
#[test]
fn an_environment_of_its_own() {
    let (app, tmp, logs) = (fixture_app(), ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let mut test = start_seeded(app.path(), tmp.path(), &[], &logs.path().join("one.log"));
    let (_, titles) = titles_as(&test, "ann@example.test");
    test.end_stdin();
    assert!(!titles.as_array().unwrap().contains(&json!("demo only")), "{titles}");

    let mut demo = start_seeded(app.path(), tmp.path(), &["--env", "demo"], &logs.path().join("two.log"));
    let (_, titles) = titles_as(&demo, "ann@example.test");
    demo.end_stdin();
    let rows = [TEST_ROWS[0], TEST_ROWS[1], TEST_ROWS[2], ("demo", "n3", "demo only")];
    assert_eq!(titles, seeded_titles("demo", &rows));

    let keys = std::fs::read_dir(app.path().join(".ferrobase/cache/seed"))
        .unwrap()
        .filter(|entry| entry.as_ref().unwrap().path().is_dir())
        .count();
    assert_eq!(keys, 2, "one snapshot for each environment");
}

/// `/_test/session` takes an email, not the id of a user: the id of the seeded user is refused (422 `invalid_email`), and the
/// email of the same user (in another case) is the way in.
#[test]
fn the_session_route_takes_an_email_only() {
    let (app, tmp, logs) = (fixture_app(), ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let mut server = start_seeded(app.path(), tmp.path(), &[], &logs.path().join("one.log"));
    let (status, refused) = session_of(&server, &seed_user_id("ann@example.test"));
    assert_eq!((status, &refused["error"]["code"]), (422, &json!("invalid_email")), "{refused}");
    let (status, session) = session_of(&server, "Ann@Example.test");
    assert_eq!(status, 200, "{session}");
    assert_eq!(session["id"], seed_user_id("ann@example.test"));
    server.end_stdin();
}

/// T5: the ready line of a start that seeds has `seed.day`, `seed.startMs` and `seed.utcOffsetMinutes`: the day of
/// `seed.clock`, its noon in UTC and the offset of the env. With no `seed.clock` it is the fixed start, `2026-01-01` at
/// midnight, and with no offset it is 0.
#[test]
fn the_ready_line_has_the_day_of_the_seed() {
    let (app, tmp, logs) = (fixture_app(), ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let stderr = Stdio::from(std::fs::File::create(logs.path().join("day.log")).unwrap());
    let env = [("FERROBASE_SEED_CLOCK", "2026-03-15"), ("FERROBASE_SEED_UTC_OFFSET_MINUTES", "-300")];
    let mut day = start_test_server_with(app.path(), seeded_web(), tmp.path(), &env, &[], stderr);
    let want = json!({ "day": "2026-03-15", "startMs": 1_773_576_000_000_i64, "utcOffsetMinutes": -300 });
    assert_eq!(day.ready["seed"], want, "{}", day.ready);
    day.end_stdin();
    let mut fixed = start_seeded(app.path(), tmp.path(), &[], &logs.path().join("fixed.log"));
    let want = json!({ "day": "2026-01-01", "startMs": 1_767_225_600_000_i64, "utcOffsetMinutes": 0 });
    assert_eq!(fixed.ready["seed"], want, "{}", fixed.ready);
    fixed.end_stdin();
}

/// T5b: the other input of `seed.clock` of `test-server` (it has no `--set`, no configuration file and no `.env`, as its data
/// directory is new): `ferrobase.seed.clock` of the app's `package.json`.
#[test]
fn the_package_json_gives_the_day_of_the_seed() {
    let (app, tmp, logs) = (fixture_app(), ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    common::seed::set_package_clock(app.path(), common::seed::CLOCK_DAY);
    let mut server = start_seeded(app.path(), tmp.path(), &[], &logs.path().join("package.log"));
    let want = json!({ "day": common::seed::CLOCK_DAY, "startMs": common::seed::CLOCK_DAY_NOON_MS, "utcOffsetMinutes": 0 });
    assert_eq!(server.ready["seed"], want, "{}", server.ready);
    server.end_stdin();
}

/// T6: a `seed.clock` that is no day stops the start: the exit status is not 0 and stderr names the key.
#[test]
fn a_bad_day_stops_the_start() {
    let (app, tmp) = (fixture_app(), ferrobase_testlog::private_tempdir());
    let mut command = ferrobase(&["test-server", "--app", app.path().to_str().unwrap(), "--prebuilt", seeded_web().to_str().unwrap()]);
    command.env("TMPDIR", tmp.path()).env("FERROBASE_SEED_CLOCK", "2026-02-30").stdin(Stdio::null());
    let output = exit_output(&mut command);
    assert!(!output.status.success(), "{:?}", output.status);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("seed.clock") && stderr.contains("invalid_config"), "{stderr}");
}

/// A `seed.utcOffsetMinutes` out of its range stops the start: the exit status is not 0 and stderr names the key.
#[test]
fn a_bad_utc_offset_stops_the_start() {
    let (app, tmp) = (fixture_app(), ferrobase_testlog::private_tempdir());
    let mut command = ferrobase(&["test-server", "--app", app.path().to_str().unwrap(), "--prebuilt", seeded_web().to_str().unwrap()]);
    command.env("TMPDIR", tmp.path()).env("FERROBASE_SEED_UTC_OFFSET_MINUTES", "841").stdin(Stdio::null());
    let output = exit_output(&mut command);
    assert!(!output.status.success(), "{:?}", output.status);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("seed.utcOffsetMinutes") && stderr.contains("invalid_config"), "{stderr}");
}

/// T4: an app with no seed writes no cache, and `/_test/session` of an email that no user has answers 404 `not_found`.
/// Its ready line has no `seed`.
#[test]
fn no_seed_no_cache() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    assert!(server.ready.get("seed").is_none(), "{}", server.ready);
    let (status, answer) = session_of(&server, "nobody@example.test");
    assert_eq!(status, 404, "{answer}");
    assert_eq!(answer["error"]["code"], "not_found", "{answer}");
    assert!(!harness().app.join(".ferrobase").exists(), "a start with no seed makes no cache");
}
