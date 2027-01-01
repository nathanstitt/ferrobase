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
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{Arc, OnceLock},
};

use axum::extract::connect_info::MockConnectInfo;
use common::{EXAMPLE, copy_dir, exit_output, ferrobase, seed::fixture_app, start_app_with, wait_guarded};
use ferrobase::test_server::{
    BrowserSession, CLAIM_LIFE_MS, CLAIM_PATH, CONTROL_HEADER, Control, ControlToken, Drained, NewUser, RESET_PATH, RecordRequest, Settled,
    Slot, UserRefusal, control_paths, control_router,
};
use ferrobase_data::seed::{seed_row_id, seed_user_id};
use ferrobase_sync::test_support::HANG_GUARD;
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
    HARNESS.get_or_init(|| harness_with(""))
}

/// The server code of the cron tests: a schedule of each minute, whose job counts its runs in `mark:tick`.
const CRON_CODE: &str = "\
import { cron } from 'ferrobase:server'
jobs.define('tick', async () => {
    await kv.set('mark:tick', String(Number((await kv.get('mark:tick')) ?? 0) + 1))
})
cron.schedule('every-minute', '* * * * *', 'tick')
";

/// The app of `harness` with `CRON_CODE`: its own app, so that no other test has a job of each minute.
fn cron_harness() -> &'static Harness {
    static HARNESS: OnceLock<Harness> = OnceLock::new();
    HARNESS.get_or_init(|| harness_with(CRON_CODE))
}

/// The app of `harness` with `more_code` at the end of the server code of `notes`, and its web build.
fn harness_with(more_code: &str) -> Harness {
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
    // The example's seeds (of `notes`, `drive`, `calendar` and `contacts`) are left out, as
    // `client/tests/global-setup.ts` does: with one, each start makes or restores a seed snapshot.
    std::fs::remove_file(app.join("packages/notes/seed.ts")).unwrap();
    std::fs::remove_file(app.join("packages/drive/seed.ts")).unwrap();
    std::fs::remove_file(app.join("packages/calendar/seed.ts")).unwrap();
    std::fs::remove_file(app.join("packages/contacts/seed.ts")).unwrap();
    std::fs::copy(client_fixtures().join("kinds/schema.ts"), app.join("packages/kinds/schema.ts")).unwrap();
    let code = std::fs::read_to_string(client_fixtures().join("harness/packages/notes/server/index.ts")).unwrap();
    std::fs::write(app.join("packages/notes/server/index.ts"), format!("{code}\n{more_code}")).unwrap();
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
    let mut command = ferrobase(&["test-server", "--app", app.to_str().unwrap(), "--prebuilt", web.to_str().unwrap()]);
    command.args(more).env("TMPDIR", tmp).envs(env.iter().copied()).stderr(stderr);
    ready_server(command)
}

/// Spawns `command` (a `test-server` with its arguments) with piped stdin and stdout, and reads its ready line.
fn ready_server(mut command: std::process::Command) -> TestServer {
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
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
        let response = self.control_post(path).send_string(&body.to_string());
        json_of(response.unwrap_or_else(|error| panic!("{path}: {error}")))
    }

    /// A `POST` of the control route `path` with the headers that the control guard wants: JSON and the control token.
    fn control_post(&self, path: &str) -> ureq::Request {
        common::control_post(&self.url, &self.ready, path)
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

/// Ruling 1b of plan test-e2e: SIGHUP neither stops nor reloads `test-server` (its build is a prebuilt directory): it logs
/// `sighup_ignored` and serves on.
#[test]
fn sighup_neither_stops_nor_reloads_the_test_server() {
    let tmp = ferrobase_testlog::private_tempdir();
    let harness = harness();
    let mut server = start_test_server_with(&harness.app, &harness.web, tmp.path(), &[("RUST_LOG", "info")], &[], Stdio::piped());
    let stderr = server.child.stderr.take().unwrap();
    let (sent, lines) = std::sync::mpsc::channel::<String>();
    let _reader = ferrobase_log::spawn_thread(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if sent.send(line).is_err() {
                break;
            }
        }
    });
    let pid = i32::try_from(server.child.id()).unwrap();
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGHUP).unwrap();
    let seen = loop {
        let line = lines.recv_timeout(HANG_GUARD).expect("a line about the SIGHUP");
        if line.contains("sighup_ignored") || line.contains("reload_requested") {
            break line;
        }
    };
    assert!(seen.contains("sighup_ignored"), "the SIGHUP is ignored: {seen}");
    assert_eq!(server.get("/api/notes/ping")["pong"], true, "it serves on");
    let status = server.end_stdin();
    assert!(status.success(), "{status}");
    let rest: Vec<String> = lines.iter().collect();
    assert!(!rest.iter().any(|line| line.contains("reload_requested") || line.contains("reloaded")), "no reload: {rest:?}");
}

/// Ruling 1c of plan test-e2e: without `--prebuilt`, `test-server` builds the web app one time into a private directory
/// beside its data directory (not in it, so a new data directory needs no new build), and removes both at the end.
#[test]
fn without_prebuilt_the_build_is_private_and_outside_the_data_directory() {
    const DATA: &str = "ferrobase-test-server-";
    const BUILD: &str = "ferrobase-test-build-";
    let tmp = ferrobase_testlog::private_tempdir();
    let mut command = ferrobase(&["test-server", "--app", harness().app.to_str().unwrap()]);
    command.env("TMPDIR", tmp.path()).stderr(Stdio::inherit());
    let mut server = ready_server(command);
    assert_eq!(server.get("/api/notes/ping")["pong"], true);
    let made: std::collections::BTreeMap<String, PathBuf> = std::fs::read_dir(tmp.path())
        .unwrap()
        .map(|entry| entry.unwrap())
        .map(|entry| (entry.file_name().to_string_lossy().into_owned(), entry.path()))
        .collect();
    let kind = |name: &str| [DATA, BUILD].into_iter().find(|prefix| name.starts_with(prefix)).unwrap_or(name).to_string();
    let kinds: std::collections::BTreeSet<String> = made.keys().map(|name| kind(name)).collect();
    let expected: std::collections::BTreeSet<String> = [DATA, BUILD].into_iter().map(String::from).collect();
    assert_eq!(kinds, expected, "{made:?}");
    for path in made.values() {
        assert_eq!(mode_of(path), 0o700, "{}", path.display());
    }
    let data = made.iter().find(|(name, _)| name.starts_with(DATA)).unwrap().1;
    let in_data: std::collections::BTreeSet<String> =
        std::fs::read_dir(data).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert!(!in_data.contains("build") && !in_data.contains("cache"), "no build in the data directory: {in_data:?}");
    let status = server.end_stdin();
    assert!(status.success(), "{status}");
    let left: Vec<_> = std::fs::read_dir(tmp.path()).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert!(left.is_empty(), "the data and the build directories are removed: {left:?}");
}

/// As `serve` with no `--prebuilt`: the one build of `test-server` writes the generated types of the server code first,
/// so an app whose `ferrobase-fields.ts` is missing (its server code imports it) starts, and the file is written again.
#[test]
fn without_prebuilt_the_generated_types_are_written_before_the_build() {
    const FIELDS: &str = "packages/notes/server/ferrobase-fields.ts";
    let app = common::example_copy();
    std::fs::remove_file(app.path().join(FIELDS)).unwrap();
    let tmp = ferrobase_testlog::private_tempdir();
    let mut command = ferrobase(&["test-server", "--app", app.path().to_str().unwrap()]);
    command.env("TMPDIR", tmp.path()).stderr(Stdio::inherit());
    let mut server = ready_server(command);
    assert!(app.path().join(FIELDS).is_file(), "the field references are written again");
    let status = server.end_stdin();
    assert!(status.success(), "{status}");
}

/// The one build of `test-server` checks the load under `serverCode.loadedMemoryMaxMb` of its layers (G148), as the
/// server that it starts then loads it.
#[test]
fn without_prebuilt_the_build_has_the_loaded_memory_max_of_the_layers() {
    let app = common::example_copy();
    common::keep_80_mib_at_load(&app.path().join("packages/notes/server/index.ts"));
    let tmp = ferrobase_testlog::private_tempdir();
    let mut command = ferrobase(&["test-server", "--app", app.path().to_str().unwrap()]);
    command.env("TMPDIR", tmp.path()).env("FERROBASE_SERVER_CODE_LOADED_MEMORY_MAX_MB", "128").stderr(Stdio::inherit());
    let mut server = ready_server(command);
    // The ready line comes after the build and the start of the server on it.
    let status = server.end_stdin();
    assert!(status.success(), "{status}");
}

/// Ruling 1c and the durability item: a stop that comes during the one build (here a SIGTERM while the hook holds the
/// evaluation of a schema in the build) stops the build in order (`build_stopped`: its task ended before the build
/// directory was removed), and the exit is in order with no directory left.
#[test]
fn a_stop_during_the_build_stops_it_in_order_and_removes_the_build_directory() {
    let tmp = ferrobase_testlog::private_tempdir();
    let mut child = ferrobase(&["test-server", "--app", harness().app.to_str().unwrap()])
        .env("TMPDIR", tmp.path())
        .env("RUST_LOG", "info")
        .env("FERROBASE_TEST_HOLD_SCHEMA_EVALUATION", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (sent, lines) = std::sync::mpsc::channel::<String>();
    let _reader = ferrobase_log::spawn_thread(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if sent.send(line).is_err() {
                break;
            }
        }
    });
    let mut seen = Vec::new();
    loop {
        let line = lines.recv_timeout(HANG_GUARD).unwrap_or_else(|_| {
            let _ = child.kill();
            panic!("the build never held its schema evaluation:\n{}", seen.join("\n"))
        });
        let held = line.contains("test hook: the schema evaluation is held");
        seen.push(line);
        if held {
            break;
        }
    }
    let pid = i32::try_from(child.id()).unwrap();
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGTERM).unwrap();
    let status = wait_guarded(&mut child).unwrap();
    seen.extend(lines.iter());
    let log = seen.join("\n");
    assert!(status.success(), "{status}\n{log}");
    assert!(
        log.lines().any(|line| line.contains("build_stopped") && line.contains("interrupted")),
        "the stop waited for the end of the build, which the interrupt stopped:\n{log}"
    );
    let left: Vec<_> = std::fs::read_dir(tmp.path()).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert!(left.is_empty(), "the data and the build directories are removed: {left:?}\n{log}");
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

/// The queued jobs of `/_test/jobs-list`.
fn queued(server: &TestServer) -> Vec<Value> {
    let answer = server.control("/_test/jobs-list", &json!({}));
    assert_eq!(answer["more"], false, "{answer}");
    answer["jobs"].as_array().unwrap_or_else(|| panic!("no jobs: {answer}")).clone()
}

fn server_now(server: &TestServer) -> i64 {
    server.control("/_test/clock", &json!({"advanceMs": 0}))["now"].as_i64().unwrap()
}

/// `jobs-idle` leaves a delayed job and a retry waiting; `jobs-drain` moves the clock to both and runs them.
#[test]
fn jobs_drain_runs_a_retry_and_a_delayed_job_within_the_bound() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let start = server_now(&server);
    assert_eq!(server.post("/api/notes/later/a1")["queued"], true);
    assert_eq!(server.post("/api/notes/flaky/b1")["queued"], true);
    assert_eq!(server.control("/_test/jobs-idle", &json!({})), json!({}));
    let jobs = queued(&server);
    let seen: Vec<Value> = jobs.iter().map(|job| json!([job["name"], job["package"], job["attempt"], job["key"]])).collect();
    assert_eq!(seen, [json!(["flaky", "notes", 2, "flaky:b1"]), json!(["mark", "notes", 1, null])]);
    assert!(jobs.iter().all(|job| job["id"].as_str().is_some_and(|id| !id.is_empty())), "{jobs:?}");
    assert!(jobs.iter().all(|job| job["nextRunAt"].as_i64().is_some_and(|at| at > start)), "{jobs:?}");

    let answer = server.control("/_test/jobs-drain", &json!({"withinMs": 120_000}));
    assert!(answer["rounds"].as_u64().is_some_and(|rounds| rounds >= 2), "{answer}");
    assert!(answer["now"].as_i64().is_some_and(|now| now >= start + 60_000), "{answer}");
    assert_eq!(server.get("/api/notes/mark/a1")["value"], "done");
    assert_eq!(server.get("/api/notes/mark/b1")["value"], "done");
    assert_eq!(queued(&server), Vec::<Value>::new());
}

/// A job past the bound stays queued, and the drain does not move the clock to it.
#[test]
fn jobs_drain_stops_at_the_bound() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    assert_eq!(server.post("/api/notes/later/a1")["queued"], true);
    let answer = server.control("/_test/jobs-drain", &json!({"withinMs": 1_000}));
    assert_eq!(answer["rounds"], 0, "{answer}");
    let jobs = queued(&server);
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    let due = jobs[0]["nextRunAt"].as_i64().unwrap();
    assert!(answer["now"].as_i64().is_some_and(|now| now < due), "{answer} {jobs:?}");
    assert_eq!(server.get("/api/notes/mark/a1")["value"], Value::Null);
}

/// A chain of jobs that never ends stops at the round limit; a bound that is no whole number of 0 to 30 days is refused.
#[test]
fn jobs_drain_refuses_a_bad_bound_and_a_chain_past_the_round_limit() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    for body in [r#"{"withinMs":-1}"#, r#"{"withinMs":2592000001}"#, r#"{"withinMs":1.5}"#, "{}"] {
        let (status, answer) = control_of(&server, "/_test/jobs-drain", body);
        assert_eq!((status, answer["error"]["code"].as_str()), (400, Some("bad_request")), "{body}: {answer}");
    }
    assert_eq!(server.post("/api/notes/again")["queued"], true);
    let (status, answer) = control_of(&server, "/_test/jobs-drain", r#"{"withinMs":2592000000}"#);
    assert_eq!((status, answer["error"]["code"].as_str()), (409, Some("drain_limit")), "{answer}");
}

/// The bound is fixed at the call: a chain that adds a job 1 s ahead at each run ends at it, not at the round limit.
#[test]
fn jobs_drain_keeps_the_bound_of_its_call() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    assert_eq!(server.post("/api/notes/again")["queued"], true);
    let (status, answer) = control_of(&server, "/_test/jobs-drain", r#"{"withinMs":5000}"#);
    assert_eq!(status, 200, "{answer}");
    assert!(answer["rounds"].as_u64().is_some_and(|rounds| (1..=5).contains(&rounds)), "{answer}");
    let names: Vec<Value> = queued(&server).into_iter().map(|job| job["name"].clone()).collect();
    assert_eq!(names, [json!("again")]);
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
        assert_eq!(settled.join().unwrap(), json!({"afterFailed": 0, "afterAttemptsFailed": 0}));
    });
    assert_eq!(server.get("/api/notes/mark/w1")["value"], "done", "the after hook ended before settled answered");
}

/// Ruling 18 of g88: `/_test/settled` answers the counts of the after runner. With two attempts, a hook that always
/// throws has one failed attempt at the first answer (its row waits for a retry, which does not hold `settled`), and a
/// failed run and two failed attempts after the clock moves past the retry. Mutation: the counts of the job runner →
/// zeros.
#[test]
fn settled_counts_a_failed_after_run_and_its_failed_attempts() {
    let tmp = ferrobase_testlog::private_tempdir();
    let harness = harness();
    let attempts = ("FERROBASE_SERVER_CODE_JOB_ATTEMPTS", "2");
    let server = start_test_server_with_env(&harness.app, &harness.web, tmp.path(), &[NO_CALL_LIMIT, attempts]);
    assert_eq!(server.post("/api/notes/write-failing/f1")["written"], true);
    assert_eq!(server.control("/_test/settled", &json!({})), json!({"afterFailed": 0, "afterAttemptsFailed": 1}));
    // Past the longest retry delay (`--job-retry-max-ms`, 1 h): the retry is due.
    server.control("/_test/clock", &json!({"advanceMs": 3_600_000}));
    assert_eq!(server.control("/_test/settled", &json!({})), json!({"afterFailed": 1, "afterAttemptsFailed": 2}));
}

/// Ruling 18 of g88, the twin: a server whose hooks all end well answers zeros. Mutation: the counts start at 1 → not
/// zeros.
#[test]
fn settled_counts_are_zero_when_no_hook_failed() {
    let tmp = ferrobase_testlog::private_tempdir();
    let harness = harness();
    let server = start_test_server_with_env(&harness.app, &harness.web, tmp.path(), &[NO_CALL_LIMIT]);
    assert_eq!(server.post("/api/notes/open/z1")["opened"], true);
    assert_eq!(server.post("/api/notes/write/z1")["written"], true);
    assert_eq!(server.control("/_test/settled", &json!({})), json!({"afterFailed": 0, "afterAttemptsFailed": 0}));
    assert_eq!(server.get("/api/notes/mark/z1")["value"], "done");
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

/// G105 (e): `test-server --always-reuse-runtimes` gives the pool the setting, and the start event of the settings of
/// server code has it. The twin: with no flag it is false.
#[test]
fn test_server_takes_always_reuse_runtimes() {
    let harness = harness();
    for (more, expected) in [(&[][..], false), (&["--always-reuse-runtimes"][..], true)] {
        let tmp = ferrobase_testlog::private_tempdir();
        let log = tmp.path().join("stderr.log");
        let stderr = Stdio::from(std::fs::File::create(&log).unwrap());
        let mut server = start_test_server_with(&harness.app, &harness.web, tmp.path(), &[("RUST_LOG", "info")], more, stderr);
        server.end_stdin();
        let text = std::fs::read_to_string(&log).unwrap();
        let line = text.lines().find(|line| line.contains("server_code_settings")).unwrap_or_else(|| panic!("no settings event: {text}"));
        assert!(line.contains(&format!("always_reuse_runtimes={expected}")), "{more:?}: {line}");
    }
}

/// The value of the field `name` of the event line `line` (`name=value`, a whole token).
fn field_of<'a>(line: &'a str, name: &str) -> &'a str {
    let prefix = format!("{name}=");
    line.split_whitespace().find_map(|token| token.strip_prefix(&prefix)).unwrap_or_else(|| panic!("no {name}: {line}"))
}

/// Owner ruling 2 and controller ruling 1 of g105: with no env, `test-server` takes the defaults of `serve`, 2 idle
/// runtimes on each shared thread and 2 `after` runs for each shared thread. The twin: the env values win, as in `serve`.
#[test]
fn test_server_takes_the_defaults_of_serve_for_idle_runtimes_and_after_runs() {
    let harness = harness();
    let given =
        [("RUST_LOG", "info"), ("FERROBASE_SERVER_CODE_SHARED_IDLE_RUNTIMES", "3"), ("FERROBASE_SERVER_CODE_AFTER_HOOK_CONCURRENCY", "5")];
    for (env, by_default) in [(&[("RUST_LOG", "info")][..], true), (&given[..], false)] {
        let tmp = ferrobase_testlog::private_tempdir();
        let log = tmp.path().join("stderr.log");
        let stderr = Stdio::from(std::fs::File::create(&log).unwrap());
        let mut server = start_test_server_with(&harness.app, &harness.web, tmp.path(), env, &[], stderr);
        server.end_stdin();
        let text = std::fs::read_to_string(&log).unwrap();
        let line = text.lines().find(|line| line.contains("server_code_settings")).unwrap_or_else(|| panic!("no settings event: {text}"));
        let threads: usize = field_of(line, "shared_threads").parse().unwrap();
        let (idle, after) = if by_default { ("2".to_string(), (2 * threads).to_string()) } else { ("3".to_string(), "5".to_string()) };
        assert_eq!(field_of(line, "shared_idle_runtimes"), idle, "{env:?}: {line}");
        assert_eq!(field_of(line, "after_hook_concurrency"), after, "{env:?}: {line}");
    }
}

/// T5 of the g105 fix wave: the field `idleRuntimes` of `GET /_test/live` is the count of idle runtimes that each shared
/// thread keeps in effect: the setting (2 by default, 3 when given), and with `--always-reuse-runtimes` every place of
/// a thread, whatever the setting.
#[test]
fn the_live_idle_runtimes_are_the_effective_count() {
    let harness = harness();
    let given = [("RUST_LOG", "info"), ("FERROBASE_SERVER_CODE_SHARED_IDLE_RUNTIMES", "3")];
    let plain = [("RUST_LOG", "info")];
    for (more, env, case) in
        [(&["--always-reuse-runtimes"][..], &given[..], "always"), (&[][..], &plain[..], "default"), (&[][..], &given[..], "given")]
    {
        let tmp = ferrobase_testlog::private_tempdir();
        let log = tmp.path().join("stderr.log");
        let stderr = Stdio::from(std::fs::File::create(&log).unwrap());
        let mut server = start_test_server_with(&harness.app, &harness.web, tmp.path(), env, more, stderr);
        let text = ureq::get(&format!("{}/_test/live", server.url)).call().unwrap().into_string().unwrap();
        server.end_stdin();
        let line = std::fs::read_to_string(&log).unwrap();
        let line = line.lines().find(|line| line.contains("server_code_settings")).unwrap_or_else(|| panic!("no settings event: {line}"));
        let bytes = |field: &str| field_of(line, field).parse::<usize>().unwrap() * 1024 * 1024;
        let places = ferrobase_js::places_in(bytes("shared_thread_memory_mb"), bytes("shared_call_memory_mb"));
        let expected = match case {
            "default" => 2,
            "given" => 3,
            _ => places,
        };
        let live: Value = serde_json::from_str(&text).unwrap_or_else(|error| panic!("{case}: {error}: {text}"));
        assert_eq!(live["idleRuntimes"], json!(expected), "{case}: {live}");
    }
}

/// Ruling 16 of g88: `test-server` reads the wall backstop of the call limit from its environment and from its flag
/// `--call-wall-limit-ms`, as `serve` does; with neither it is three times the call limit of the environment. The start
/// event of the settings of server code has the value. Mutation: the env name is not read → 3702 in the first case.
#[test]
fn the_env_sets_the_wall_limit_of_test_server() {
    /// The environment of a start: names and values.
    type Env<'a> = &'a [(&'a str, &'a str)];
    let harness = harness();
    let call = ("FERROBASE_SERVER_CODE_CALL_LIMIT_MS", "1234");
    let cases: [(Env, &[&str], &str); 3] = [
        (&[("RUST_LOG", "info"), call, ("FERROBASE_SERVER_CODE_CALL_WALL_LIMIT_MS", "45678")], &[], "45678"),
        (&[("RUST_LOG", "info"), call], &["--call-wall-limit-ms", "5678"], "5678"),
        (&[("RUST_LOG", "info"), call], &[], "3702"),
    ];
    for (env, more, expected) in cases {
        let tmp = ferrobase_testlog::private_tempdir();
        let log = tmp.path().join("stderr.log");
        let stderr = Stdio::from(std::fs::File::create(&log).unwrap());
        let mut server = start_test_server_with(&harness.app, &harness.web, tmp.path(), env, more, stderr);
        server.end_stdin();
        let text = std::fs::read_to_string(&log).unwrap();
        let line = text.lines().find(|line| line.contains("server_code_settings")).unwrap_or_else(|| panic!("no settings event: {text}"));
        assert!(line.contains(&format!("call_wall_limit_ms={expected}")), "{line}");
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
    // Lane git: a git spec is refused the same way.
    let git = ferrobase(&["package", "install", "github:acme/crm", "--app", app, "--data", data, "--json"]).output().unwrap();
    assert_eq!(git.status.code(), Some(1), "{}", String::from_utf8_lossy(&git.stderr));
    let answer: Value = serde_json::from_slice(&git.stdout).unwrap();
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

/// A path that no server has, under `/_test/` as the control routes.
const UNKNOWN_TEST_PATH: &str = "/_test/no-such-route-7f3a";

/// The status, the `Allow` header and the text of `method path` on `url`, with the headers that the control guard wants
/// (JSON, a loopback host and a control token) and a JSON body for a `POST`.
fn probe(url: &str, method: &str, path: &str) -> (u16, Option<String>, String) {
    let host = url.trim_start_matches("http://");
    let request = ureq::request(method, &format!("{url}{path}"))
        .set("Host", host)
        .set("Content-Type", "application/json")
        .set(CONTROL_HEADER, "fbc_probe");
    let answer = if method == "POST" { request.send_string("{}") } else { request.call() };
    let response = match answer {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("{method} {path}: no answer: {error}"),
    };
    let (status, allow) = (response.status(), response.header("Allow").map(str::to_string));
    (status, allow, response.into_string().unwrap_or_default())
}

/// X4, X9, X10 and item C of the Task 5 review: `serve` has none of the control routes of test-server (product build:
/// `control_paths` and `RESET_PATH`). The routes of the feature `test-support` (`/_test/convert*`, `/_test/log/*`,
/// `/_test/live`) are not control routes and are left out: this test binary has that feature, a product build does not.
/// For each control route, a `GET` and a `POST` with the headers of a control call get what a path that does not exist
/// gets (the page of the app for a `GET`, 405 and `Allow: GET, HEAD` for a `POST`), never 401 or 403, and no answer has
/// the error code `forbidden` of the control guard.
#[test]
fn the_control_paths_are_not_on_serve() {
    let harness = harness();
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app_with(&harness.app, data.path(), &["--prebuilt", harness.web.to_str().unwrap()]);
    let unknown_get = probe(&server.url, "GET", UNKNOWN_TEST_PATH);
    let unknown_post = probe(&server.url, "POST", UNKNOWN_TEST_PATH);
    // The static-file fallback of `serve` answers a `GET` of a path that is no file with the page of the app (200, the SPA
    // fallback), and a `POST` with 405 and its `Allow`.
    assert!(unknown_get.0 == 200 && unknown_get.2.contains("<!DOCTYPE html>"), "{unknown_get:?}");
    assert_eq!((unknown_post.0, unknown_post.1.as_deref()), (405, Some("GET, HEAD")), "{unknown_post:?}");
    for path in control_paths().into_iter().chain([RESET_PATH]) {
        for (method, unknown) in [("GET", &unknown_get), ("POST", &unknown_post)] {
            let answer = probe(&server.url, method, path);
            assert_eq!((answer.0, &answer.1), (unknown.0, &unknown.1), "{method} {path}: {answer:?}");
            assert!(!matches!(answer.0, 401 | 403), "{method} {path}: {answer:?}");
            assert!(!answer.2.contains("forbidden"), "{method} {path}: {answer:?}");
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
/// a range starts the server, and the instance of a reset still reads `X-Forwarded-For` of that proxy (a reset opens with
/// the settings of the first start).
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
    let forwarded = |server: &TestServer| {
        let response = ureq::get(&format!("{}/api/notes/client", server.url)).set("X-Forwarded-For", "203.0.113.9").call();
        json_of(response.unwrap_or_else(|error| panic!("/api/notes/client: {error}")))
    };
    let client = json!({"address": "203.0.113.9", "network": "203.0.113.9/32"});
    assert_eq!(forwarded(&server), client);
    assert_eq!(reset_of(&server).0, 200);
    assert_eq!(forwarded(&server), client, "the instance of the reset keeps the trusted proxy");
    assert!(server.end_stdin().success());
}

/// A control target of the router tests: it counts the calls of `/_test/record`, so that a test sees that a refused request
/// did not run.
#[derive(Default)]
struct Stub {
    /// The after runner is gone, as at the stop of the server.
    after_gone: bool,
    records: std::sync::atomic::AtomicUsize,
    /// Set when a wait of `mails_settled` ran to its end: from then on `mails` gives one mail, as a queue that drained.
    settled_mails: Arc<std::sync::atomic::AtomicBool>,
    /// The time of `now_ms`, the clock of the claim codes; a test moves it.
    now: std::sync::atomic::AtomicI64,
    /// `jobs_idle` is refused, as after a refused end of a run.
    unended: bool,
}

impl Control for Stub {
    fn settled(&self) -> Pin<Box<dyn Future<Output = Option<Settled>> + Send>> {
        let gone = self.after_gone;
        Box::pin(async move { (!gone).then_some(Settled { after_failed: 1, after_attempts_failed: 2 }) })
    }

    fn jobs_idle(&self) -> Pin<Box<dyn Future<Output = Result<(), UserRefusal>> + Send>> {
        let answer = if self.unended {
            let status = axum::http::StatusCode::INTERNAL_SERVER_ERROR;
            Err(UserRefusal { status, code: "job_end_failed".to_string(), message: "an end was not stored".to_string() })
        } else {
            Ok(())
        };
        Box::pin(async { answer })
    }

    fn jobs_drain(&self, _within_ms: i64) -> Pin<Box<dyn Future<Output = Result<Drained, UserRefusal>> + Send>> {
        Box::pin(async { Ok(Drained { now: 1_000, rounds: 0 }) })
    }

    fn jobs_list(&self) -> Pin<Box<dyn Future<Output = Result<Value, UserRefusal>> + Send>> {
        Box::pin(async { Ok(json!({"jobs": [], "more": false})) })
    }

    fn advance(&self, by_ms: i64) -> Option<i64> {
        (by_ms != i64::MAX).then(|| 1_000 + by_ms)
    }

    fn cron_run(&self, _package: String, _name: String) -> Pin<Box<dyn Future<Output = Result<(), UserRefusal>> + Send>> {
        Box::pin(async { Ok(()) })
    }

    fn now_ms(&self) -> i64 {
        self.now.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn user(&self, _role: String, _superuser: bool) -> Pin<Box<dyn Future<Output = Result<NewUser, UserRefusal>> + Send>> {
        Box::pin(async { Ok(NewUser { id: "u1".to_string(), token: "t1".to_string() }) })
    }

    fn session(&self, _email: String) -> Pin<Box<dyn Future<Output = Result<NewUser, UserRefusal>> + Send>> {
        Box::pin(async { Ok(NewUser { id: "u1".to_string(), token: "t1".to_string() }) })
    }

    fn browser_session(&self, _email: String) -> Pin<Box<dyn Future<Output = Result<BrowserSession, UserRefusal>> + Send>> {
        let user = NewUser { id: "u1".to_string(), token: "t1".to_string() };
        Box::pin(async { Ok(BrowserSession { user, set_cookie: axum::http::HeaderValue::from_static("c=1") }) })
    }

    fn mails(&self) -> Vec<Value> {
        if self.settled_mails.load(std::sync::atomic::Ordering::SeqCst) {
            vec![json!({"to": "a@example.test", "kind": "invite"})]
        } else {
            Vec::new()
        }
    }

    fn dropped_mails(&self) -> Vec<Value> {
        Vec::new()
    }

    fn dropped_count(&self) -> u64 {
        0
    }

    fn mails_settled(&self) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let settled = self.settled_mails.clone();
        Box::pin(async move { settled.store(true, std::sync::atomic::Ordering::SeqCst) })
    }

    fn pushes(&self) -> Vec<Value> {
        Vec::new()
    }

    fn open_sockets(&self) -> usize {
        0
    }

    fn record(&self, _request: RecordRequest) -> Pin<Box<dyn Future<Output = Result<Value, UserRefusal>> + Send>> {
        self.records.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { Ok(json!({})) })
    }
}

#[tokio::test]
async fn jobs_idle_answers_job_end_failed_after_a_refused_end() {
    let token = ControlToken::generate().unwrap();
    let router = control_router(Arc::new(Stub { unended: true, ..Stub::default() }), GUARD_PORT, token.clone());
    let (status, body) = through(&router, "127.0.0.1:1", "/_test/jobs-idle", "{}", &right_headers(token.text())).await;
    assert_eq!(status, 500, "{body}");
    assert!(body.contains("\"code\":\"job_end_failed\""), "{body}");
}

/// The real instance behind the route: a test build of the server refuses each end of a job run.
#[test]
fn a_refused_end_fails_jobs_idle_of_a_test_server() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server_with_env(&harness().app, &harness().web, tmp.path(), &[("FERROBASE_TEST_REFUSE_JOB_ENDS", "1")]);
    assert_eq!(server.post("/api/notes/later/j1")["queued"], true);
    server.control("/_test/clock", &json!({"advanceMs": 60_000}));
    let (status, body) = control_of(&server, "/_test/jobs-idle", "{}");
    assert_eq!((status, body["error"]["code"].as_str()), (500, Some("job_end_failed")), "{body}");
    assert!(body["error"]["message"].as_str().is_some_and(|message| message.contains("notes/mark")), "{body}");
}

/// Each route of `control_router` with a body that it takes. `RESET_PATH` is on the outer router of test-server.
/// `CLAIM_PATH` is not here: it has its own guard (no control token), which the guard test checks after these.
const CONTROL_ROUTES: [(&str, &str); 14] = [
    ("/_test/cron-run", "{\"package\":\"notes\",\"name\":\"nightly\"}"),
    ("/_test/settled", "{}"),
    ("/_test/jobs-idle", "{}"),
    ("/_test/jobs-drain", "{\"withinMs\":5}"),
    ("/_test/jobs-list", "{}"),
    ("/_test/clock", "{\"advanceMs\":5}"),
    ("/_test/user", "{\"role\":\"member\"}"),
    ("/_test/session", "{\"email\":\"ann@example.test\"}"),
    ("/_test/session", "{\"email\":\"ann@example.test\",\"cookie\":true}"),
    ("/_test/session", "{\"email\":\"ann@example.test\",\"cookie\":true,\"claim\":true}"),
    ("/_test/mail", "{}"),
    ("/_test/push", "{}"),
    ("/_test/stats", "{}"),
    ("/_test/record", "{\"op\":\"get\",\"collection\":\"kinds/cards\",\"id\":\"x\"}"),
];

/// The port that the routers of the guard test take as their own.
const GUARD_PORT: u16 = 4321;

/// The headers of a request: each name and its value.
type Headers = Vec<(&'static str, String)>;

/// The headers of a request of the guard test that each check passes, with the control token `token`.
fn right_headers(token: &str) -> Headers {
    vec![("Host", format!("127.0.0.1:{GUARD_PORT}")), ("Content-Type", "application/json".to_string()), (CONTROL_HEADER, token.to_string())]
}

/// `POST path` with `body` and `headers` through `router` in this process (tower `oneshot`, no socket), from the peer
/// `peer` (`ConnectInfo`): the status and the text of the answer.
async fn through(router: &axum::Router, peer: &str, path: &str, body: &str, headers: &Headers) -> (u16, String) {
    use tower::ServiceExt as _;
    let peer: SocketAddr = peer.parse().unwrap();
    let mut request = axum::http::Request::builder().method("POST").uri(path);
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    let request = request.body(axum::body::Body::from(body.to_string())).unwrap();
    let response = router.clone().layer(MockConnectInfo(peer)).oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// X5b, and the guard test of the Task 5 review (items A and B): each control route of test-server (product build; the
/// unguarded routes of the feature `test-support`, `/_test/convert*`, `/_test/log/*` and `/_test/live`, are left out), through the real
/// routers in this process (the control router and the outer router with `/_test/reset`), refuses with 403 `forbidden` a
/// peer that is not loopback, a wrong host, two hosts, a type that is not JSON, no control token and a wrong one, and
/// `/_test/record` does not run then. The twin: with each check right no path answers 403, and the record runs. The set
/// of paths is the set of the routers (`control_paths`), so a new route that `CONTROL_ROUTES` does not list fails here.
#[tokio::test]
async fn each_control_path_refuses_a_request_that_fails_a_guard_check() {
    let given: std::collections::BTreeSet<&str> = CONTROL_ROUTES.iter().map(|(path, _)| *path).chain([CLAIM_PATH]).collect();
    let real: std::collections::BTreeSet<&str> = control_paths().into_iter().collect();
    assert_eq!(given, real, "CONTROL_ROUTES and CLAIM_PATH name each route of the control router");
    assert!(!real.contains(RESET_PATH), "the reset route is on the outer router only");

    let token = ControlToken::generate().unwrap();
    let stub = Arc::new(Stub::default());
    let control = control_router(stub.clone(), GUARD_PORT, token.clone());
    let outer = Slot::empty_outer_for_tests(GUARD_PORT, token.clone());
    let targets: Vec<(&axum::Router, &str, &str)> =
        CONTROL_ROUTES.iter().map(|(path, body)| (&control, *path, *body)).chain([(&outer, RESET_PATH, "{}")]).collect();
    let right = right_headers(token.text());
    let with = |name: &str, value: Option<&str>| -> Headers {
        let mut headers: Headers = right.iter().filter(|(given, _)| *given != name).cloned().collect();
        if let Some(value) = value {
            let name = right.iter().find(|(given, _)| *given == name).map(|(given, _)| *given).unwrap();
            headers.push((name, value.to_string()));
        }
        headers
    };
    let mut two_hosts = right.clone();
    two_hosts.push(("Host", format!("localhost:{GUARD_PORT}")));
    let other_token = ControlToken::generate().unwrap();
    let refused: Vec<(&str, &str, Headers)> = vec![
        ("a peer that is not loopback", "203.0.113.7:4000", right.clone()),
        ("a wrong host", "127.0.0.1:4000", with("Host", Some("evil.example:4321"))),
        ("two hosts", "127.0.0.1:4000", two_hosts),
        ("a type that is not JSON", "127.0.0.1:4000", with("Content-Type", Some("text/plain"))),
        ("no control token", "127.0.0.1:4000", with(CONTROL_HEADER, None)),
        ("a wrong control token", "127.0.0.1:4000", with(CONTROL_HEADER, Some(other_token.text()))),
    ];
    for (router, path, body) in &targets {
        for (case, peer, headers) in &refused {
            let (status, text) = through(router, peer, path, body, headers).await;
            assert_eq!(status, 403, "{path} with {case}: {text}");
            assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["error"]["code"], "forbidden", "{path} with {case}: {text}");
        }
    }
    assert_eq!(stub.records.load(std::sync::atomic::Ordering::SeqCst), 0, "/_test/record did not run for a refused request");
    for (router, path, body) in &targets {
        let (status, text) = through(router, "127.0.0.1:4000", path, body, &right).await;
        assert_ne!(status, 403, "{path} with each check right: {text}");
        let (status, text) = through(router, "[::1]:4000", path, body, &with("Host", Some("localhost:4321"))).await;
        assert_ne!(status, 403, "{path} by the name localhost from ::1: {text}");
    }
    assert_eq!(stub.records.load(std::sync::atomic::Ordering::SeqCst), 2, "the record ran for each request that passed");

    // CLAIM_PATH, with its own rule: each check but the control token. A refused request does not use the code: after
    // the refusals the code still works, one time, also with no control token.
    let code = claim_code(&control, &right).await;
    let claim_body = json!({"code": code}).to_string();
    for (case, peer, headers) in refused.iter().filter(|(case, _, _)| !case.contains("control token")) {
        let (status, text) = through(&control, peer, CLAIM_PATH, &claim_body, headers).await;
        assert_eq!(status, 403, "{CLAIM_PATH} with {case}: {text}");
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["error"]["code"], "forbidden", "{CLAIM_PATH} with {case}: {text}");
    }
    let (status, text) = through(&control, "127.0.0.1:4000", CLAIM_PATH, &claim_body, &with(CONTROL_HEADER, None)).await;
    assert_eq!(status, 200, "{CLAIM_PATH} with each check right and no control token: {text}");
    let (status, text) = through(&outer, "127.0.0.1:4000", RESET_PATH, "{}", &right).await;
    assert_eq!((status, serde_json::from_str::<Value>(&text).unwrap()["error"]["code"].clone()), (503, json!("server_stopped")));

    let (_, text) = through(&control, "127.0.0.1:4000", "/_test/clock", "{\"advanceMs\":5}", &right).await;
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), json!({"now": 1_005}));
    // The counts of `settled` are the names of ruling 18 of g88.
    let (_, text) = through(&control, "127.0.0.1:4000", "/_test/settled", "{}", &right).await;
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), json!({"afterFailed": 1, "afterAttemptsFailed": 2}));
    let (status, _) = through(&control, "127.0.0.1:4000", "/_test/clock", "{\"advanceMs\":-1}", &right).await;
    assert_eq!(status, 400, "a negative advance is refused");
    let overflow = format!("{{\"advanceMs\":{}}}", i64::MAX);
    let (status, text) = through(&control, "127.0.0.1:4000", "/_test/clock", &overflow, &right).await;
    assert_eq!(status, 400, "an advance that overflows the clock is refused: {text}");
}

/// The control routes parse their body through ferrobase_json: a token key of serde_json (here in a field of the data of
/// `/_test/record`, where serde_json would parse the text of its value again as JSON) is 400 `bad_request` and the record
/// does not run. The twin: a key that only looks like the token (a space at its end) runs. The routes that read a body as
/// axum's `Json` did keep its answers: 422 for a body of a wrong shape (a token key too), 400 for text that is not JSON.
#[tokio::test]
async fn a_control_body_with_a_token_key_is_refused() {
    let token = ControlToken::generate().unwrap();
    let stub = Arc::new(Stub::default());
    let control = control_router(stub.clone(), GUARD_PORT, token.clone());
    let right = right_headers(token.text());
    let peer = "127.0.0.1:4000";
    let records = || stub.records.load(std::sync::atomic::Ordering::SeqCst);
    let record = |key: &str| format!(r#"{{"op":"create","collection":"kinds/cards","data":{{"title":{{"{key}":"\"x\""}}}}}}"#);

    let (status, text) = through(&control, peer, "/_test/record", &record("$serde_json::private::RawValue"), &right).await;
    let code = serde_json::from_str::<Value>(&text).map_or_default(|answer| answer["error"]["code"].clone());
    assert_eq!((status, code, records()), (400, json!("bad_request"), 0), "a token key: {text}");
    let (status, text) = through(&control, peer, "/_test/record", &record("$serde_json::private::RawValue "), &right).await;
    assert_eq!((status, records()), (200, 1), "a key that only looks like the token: {text}");

    let token_key = r#"{"advanceMs":5,"$serde_json::private::Number":"1"}"#;
    for (body, want) in [(token_key, 422), (r#"{"advanceMs":"5"}"#, 422), ("{", 400), (r#"{"advanceMs":5} x"#, 400)] {
        let (status, text) = through(&control, peer, "/_test/clock", body, &right).await;
        assert_eq!(status, want, "/_test/clock {body}: {text}");
    }
    let (status, text) = through(&control, peer, "/_test/user", r#"{"role":5}"#, &right).await;
    assert_eq!(status, 422, "/_test/user: {text}");
    let (status, text) = through(&control, peer, "/_test/session", r#"{"email":"#, &right).await;
    assert_eq!(status, 400, "/_test/session: {text}");
}

/// Review minor 3 of Task 3: when the after runner is gone, `/_test/settled` answers an error, not counts of zero (which
/// would say that no hook failed). Mutation: zero counts for a gone runner → status 200.
#[tokio::test]
async fn settled_answers_an_error_when_the_after_runner_is_gone() {
    let token = ControlToken::generate().unwrap();
    let control = control_router(Arc::new(Stub { after_gone: true, ..Stub::default() }), GUARD_PORT, token.clone());
    let (status, text) = through(&control, "127.0.0.1:4000", "/_test/settled", "{}", &right_headers(token.text())).await;
    assert_eq!(status, 503, "{text}");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["error"]["code"], "server_stopping");
}

/// A claim code of `control`: `/_test/session` with `cookie` and `claim`, with the headers `right`.
async fn claim_code(control: &axum::Router, right: &Headers) -> String {
    let body = "{\"email\":\"ann@example.test\",\"cookie\":true,\"claim\":true}";
    let (status, text) = through(control, "127.0.0.1:4000", "/_test/session", body, right).await;
    assert_eq!(status, 200, "{text}");
    let answer: Value = serde_json::from_str(&text).unwrap();
    let want: std::collections::BTreeSet<String> = ["claim", "id", "token"].into_iter().map(String::from).collect();
    assert_eq!(keys_of(&answer), want, "{answer}");
    answer["claim"].as_str().unwrap_or_else(|| panic!("no claim: {answer}")).to_string()
}

/// `POST CLAIM_PATH {"code"}` through `control` from a loopback peer with no control token: the status and the
/// `Set-Cookie` of the answer.
async fn claim_with(control: &axum::Router, code: &str) -> (u16, Option<String>) {
    use tower::ServiceExt as _;
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(CLAIM_PATH)
        .header("Host", format!("127.0.0.1:{GUARD_PORT}"))
        .header("Content-Type", "application/json")
        .body(axum::body::Body::from(json!({"code": code}).to_string()))
        .unwrap();
    let peer: SocketAddr = "127.0.0.1:4000".parse().unwrap();
    let response = control.clone().layer(MockConnectInfo(peer)).oneshot(request).await.unwrap();
    let cookie = response.headers().get("set-cookie").map(|value| value.to_str().unwrap().to_string());
    (response.status().as_u16(), cookie)
}

/// Task 6 fix round 1: a claim code of `/_test/session` (`cookie` and `claim`) gives the cookie of its session one time,
/// with no control token; a second use, an unknown code and a code past its life (the clock of the instance) get 403. The
/// answer of the session call has the code and no `Set-Cookie`; `claim` with no `cookie` is 400.
#[tokio::test]
async fn a_claim_code_gives_the_cookie_once_within_its_life() {
    let token = ControlToken::generate().unwrap();
    let stub = Arc::new(Stub::default());
    let control = control_router(stub.clone(), GUARD_PORT, token.clone());
    let right = right_headers(token.text());

    let code = claim_code(&control, &right).await;
    assert!(code.starts_with("fbcl_") && code.len() >= 5 + 43, "32 random bytes: {code}");
    assert_eq!(claim_with(&control, &code).await, (200, Some("c=1".to_string())), "the first use gives the cookie");
    assert_eq!(claim_with(&control, &code).await, (403, None), "a second use is refused");
    assert_eq!(claim_with(&control, "fbcl_unknown").await, (403, None), "an unknown code is refused");

    let code = claim_code(&control, &right).await;
    stub.now.store(CLAIM_LIFE_MS - 1, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(claim_with(&control, &code).await.0, 200, "a code just before its end works");
    let code = claim_code(&control, &right).await;
    let made = stub.now.load(std::sync::atomic::Ordering::SeqCst);
    stub.now.store(made + CLAIM_LIFE_MS, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(claim_with(&control, &code).await, (403, None), "a code past its life is refused");

    let (status, text) =
        through(&control, "127.0.0.1:4000", "/_test/session", "{\"email\":\"a@example.test\",\"claim\":true}", &right).await;
    assert_eq!(status, 400, "claim with no cookie: {text}");
}

/// The claim codes of one instance are bounded (Task 7, carried from the Task 6 re-review): 1,000 codes that are not used
/// and not ended are kept, and the next claim is refused with 503 `too_many_claims`. Once the clock of the instance is past
/// the life of those codes, the next claim prunes them and succeeds.
#[tokio::test]
async fn the_claim_codes_are_bounded_and_the_ended_codes_are_pruned() {
    const BOUND: usize = 1_000;
    let token = ControlToken::generate().unwrap();
    let stub = Arc::new(Stub::default());
    let control = control_router(stub.clone(), GUARD_PORT, token.clone());
    let right = right_headers(token.text());
    for _ in 0..BOUND {
        claim_code(&control, &right).await;
    }
    let body = "{\"email\":\"ann@example.test\",\"cookie\":true,\"claim\":true}";
    let (status, text) = through(&control, "127.0.0.1:4000", "/_test/session", body, &right).await;
    let answer: Value = serde_json::from_str(&text).unwrap_or(Value::String(text.clone()));
    assert_eq!((status, answer["error"]["code"].as_str()), (503, Some("too_many_claims")), "the claim past the bound: {text}");

    stub.now.store(CLAIM_LIFE_MS, std::sync::atomic::Ordering::SeqCst);
    let code = claim_code(&control, &right).await;
    assert_eq!(claim_with(&control, &code).await.0, 200, "the claim after the pruning works");
}

/// Item G of the Task 5 review: `/_test/mail` with `settle: true` reads the mails only after the wait of `mails_settled`
/// ended (the stub gives a mail only then, as a queue that drained); with no `settle` it reads at once. A route that did not
/// await the wait would give no mail here.
#[tokio::test]
async fn the_mail_route_reads_after_the_settle_when_asked() {
    let token = ControlToken::generate().unwrap();
    let control = control_router(Arc::new(Stub::default()), GUARD_PORT, token.clone());
    let right = right_headers(token.text());
    let (status, text) = through(&control, "127.0.0.1:4000", "/_test/mail", "{}", &right).await;
    assert_eq!(
        (status, serde_json::from_str::<Value>(&text).unwrap()),
        (200, json!({"mails": [], "dropped": []})),
        "no settle: read at once"
    );
    let (status, text) = through(&control, "127.0.0.1:4000", "/_test/mail", "{\"settle\":true}", &right).await;
    let wanted = json!({"mails": [{"to": "a@example.test", "kind": "invite"}], "dropped": []});
    assert_eq!((status, serde_json::from_str::<Value>(&text).unwrap()), (200, wanted), "settle: read after the wait");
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
    answer_of(server.control_post("/_test/user").send_string(body))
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

/// G142(d): over a real socket, a HEAD of a file has the `Content-Length` of its GET.
#[test]
fn a_head_of_a_file_has_the_length_of_its_get() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let (_, member) = post_user(&server, "{\"role\":\"member\"}");
    let bearer = format!("Bearer {}", member["token"].as_str().unwrap());
    let (status, uploaded) =
        answer_of(ureq::post(&format!("{}/api/files", server.url)).set("Authorization", &bearer).send_bytes(b"0123456789"));
    assert_eq!(status, 200, "{uploaded}");
    let id = uploaded["id"].as_str().unwrap();
    for path in [format!("/api/files/{id}"), format!("/api/ferrobase/v1/files/{id}")] {
        let url = format!("{}{path}", server.url);
        let head = ureq::head(&url).set("Authorization", &bearer).call().unwrap();
        let get = ureq::get(&url).set("Authorization", &bearer).call().unwrap();
        assert_eq!((head.header("content-length"), get.header("content-length")), (Some("10"), Some("10")), "{path}");
    }
}

/// The status and the `Content-Length` of a request of `method`, with the header `Authorization: <bearer>` when
/// `bearer` is not empty.
fn length_of(method: &str, url: &str, bearer: &str) -> (u16, Option<String>) {
    let request = ureq::request(method, url);
    let request = if bearer.is_empty() { request } else { request.set("Authorization", bearer) };
    let response = match request.call() {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("no answer: {error}"),
    };
    (response.status(), response.header("content-length").map(str::to_string))
}

/// A HEAD that is refused has the `Content-Length` of its GET: the length of the JSON error.
#[test]
fn a_refused_head_of_a_file_has_the_length_of_its_get() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let (_, member) = post_user(&server, "{\"role\":\"member\"}");
    let good = format!("Bearer {}", member["token"].as_str().unwrap());
    let id = ferrobase_sync::test_support::test_id("none");
    let cases = [
        (format!("/api/files/{id}"), good.as_str(), 404),
        (format!("/api/files/{id}"), "Bearer not-a-token", 401),
        (format!("/api/ferrobase/v1/files/{id}"), good.as_str(), 404),
        (format!("/api/ferrobase/v1/files/{id}"), "Bearer not-a-token", 401),
        (format!("/api/files/{id}/thumb/64x64"), good.as_str(), 404),
        (format!("/api/files/{id}/thumb/64x64"), "Bearer not-a-token", 401),
    ];
    for (path, bearer, status) in cases {
        let url = format!("{}{path}", server.url);
        let get = length_of("GET", &url, bearer);
        assert_eq!(get.0, status, "{path}");
        // The request id of a v1 error body differs in its value, not in its length.
        assert_eq!(length_of("HEAD", &url, bearer), get, "{path} {bearer}");
    }
}

/// Routes whose HEAD answer has no body: the server does not know the length of the GET.
const HEAD_CODE: &str = "\
routes.get('/nobody', async (request) => new Response(request.method === 'HEAD' ? null : 'hello'), { public: true })
routes.get('/drip', async () => new Response(new ReadableStream({ start(c) { c.enqueue(new TextEncoder().encode('hi')); c.close() } })), { public: true })
";

/// A HEAD whose route gives no body (or a stream) states no `Content-Length`: not the 0 of the empty body. Over a real
/// socket, in `test-server` and in `serve`, which both pass the answer through an outer router.
#[test]
fn a_head_of_a_route_with_no_body_states_no_length() {
    let harness = harness_with(HEAD_CODE);
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server_on(&harness.app, &harness.web, tmp.path());
    let data = ferrobase_testlog::private_tempdir();
    let serve = start_app_with(&harness.app, data.path(), &[]);
    let got: Vec<_> = [&server.url, &serve.url]
        .iter()
        .flat_map(|base| ["/api/notes/nobody", "/api/notes/drip"].map(|path| format!("{base}{path}")))
        .map(|url| (length_of("HEAD", &url, ""), url))
        .collect();
    assert!(got.iter().all(|(answer, _)| *answer == (200, None)), "{got:#?}");
}

/// `/_test/mail` gives a mail of server code with the fields of its capture line, in camelCase: the bcc only under
/// `recipients.bcc`, the headers (`Auto-Submitted`, the origin, the app header), the name of the From, and the SHA-256 of
/// each attachment (never its content).
#[test]
fn the_mail_route_gives_the_captured_mails() {
    use sha2::Digest as _;
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let sent = server.post("/api/notes/mail");
    assert_eq!(sent["recipients"], 3, "{sent}");
    let captured = server.control("/_test/mail", &json!({}));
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
    assert_eq!(mail["fromName"], "Harness", "{mail}");
    assert!(mail.get("from_name").is_none(), "{mail}");
    let sha: String = sha2::Sha256::digest(b"hi").iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(mail["attachments"], json!([{"name": "a.txt", "type": "text/plain", "bytes": 2, "sha256": sha}]), "{mail}");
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
    answer_of(server.control_post("/_test/session").send_string(&json!({ "email": email }).to_string()))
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

/// Ruling 26 of plan test-e2e: a test server computes the hash of its executable (a part of the snapshot key) one time,
/// not at each reset: the start and three resets log `binary_id_computed` one time, and each reset restores the same key.
#[test]
fn the_hash_of_the_executable_is_computed_one_time_for_each_test_server() {
    let (app, tmp, logs) = (fixture_app(), ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let log = logs.path().join("one.log");
    let mut server = start_seeded(app.path(), tmp.path(), &[], &log);
    let key = server.ready["seed"]["key"].clone();
    assert!(key.is_string(), "{}", server.ready);
    for _ in 0..3 {
        let (status, answer) = reset_of(&server);
        assert_eq!(status, 200, "{answer}");
        assert_eq!(answer["seed"]["key"], key, "{answer}");
    }
    assert!(server.end_stdin().success());
    let text = read_log(&log);
    assert_eq!(text.lines().filter(|line| line.contains("binary_id_computed")).count(), 1, "{text}");
}

/// The `day`, the `startMs` and the `utcOffsetMinutes` of the `seed` of a ready line (its `env` and `key` are tested
/// apart).
fn day_of(ready: &Value) -> Value {
    let seed = &ready["seed"];
    json!({ "day": seed["day"], "startMs": seed["startMs"], "utcOffsetMinutes": seed["utcOffsetMinutes"] })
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
    assert_eq!(day_of(&day.ready), want, "{}", day.ready);
    day.end_stdin();
    let mut fixed = start_seeded(app.path(), tmp.path(), &[], &logs.path().join("fixed.log"));
    let want = json!({ "day": "2026-01-01", "startMs": 1_767_225_600_000_i64, "utcOffsetMinutes": 0 });
    assert_eq!(day_of(&fixed.ready), want, "{}", fixed.ready);
    fixed.end_stdin();
}

/// T5b: the other inputs of `seed.clock` of `test-server` (it has no configuration file and no `.env`, as its data directory
/// is new): `ferrobase.seed.clock` of the app's `package.json`, and `--set` (ruling 6), which wins over it. `--set` also
/// gives `seed.utcOffsetMinutes`.
#[test]
fn the_package_json_gives_the_day_of_the_seed() {
    let (app, tmp, logs) = (fixture_app(), ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    common::seed::set_package_clock(app.path(), common::seed::CLOCK_DAY);
    let mut server = start_seeded(app.path(), tmp.path(), &[], &logs.path().join("package.log"));
    let want = json!({ "day": common::seed::CLOCK_DAY, "startMs": common::seed::CLOCK_DAY_NOON_MS, "utcOffsetMinutes": 0 });
    assert_eq!(day_of(&server.ready), want, "{}", server.ready);
    server.end_stdin();
    let mut set = start_seeded(app.path(), tmp.path(), &["--set", "seed.clock=2026-04-01"], &logs.path().join("set.log"));
    assert_eq!(set.ready["seed"]["day"], "2026-04-01", "{}", set.ready);
    set.end_stdin();
    let flags = ["--set", "seed.utcOffsetMinutes=120"];
    let mut offset = start_seeded(app.path(), tmp.path(), &flags, &logs.path().join("offset.log"));
    assert_eq!(offset.ready["seed"]["utcOffsetMinutes"], 120, "--set gives the offset: {}", offset.ready);
    assert_eq!(offset.ready["seed"]["day"], common::seed::CLOCK_DAY, "the day stays the one of package.json: {}", offset.ready);
    offset.end_stdin();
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

/// The port of the URL of a test server.
fn port_of(server: &TestServer) -> u16 {
    server.url.rsplit_once(':').and_then(|(_, port)| port.parse().ok()).unwrap_or_else(|| panic!("no port in {}", server.url))
}

/// `POST /_test/reset` with the body `{}`: the status and the answer.
fn reset_of(server: &TestServer) -> (u16, Value) {
    answer_of(server.control_post(RESET_PATH).send_string("{}"))
}

/// The entries of `tmp`: with `--prebuilt`, the data directory of the test server that `TMPDIR` names.
fn entries_of(tmp: &Path) -> std::collections::BTreeSet<PathBuf> {
    std::fs::read_dir(tmp).unwrap().map(|entry| entry.unwrap().path()).collect()
}

/// The one data directory of a test server in `tmp`.
fn data_of(tmp: &Path) -> PathBuf {
    let entries = entries_of(tmp);
    let mut each = entries.iter();
    match (each.next(), each.next()) {
        (Some(data), None) => data.clone(),
        _ => panic!("one data directory: {entries:?}"),
    }
}

/// The time of the clock of the server, in ms.
fn now_of(server: &TestServer) -> i64 {
    server.control("/_test/clock", &json!({"advanceMs": 0}))["now"].as_i64().unwrap()
}

/// A runtime for the sync sockets of a test.
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
}

/// The titles of the rows of `demo/notes` that a socket with `token` reads, in the order of their ids.
async fn socket_titles(port: u16, token: &str) -> Value {
    let (mut client, _) = ferrobase_sync::test_support::Client::connect_with_token(port, token).await;
    client.send(json!({"t": "sub", "id": "s1", "collection": "demo/notes", "where": null})).await;
    let rows = loop {
        let message = client.next().await;
        if message["t"] == "snapshot" && message["sub"] == "s1" {
            break message["rows"].as_array().cloned().unwrap_or_default();
        }
    };
    let mut pairs: Vec<(String, Value)> = rows.iter().map(|row| (row["id"].as_str().unwrap().to_string(), row["title"].clone())).collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    Value::from(pairs.into_iter().map(|(_, title)| title).collect::<Vec<_>>())
}

/// The access token of a new session of the user `email`.
fn token_of(server: &TestServer, email: &str) -> String {
    let (status, session) = session_of(server, email);
    assert_eq!(status, 200, "{session}");
    session["token"].as_str().unwrap().to_string()
}

/// Ruling 7 of plan test-e2e: a seeded test server starts with its clock at the start of the seed clock (`seed.clock`
/// `fixed`: `SEED_EPOCH_MS`), so that the clock agrees with the rows of the snapshot. A test server with no seed keeps the
/// real time.
#[test]
fn the_clock_of_a_seeded_test_server_starts_at_the_seed_start() {
    use ferrobase_data::seed::SEED_EPOCH_MS;
    let (app, tmp, logs) = (fixture_app(), ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let mut seeded = start_seeded(app.path(), tmp.path(), &[], &logs.path().join("one.log"));
    let now = now_of(&seeded);
    assert!((SEED_EPOCH_MS..SEED_EPOCH_MS + 60_000).contains(&now), "the clock starts at {now}, not at the seed start {SEED_EPOCH_MS}");
    seeded.end_stdin();

    let real = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis();
    let tmp = ferrobase_testlog::private_tempdir();
    let unseeded = start_test_server(tmp.path());
    let now = now_of(&unseeded);
    assert!(i128::from(now) >= i128::try_from(real).unwrap(), "with no seed the clock is the real time: {now} < {real}");
}

/// Task 2 of plan test-e2e (rulings 1-3, 7): `/_test/reset` puts the seed snapshot back under the same URL. A row written
/// after the start is gone (a); the open socket gets 1012 and a new socket reads the rows of the snapshot (b); the URL and
/// the port stay (c); the capture file of the mail is a new one and the clock is back at the seed start (d); the old data
/// directory no longer exists (g).
#[test]
fn a_reset_goes_back_to_the_seed_snapshot_under_the_same_url() {
    use ferrobase_data::seed::SEED_EPOCH_MS;
    let (app, tmp, logs) = (fixture_app(), ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let mut server = start_seeded(app.path(), tmp.path(), &[], &logs.path().join("one.log"));
    let port = port_of(&server);
    let old_data = data_of(tmp.path());
    let snapshot = seeded_titles("test", &TEST_ROWS);
    let rt = runtime();
    let token = token_of(&server, "ann@example.test");
    let mut socket = rt.block_on(async {
        let (mut client, _) = ferrobase_sync::test_support::Client::connect_with_token(port, &token).await;
        let row = json!({
            "id": ferrobase_sync::test_support::test_id("later"),
            "title": "after the start",
            "owner": seed_user_id("ann@example.test"),
        });
        let written = client.write("w1", json!([{"op": "insert", "collection": "demo/notes", "row": row}])).await;
        assert_eq!(written["ok"], true, "{written}");
        client
    });
    let (_, titles) = titles_as(&server, "ann@example.test");
    assert!(titles.as_array().unwrap().contains(&json!("after the start")), "{titles}");
    // A mail in the capture file of the old data directory, and a clock one day on.
    let mut capture = std::fs::OpenOptions::new().append(true).create(true).open(old_data.join("captured-mail.jsonl")).unwrap();
    std::io::Write::write_all(&mut capture, b"{\"kind\":\"app\",\"to\":\"old@example.test\"}\n").unwrap();
    drop(capture);
    server.control("/_test/clock", &json!({"advanceMs": 86_400_000}));

    let (status, answer) = reset_of(&server);
    assert_eq!((status, &answer["seed"]), (200, &server.ready["seed"]), "{answer}");

    let closed = rt.block_on(socket.read_close());
    assert_eq!(closed.map(|(code, _)| code), Some(1012), "the open socket of the old instance closes with 1012");
    let (_, titles) = titles_as(&server, "ann@example.test");
    assert_eq!(titles, snapshot, "the row written after the start is gone, on the same URL");
    let token = token_of(&server, "ann@example.test");
    assert_eq!(rt.block_on(socket_titles(port, &token)), snapshot, "a new socket on the same port reads the snapshot");
    let now = now_of(&server);
    assert!((SEED_EPOCH_MS..SEED_EPOCH_MS + 60_000).contains(&now), "the clock is back at the seed start: {now}");
    let new_data = data_of(tmp.path());
    assert!(!old_data.exists(), "the old data directory is removed");
    assert_ne!(new_data, old_data, "a new data directory");
    let mail = std::fs::read_to_string(new_data.join("captured-mail.jsonl")).unwrap_or_default();
    assert_eq!(mail, "", "the capture file of the new data directory is new");
    let status = server.end_stdin();
    assert!(status.success(), "{status}");
    assert!(entries_of(tmp.path()).is_empty(), "the data directory of the last instance is removed at the end");
}

/// Task 2 of plan test-e2e (ruling 3): two resets at once both answer (e), and a request that comes while a reset runs
/// waits for it and answers from the new instance, never from the old one and never with an error (f). The socket that
/// closes with 1012 says that the close of the old instance has begun: the slot holds each request from before that.
#[test]
fn two_resets_at_once_both_answer_and_a_request_during_a_reset_waits_for_the_new_instance() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let port = port_of(&server);
    assert_eq!(server.post("/api/notes/open/x1")["opened"], true);
    assert_eq!(server.get("/api/notes/mark/gate-x1")["value"], "open", "a mark of the old instance");
    let (status, member) = post_user(&server, "{\"role\":\"member\"}");
    assert_eq!(status, 200, "{member}");
    let token = member["token"].as_str().unwrap().to_string();
    let rt = runtime();
    let (mut socket, _) = rt.block_on(ferrobase_sync::test_support::Client::connect_with_token(port, &token));
    let day = 86_400_000;
    let moved = server.control("/_test/clock", &json!({"advanceMs": day}))["now"].as_i64().unwrap();
    std::thread::scope(|scope| {
        let first = ferrobase_log::spawn_scoped(scope, || reset_of(&server));
        let second = ferrobase_log::spawn_scoped(scope, || reset_of(&server));
        let closed = rt.block_on(socket.read_close());
        assert_eq!(closed.map(|(code, _)| code), Some(1012), "the close of the old instance has begun");
        let during = answer_of(ureq::get(&format!("{}/api/notes/mark/gate-x1", server.url)).call());
        assert_eq!(during, (200, json!({"value": null})), "the request waits and answers from a new instance");
        for (status, answer) in [first.join().unwrap(), second.join().unwrap()] {
            assert_eq!(status, 200, "{answer}");
            setup_token_in(&answer);
        }
    });
    assert_eq!(server.get("/api/notes/mark/gate-x1")["value"], Value::Null);
    let now = now_of(&server);
    assert!(now < moved - day + 60_000, "with no seed a reset puts the clock back to the real time: {now}, moved to {moved}");
    data_of(tmp.path());
}

/// A reset during the stop (security checklist, threads and races): the stop comes once the reset has begun (the open
/// socket got 1012). The stop waits for the reset, closes the instance that is current then, and the test server ends
/// with success and leaves no data directory. The reset answers `{}`, or its connection ends with the server; never a
/// failure.
#[test]
fn a_reset_during_the_stop_ends_in_order_and_leaves_no_data_directory() {
    let tmp = ferrobase_testlog::private_tempdir();
    let mut server = start_test_server(tmp.path());
    let port = port_of(&server);
    let (status, member) = post_user(&server, "{\"role\":\"member\"}");
    assert_eq!(status, 200, "{member}");
    let token = member["token"].as_str().unwrap().to_string();
    let rt = runtime();
    let (mut socket, _) = rt.block_on(ferrobase_sync::test_support::Client::connect_with_token(port, &token));
    let request = server.control_post(RESET_PATH);
    // The status and the body of the answer; no status when the connection ended with the server.
    let reset = ferrobase_log::spawn_thread(move || match request.send_string("{}") {
        Ok(response) | Err(ureq::Error::Status(_, response)) => (Some(response.status()), response.into_string().unwrap_or_default()),
        Err(error) => (None, error.to_string()),
    });
    let closed = rt.block_on(socket.read_close());
    assert_eq!(closed.map(|(code, _)| code), Some(1012), "the reset has begun");
    let status = server.end_stdin();
    assert!(status.success(), "a stop during a reset ends in order: {status}");
    assert!(entries_of(tmp.path()).is_empty(), "no data directory is left: {:?}", entries_of(tmp.path()));
    let (status, body) = reset.join().unwrap();
    if status.is_some() {
        assert_eq!(status, Some(200), "the reset ended before the close, never with a failure: {body}");
        setup_token_in(&serde_json::from_str(&body).unwrap());
    }
}

/// A reset whose new instance cannot open stops the test server with an error (security checklist, durability): the
/// answer is 500 `reset_failed`, the process ends with a failure, and no data directory is left. The open fails because
/// the prebuilt directory is gone.
#[test]
fn a_reset_that_cannot_open_stops_the_server_with_an_error() {
    let harness = harness();
    let (tmp, web_root) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let web = web_root.path().join("web");
    copy_dir(&harness.web, &web);
    let mut server = start_test_server_on(&harness.app, &web, tmp.path());
    std::fs::remove_dir_all(&web).unwrap();
    let (status, answer) = reset_of(&server);
    assert_eq!((status, &answer["error"]["code"]), (500, &json!("reset_failed")), "{answer}");
    let status = wait_guarded(&mut server.child).unwrap();
    assert!(!status.success(), "a failed reset stops the server with an error: {status}");
    assert!(entries_of(tmp.path()).is_empty(), "no data directory is left");
}

/// `/_test/reset` is behind the control guard (ruling 1e) in the real process: a body that is not JSON, a host of another
/// name and a request with no control token are refused with 403 `forbidden`, and the server serves on.
#[test]
fn the_reset_route_is_behind_the_control_guard() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let (status, answer) = answer_of(server.control_post(RESET_PATH).set("Content-Type", "text/plain").send_string("{}"));
    assert_eq!((status, &answer["error"]["code"]), (403, &json!("forbidden")), "{answer}");
    let (status, answer) = answer_of(server.control_post(RESET_PATH).set("Host", "evil.example").send_string("{}"));
    assert_eq!((status, &answer["error"]["code"]), (403, &json!("forbidden")), "{answer}");
    let url = format!("{}{RESET_PATH}", server.url);
    let (status, answer) = answer_of(ureq::post(&url).set("Content-Type", "application/json").send_string("{}"));
    assert_eq!((status, &answer["error"]["code"]), (403, &json!("forbidden")), "no control token: {answer}");
    assert_eq!(server.get("/api/notes/ping")["pong"], true);
}

/// R21 (`POST /api/auth/setup`) with `token`: the status and the answer.
/// The body of the invite of `invited@example.test` as a member, with a mail.
fn invite_body() -> Value {
    json!({
        "id": ferrobase_sync::test_support::test_id("invited"),
        "email": "invited@example.test",
        "role": "member",
        "sendMail": true,
    })
}

fn setup_with(server: &TestServer, token: &str) -> (u16, Value) {
    let body = json!({
        "token": token,
        "id": ferrobase_sync::test_support::test_id("first root"),
        "email": "root@example.test",
        "name": "Root",
        "password": "Correct-Horse-Battery-9-Staple",
    });
    answer_of(ureq::post(&format!("{}/api/auth/setup", server.url)).set("Content-Type", "application/json").send_string(&body.to_string()))
}

/// The keys of a JSON object, as a set.
fn keys_of(value: &Value) -> std::collections::BTreeSet<String> {
    value.as_object().unwrap_or_else(|| panic!("not an object: {value}")).keys().cloned().collect()
}

/// The setup token of a ready line or of a reset answer: the bare token, never a link.
fn setup_token_in(value: &Value) -> String {
    let token = value["setupToken"].as_str().unwrap_or_else(|| panic!("no setupToken: {value}")).to_string();
    assert!(token.starts_with("fb_setup_") && !token.contains('/'), "the bare token: {token}");
    token
}

/// `HANG_GUARD` in ms.
fn hang_guard_ms() -> i64 {
    i64::try_from(HANG_GUARD.as_millis()).unwrap()
}

/// Task 3 of plan test-e2e (rulings 4, 5, 7): the ready line of a seeded test server has `seed` with `env`, `key`, `day`,
/// `startMs` and `utcOffsetMinutes` (the key is the snapshot in the cache), and the setup token of a seed with no
/// superuser, which R21 takes. The clock starts at `seed.startMs`. A reset answers the same `seed` and a new setup token
/// (the old one is refused). The token is never on stderr (ruling 5: test-server gives it on stdout only).
#[test]
fn the_ready_line_and_the_reset_answer_carry_the_seed_and_the_setup_token() {
    let (app, tmp, logs) = (fixture_app(), ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let log = logs.path().join("one.log");
    let mut server = start_seeded(app.path(), tmp.path(), &[], &log);
    let seed = server.ready["seed"].clone();
    let want: std::collections::BTreeSet<String> =
        ["day", "startMs", "utcOffsetMinutes", "env", "key"].into_iter().map(String::from).collect();
    assert_eq!(keys_of(&seed), want, "{seed}");
    assert_eq!(seed["env"], "test", "{seed}");
    let key = seed["key"].as_str().unwrap();
    assert!(app.path().join(".ferrobase/cache/seed").join(key).is_dir(), "the key {key} names the snapshot in the cache");
    let start_ms = seed["startMs"].as_i64().unwrap();
    let now = now_of(&server);
    assert!(now >= start_ms && now < start_ms + hang_guard_ms(), "the clock {now} starts at the seed start {start_ms}");
    let first = setup_token_in(&server.ready);

    let (status, answer) = reset_of(&server);
    assert_eq!(status, 200, "{answer}");
    let want: std::collections::BTreeSet<String> = ["seed", "setupToken"].into_iter().map(String::from).collect();
    assert_eq!(keys_of(&answer), want, "{answer}");
    assert_eq!(answer["seed"], seed, "the reset answers the seed of the ready line");
    let again = setup_token_in(&answer);
    assert_ne!(again, first, "a new instance has a new setup token");
    let (status, refused) = setup_with(&server, &first);
    assert_eq!((status, &refused["error"]["code"]), (400, &json!("invalid_token")), "the token of the old instance: {refused}");
    let (status, made) = setup_with(&server, &again);
    assert_eq!(status, 200, "R21 takes the token of the reset answer: {made}");
    assert_eq!(made["user"]["superuser"], true, "{made}");

    let status = server.end_stdin();
    assert!(status.success(), "{status}");
    let text = read_log(&log);
    for token in [&first, &again] {
        assert!(!text.contains(&token["fb_setup_".len()..]), "a setup token is on stderr: {text}");
    }
}

/// Ruling 6a: `--set` of a link template with a leading `{origin}` gives the links of the test server's own origin, which is
/// the origin of `http.publicUrl` (the issuer of its access tokens). With `auth.urls.setup` set, the ready line has the bare
/// setup token, not the link, and R21 takes it.
#[test]
fn set_with_the_origin_token_gives_links_on_the_port_of_the_test_server() {
    let harness = harness();
    let tmp = ferrobase_testlog::private_tempdir();
    let more = ["--set", "auth.urls.invite={origin}/invite#token={token}", "--set", "auth.urls.setup={origin}/setup#token={token}"];
    let server = start_test_server_with(&harness.app, &harness.web, tmp.path(), &[], &more, Stdio::inherit());
    let setup = setup_token_in(&server.ready);
    let (status, made) = setup_with(&server, &setup);
    assert_eq!(status, 200, "{made}");

    let (status, admin) = post_user(&server, "{\"role\":\"admin\",\"superuser\":true}");
    assert_eq!(status, 200, "{admin}");
    let token = admin["token"].as_str().unwrap();
    let claims = token.split('.').nth(1).unwrap_or_else(|| panic!("not a JWT: {token}"));
    let claims: Value = serde_json::from_slice(&data_encoding::BASE64URL_NOPAD.decode(claims.as_bytes()).unwrap()).unwrap();
    assert_eq!(claims["iss"], server.url.as_str(), "the origin of http.publicUrl is the URL of the ready line");

    let body = invite_body();
    let (status, invited) = answer_of(
        ureq::post(&format!("{}/api/auth/admin/users", server.url))
            .set("Authorization", &format!("Bearer {token}"))
            .set("Content-Type", "application/json")
            .send_string(&body.to_string()),
    );
    assert_eq!(status, 200, "{invited}");
    let link = invited["invite"]["link"].as_str().unwrap_or_else(|| panic!("no link: {invited}"));
    let prefix = format!("{}/invite#token=fb_invite_", server.url);
    assert!(link.starts_with(&prefix), "{link} is not on {prefix}");
}

/// Rulings 6 and 6a: a link template of another origin stops the start (`Template::parse` is unchanged), and `--set` of a
/// key that test-server owns (`mail.*`, `push.*`, `tls.*`, `http.publicUrl`, `listeners.*`) is refused with
/// `invalid_config` and the key.
#[test]
fn set_refuses_a_link_of_another_origin_and_the_keys_that_test_server_owns() {
    let harness = harness();
    let tmp = ferrobase_testlog::private_tempdir();
    let start = |set: &str| {
        let mut command = ferrobase(&["test-server", "--app", harness.app.to_str().unwrap(), "--prebuilt", harness.web.to_str().unwrap()]);
        command.args(["--set", set]).env("TMPDIR", tmp.path()).stdin(Stdio::null());
        let output = exit_output(&mut command);
        assert!(!output.status.success(), "{set}: {:?}", output.status);
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    let stderr = start("auth.urls.invite=https://other.example/x#t={token}");
    assert!(stderr.contains("auth.urls.invite") && stderr.contains("origin of the public URL"), "{stderr}");
    for (set, key) in [
        ("mail.transport=smtp", "mail.transport"),
        ("push.transport=capture", "push.transport"),
        ("tls.mode=acme", "tls.mode"),
        ("http.publicUrl=http://127.0.0.1:1", "http.publicUrl"),
        ("listeners.bind=notes.hello=127.0.0.1:1/plain", "listeners.bind"),
    ] {
        let stderr = start(set);
        assert!(stderr.contains("invalid_config") && stderr.contains(key) && stderr.contains("test-server"), "{set}: {stderr}");
    }
    assert!(entries_of(tmp.path()).is_empty(), "a refused start leaves no data directory");
}

/// `POST <path>` of a control route with the text `body`: the status and the answer.
fn control_of(server: &TestServer, path: &str, body: &str) -> (u16, Value) {
    answer_of(server.control_post(path).send_string(body))
}

/// The mails of `/_test/mail` with the filter `filter`.
fn mails_of(server: &TestServer, filter: &Value) -> Vec<Value> {
    let (status, answer) = control_of(server, "/_test/mail", &filter.to_string());
    assert_eq!(status, 200, "{answer}");
    answer["mails"].as_array().unwrap_or_else(|| panic!("no mails: {answer}")).clone()
}

/// Task 5 of plan test-e2e (ruling 10): `/_test/mail` gives the captured mails, the oldest first, by `to` and by `kind`. A
/// mail of server code is there when its route answered; an invite mail of auth goes through the mail queue, so the test
/// reads with `settle: true`, which waits until the queue drained (no poll), and its link is on the origin of the test
/// server (the carry of Task 3). A reset empties the mails: the new instance has a new mail service.
#[test]
fn the_mail_route_gives_the_captured_mails_by_to_and_kind_and_a_reset_empties_it() {
    let harness = harness();
    let tmp = ferrobase_testlog::private_tempdir();
    let more = ["--set", "auth.urls.invite={origin}/invite#token={token}"];
    let server = start_test_server_with(&harness.app, &harness.web, tmp.path(), &[], &more, Stdio::inherit());
    for to in ["a@example.test", "b@example.test"] {
        assert_eq!(server.post(&format!("/api/notes/mail/{to}"))["transport"], "capture");
    }
    let all = mails_of(&server, &json!({}));
    let tos: Vec<&Value> = all.iter().map(|mail| &mail["to"]).collect();
    assert_eq!(tos, [&json!("a@example.test"), &json!("b@example.test")], "{all:?}");
    assert_eq!(all[0]["kind"], "app", "{all:?}");
    assert_eq!(all[0]["subject"], "Hello", "{all:?}");
    assert_eq!(all[0]["text"], "Hello a@example.test", "{all:?}");
    let to_a = mails_of(&server, &json!({"to": "a@example.test"}));
    assert_eq!(to_a.len(), 1, "{to_a:?}");
    assert_eq!(to_a[0]["to"], "a@example.test");
    assert_eq!(mails_of(&server, &json!({"kind": "invite"})), Vec::<Value>::new());
    assert_eq!(mails_of(&server, &json!({"to": "a@example.test", "kind": "app"})).len(), 1);

    let (status, made) = setup_with(&server, &setup_token_in(&server.ready));
    assert_eq!(status, 200, "{made}");
    let (status, admin) = post_user(&server, "{\"role\":\"admin\",\"superuser\":true}");
    assert_eq!(status, 200, "{admin}");
    let body = invite_body();
    let (status, invited) = answer_of(
        ureq::post(&format!("{}/api/auth/admin/users", server.url))
            .set("Authorization", &format!("Bearer {}", admin["token"].as_str().unwrap()))
            .set("Content-Type", "application/json")
            .send_string(&body.to_string()),
    );
    assert_eq!(status, 200, "{invited}");
    // Item G of the Task 5 review: the mail of auth goes through its queue; `settle` waits until the queue drained.
    let invites = mails_of(&server, &json!({"kind": "invite", "settle": true}));
    assert_eq!(invites.len(), 1, "{invites:?}");
    assert_eq!(invites[0]["to"], "invited@example.test", "{invites:?}");
    let link = invites[0]["link"].as_str().unwrap_or_else(|| panic!("no link: {invites:?}"));
    let prefix = format!("{}/invite#token=fb_invite_", server.url);
    assert!(link.starts_with(&prefix), "{link} is not on {prefix}");
    assert_eq!(invited["invite"]["link"], link, "the mail has the link of the answer");

    let (status, answer) = reset_of(&server);
    assert_eq!(status, 200, "{answer}");
    assert_eq!(mails_of(&server, &json!({})), Vec::<Value>::new(), "a reset empties the mails");
}

/// Task 5 of plan test-e2e (ruling 10): `/_test/push` gives the captured pushes (`PushService::captured`): a push of server
/// code to the one device of a user is there, with the device id and no device token.
#[test]
fn the_push_route_gives_the_captured_pushes() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let (status, empty) = control_of(&server, "/_test/push", "{}");
    assert_eq!((status, empty), (200, json!({"pushes": []})));
    let (_, member) = post_user(&server, "{\"role\":\"member\"}");
    let token = member["token"].as_str().unwrap().to_string();
    let device_token = "ab".repeat(32);
    let body = json!({ "platform": "ios", "token": device_token, "bundle": "org.example.app", "environment": "production" });
    let (status, made) = answer_of(
        ureq::post(&format!("{}/api/push/devices", server.url))
            .set("Authorization", &format!("Bearer {token}"))
            .set("Content-Type", "application/json")
            .send_string(&body.to_string()),
    );
    assert_eq!(status, 200, "{made}");
    let device = made["device"]["id"].as_str().unwrap().to_string();
    let (status, sent) =
        answer_of(ureq::post(&format!("{}/api/notes/push", server.url)).set("Authorization", &format!("Bearer {token}")).call());
    assert_eq!((status, &sent["sent"]), (200, &json!(1)), "{sent}");
    let (status, answer) = control_of(&server, "/_test/push", "{}");
    assert_eq!(status, 200, "{answer}");
    let pushes = answer["pushes"].as_array().unwrap();
    assert_eq!(pushes.len(), 1, "{answer}");
    assert_eq!((&pushes[0]["device"], &pushes[0]["user"]), (&json!(device), &member["id"]), "{answer}");
    assert!(!answer.to_string().contains(&device_token), "no device token: {answer}");
}

/// Task 5 of plan test-e2e (ruling 12): `/_test/stats` gives the sync sockets that are open now. A reset closes them.
#[test]
fn the_stats_route_counts_the_open_sockets() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    assert_eq!(control_of(&server, "/_test/stats", "{}"), (200, json!({"openSockets": 0, "droppedMails": 0})));
    let (_, member) = post_user(&server, "{\"role\":\"member\"}");
    let rt = runtime();
    let socket = rt.block_on(ferrobase_sync::test_support::Client::connect_with_token(port_of(&server), member["token"].as_str().unwrap()));
    assert_eq!(control_of(&server, "/_test/stats", "{}"), (200, json!({"openSockets": 1, "droppedMails": 0})));
    assert_eq!(reset_of(&server).0, 200);
    assert_eq!(
        control_of(&server, "/_test/stats", "{}"),
        (200, json!({"openSockets": 0, "droppedMails": 0})),
        "the new instance has no socket"
    );
    drop(socket);
}

/// The emails of `count` new members of `server` (`/_test/user`: each one has a password, so R13 mails it).
fn member_emails(server: &TestServer, count: usize) -> Vec<String> {
    (0..count)
        .map(|_| {
            let (status, member) = post_user(server, "{\"role\":\"member\"}");
            assert_eq!(status, 200, "{member}");
            format!("{}@example.test", member["id"].as_str().unwrap().to_ascii_lowercase())
        })
        .collect()
}

/// R13 (`POST /api/auth/password/reset/request`) for `email`: the status. The route answers 202 whatever happens to the
/// mail (spec 14.1): a limited request and an address of no user answer the same.
fn reset_request(server: &TestServer, email: &str) -> u16 {
    let body = json!({ "email": email }).to_string();
    let (status, answer) = answer_of(
        ureq::post(&format!("{}/api/auth/password/reset/request", server.url)).set("Content-Type", "application/json").send_string(&body),
    );
    assert_eq!(status, 202, "{email}: {answer}");
    status
}

/// The number of the captured reset mails of `server` to each address, after the settle of the mail queue.
fn reset_mails_by_to(server: &TestServer) -> std::collections::BTreeMap<String, usize> {
    let mut counts = std::collections::BTreeMap::new();
    for mail in mails_of(server, &json!({"kind": "reset", "settle": true})) {
        *counts.entry(mail["to"].as_str().unwrap().to_string()).or_insert(0) += 1;
    }
    counts
}

/// The dropped mails of `/_test/mail` (after the settle) and the count `droppedMails` of `/_test/stats`.
fn dropped_of(server: &TestServer) -> (Value, Value) {
    let (status, answer) = control_of(server, "/_test/mail", "{\"settle\":true}");
    assert_eq!(status, 200, "{answer}");
    let (status, stats) = control_of(server, "/_test/stats", "{}");
    assert_eq!(status, 200, "{stats}");
    (answer["dropped"].clone(), stats["droppedMails"].clone())
}

/// Task 5c of plan test-e2e: test-server starts with the auth throttles held. 31 mail requests of one client address (one
/// Playwright worker), 4 of them to one target, all send their mail: class M would stop the 31st (30 for each address in
/// 15 minutes) and the 4th to one target (`auth.throttle.mailsPerHour`, 3).
#[test]
fn with_the_throttles_held_by_default_31_mail_requests_of_one_address_all_send() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let emails = member_emails(&server, 8);
    let mut expected = std::collections::BTreeMap::new();
    for index in 0..31 {
        let email = &emails[(index / 4) % emails.len()];
        reset_request(&server, email);
        *expected.entry(email.clone()).or_insert(0) += 1;
    }
    assert_eq!(expected[&emails[0]], 4, "4 requests to one target");
    assert_eq!(reset_mails_by_to(&server), expected, "each of the 31 requests sent its mail");
    assert_eq!(dropped_of(&server), (json!([]), json!(0)), "no mail was dropped");

    // A request for an address of no user sends no mail by design (spec 14.1: the answer hides which addresses exist). The
    // route still answers 202; the test server shows the mail as dropped, so a test does not wait for it.
    reset_request(&server, "Nobody@Example.test");
    let dropped = json!([{"to": "nobody@example.test", "kind": "reset", "reason": "unknown_target"}]);
    assert_eq!(dropped_of(&server), (dropped, json!(1)));
    let (_, filtered) = control_of(&server, "/_test/mail", "{\"to\":\"other@example.test\"}");
    assert_eq!(filtered, json!({"mails": [], "dropped": []}), "the filter of to applies to the dropped mails too");
}

/// Task 5c of plan test-e2e: `--set test.throttles=on` counts the throttles as `serve` does (spec 14.2). Of 4 requests
/// to one target the 4th sends no mail; the 31st request of the client address sends none (to a new target). R13 answers
/// 202 each time: the route's answer for a limited request.
#[test]
fn with_the_throttles_on_the_31st_mail_request_and_the_4th_mail_to_one_target_send_no_mail() {
    let (harness, tmp) = (harness(), ferrobase_testlog::private_tempdir());
    let more = ["--set", "test.throttles=on"];
    let server = start_test_server_with(&harness.app, &harness.web, tmp.path(), &[], &more, Stdio::inherit());
    let emails = member_emails(&server, 11);
    for _ in 0..4 {
        reset_request(&server, &emails[0]);
    }
    // 26 more requests (3 to each of 8 targets, 2 to the 9th): 30 of the address in its window.
    for index in 0..26 {
        reset_request(&server, &emails[1 + index / 3]);
    }
    reset_request(&server, &emails[10]);
    let mails = reset_mails_by_to(&server);
    assert_eq!(mails.get(&emails[0]), Some(&3), "the 4th mail to one target is not sent: {mails:?}");
    assert_eq!(mails.get(&emails[10]), None, "the 31st request of the address sends no mail: {mails:?}");
    assert_eq!(mails.values().sum::<usize>(), 29, "{mails:?}");
    // Each mail that a throttle stopped is in `/_test/mail` as dropped, the oldest first, and counted in `/_test/stats`.
    let dropped = json!([
        {"to": emails[0], "kind": "reset", "reason": "throttled"},
        {"to": emails[10], "kind": "reset", "reason": "throttled"},
    ]);
    assert_eq!(dropped_of(&server), (dropped, json!(2)));
}

/// `POST /_test/reset` with the body `body`: the status and the answer.
fn reset_with(server: &TestServer, body: &str) -> (u16, Value) {
    answer_of(server.control_post(RESET_PATH).send_string(body))
}

/// Task 5c of plan test-e2e: `/_test/reset {"throttles": true}` opens the new instance with the throttles counted; a later
/// reset without the key opens it with the value of the start (held, the default). A body of another shape is 400.
#[test]
fn a_reset_with_throttles_counts_them_in_the_new_instance_and_a_reset_without_holds_them_again() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    for bad in ["{\"throttles\":\"yes\"}", "{\"throttles\":1}", "{\"other\":true}"] {
        let (status, answer) = reset_with(&server, bad);
        assert_eq!((status, &answer["error"]["code"]), (400, &json!("bad_request")), "{bad}: {answer}");
    }
    let (status, answer) = reset_with(&server, "{\"throttles\":true}");
    assert_eq!(status, 200, "{answer}");
    let counted = &member_emails(&server, 1)[0];
    for _ in 0..4 {
        reset_request(&server, counted);
    }
    assert_eq!(reset_mails_by_to(&server).get(counted), Some(&3), "counted: the 4th mail to one target is not sent");
    assert_eq!(dropped_of(&server).1, json!(1));

    let (status, answer) = reset_with(&server, "{}");
    assert_eq!(status, 200, "{answer}");
    assert_eq!(dropped_of(&server), (json!([]), json!(0)), "a reset empties the dropped mails");
    let held = &member_emails(&server, 1)[0];
    for _ in 0..4 {
        reset_request(&server, held);
    }
    assert_eq!(reset_mails_by_to(&server).get(held), Some(&4), "held again: each mail is sent");
}

/// Task 5c of plan test-e2e: the switch of the throttles is a key of test-server only. A value that is not `on` or `off` stops
/// the start with `invalid_config`; `serve` and `dev` refuse the key as they refuse each unknown key. That `serve` still
/// counts its throttles is `dav_signin::the_throttle_and_the_password` (class A, 429 after `auth.throttle.accountFailures`).
#[test]
fn the_throttle_switch_is_a_key_of_test_server_only() {
    let harness = harness();
    let tmp = ferrobase_testlog::private_tempdir();
    let mut command = ferrobase(&["test-server", "--app", harness.app.to_str().unwrap(), "--prebuilt", harness.web.to_str().unwrap()]);
    command.args(["--set", "test.throttles=maybe"]).env("TMPDIR", tmp.path()).stdin(Stdio::null());
    let output = exit_output(&mut command);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("invalid_config") && stderr.contains("test.throttles"), "{stderr}");
    assert!(entries_of(tmp.path()).is_empty(), "a refused start leaves no data directory");

    // `serve` and `dev` refuse the key as each unknown key: the same refusal as for a key that no one has.
    let serve = |set: &str| {
        let data = ferrobase_testlog::private_tempdir();
        let mut serve = common::serve_command(&harness.app, data.path());
        serve.args(["--prebuilt", harness.web.to_str().unwrap(), "--set", set]).stdin(Stdio::null());
        refusal_of(&mut serve)
    };
    let dev = |set: &str| {
        let data = ferrobase_testlog::private_tempdir();
        let mut dev = crate::dev_server::dev_command(&harness.app, data.path());
        dev.args(["--set", set]).stdin(Stdio::null());
        refusal_of(&mut dev)
    };
    for (what, start) in [("serve", &serve as &dyn Fn(&str) -> String), ("dev", &dev)] {
        let refusal = start("test.throttles=off");
        assert!(refusal.contains("names the key test.throttles, which does not exist"), "{what}: {refusal}");
        assert_eq!(refusal, start("test.nosuchkey=off").replace("test.nosuchkey", "test.throttles"), "{what}: an unknown key");
    }
}

/// The `error:` lines of the stderr of a start that must fail (the log lines hold times and paths).
fn refusal_of(command: &mut Command) -> String {
    let output = exit_output(command);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    let refusal = stderr.lines().filter(|line| line.starts_with("error:")).collect::<Vec<_>>().join("\n");
    assert!(!refusal.is_empty(), "no error line: {stderr}");
    refusal
}

/// `/_test/record` with `body`: the status and the answer.
fn record_of(server: &TestServer, body: &Value) -> (u16, Value) {
    control_of(server, "/_test/record", &body.to_string())
}

/// Task 5 of plan test-e2e (ruling 11): `/_test/record` reads and writes with full authority through the session of the
/// server code. A create runs the `before` hook of the fixture (its note says so), the validation of the schema holds
/// (a card with no title is `invalid_row`), the rules do not (a thing of another owner), and a get, an update and a delete
/// work on the row.
#[test]
fn the_record_route_writes_with_full_authority_through_the_before_hook() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let (_, owner) = post_user(&server, "{\"role\":\"member\"}");
    let owner = owner["id"].as_str().unwrap().to_string();

    let (status, made) =
        record_of(&server, &json!({"op": "create", "collection": "kinds/cards", "data": {"title": "one", "owner": owner}}));
    assert_eq!(status, 200, "{made}");
    assert_eq!(made["record"]["note"], "before:one", "the before hook ran: {made}");
    let id = made["record"]["id"].as_str().unwrap_or_else(|| panic!("no id: {made}")).to_string();

    let (status, got) = record_of(&server, &json!({"op": "get", "collection": "kinds/cards", "id": id}));
    assert_eq!(status, 200, "{got}");
    assert_eq!((&got["record"]["title"], &got["record"]["note"]), (&json!("one"), &json!("before:one")), "{got}");

    let (status, updated) = record_of(&server, &json!({"op": "update", "collection": "kinds/cards", "id": id, "data": {"title": "two"}}));
    assert_eq!(status, 200, "{updated}");
    assert_eq!(updated["record"]["title"], "two", "{updated}");

    let (status, refused) = record_of(&server, &json!({"op": "create", "collection": "kinds/cards", "data": {"owner": owner}}));
    assert_eq!((status, &refused["error"]["code"]), (400, &json!("invalid_row")), "{refused}");

    let thing = json!({"op": "create", "collection": "kinds/things", "data": {"title": "theirs", "owner": owner}});
    let (status, made) = record_of(&server, &thing);
    assert_eq!(status, 200, "no rule holds for full authority: {made}");

    let (status, deleted) = record_of(&server, &json!({"op": "delete", "collection": "kinds/cards", "id": id}));
    assert_eq!((status, deleted), (200, json!({})));
    let (status, gone) = record_of(&server, &json!({"op": "get", "collection": "kinds/cards", "id": id}));
    assert_eq!((status, &gone["error"]["code"]), (404, &json!("not_found")), "{gone}");
}

/// Item D of the Task 5 review: `/_test/record` refuses the auth tables. (a) An update of `users` that sets a guarded
/// column (`superuser`) is 403 `forbidden`, and a get shows the user as it was. (b) A create in `users` is 403 `forbidden`.
/// (c) A private table (`_credentials`) cannot be named: 400 `bad_request`. The twin of (a): an update of a column that is
/// not guarded (`name`) passes.
#[test]
fn the_record_route_refuses_the_auth_tables() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let (_, member) = post_user(&server, "{\"role\":\"member\"}");
    let id = member["id"].as_str().unwrap().to_string();
    let (status, before) = record_of(&server, &json!({"op": "get", "collection": "users", "id": id}));
    assert_eq!(status, 200, "{before}");

    let (status, refused) = record_of(&server, &json!({"op": "update", "collection": "users", "id": id, "data": {"superuser": true}}));
    assert_eq!((status, &refused["error"]["code"]), (403, &json!("forbidden")), "{refused}");
    assert!(refused["error"]["message"].as_str().is_some_and(|message| message.contains("superuser")), "{refused}");
    let (status, after) = record_of(&server, &json!({"op": "get", "collection": "users", "id": id}));
    assert_eq!((status, &after), (200, &before), "the user did not change");

    let made = json!({"op": "create", "collection": "users", "data": {"name": "Eve", "role": "member"}});
    let (status, refused) = record_of(&server, &made);
    assert_eq!((status, &refused["error"]["code"]), (403, &json!("forbidden")), "{refused}");

    let (status, refused) = record_of(&server, &json!({"op": "get", "collection": "_credentials", "id": id}));
    assert_eq!((status, &refused["error"]["code"]), (400, &json!("bad_request")), "{refused}");

    let (status, renamed) = record_of(&server, &json!({"op": "update", "collection": "users", "id": id, "data": {"name": "Ann"}}));
    assert_eq!((status, &renamed["record"]["name"]), (200, &json!("Ann")), "a column that is not guarded: {renamed}");
}

/// Task 5 of plan test-e2e: each new control route refuses a body that it cannot read with 400 `bad_request` (also a field
/// of another type, an unknown field, a filter over its bound and an op with no id), and `/_test/record` refuses a body over
/// 1 MiB with 413.
#[test]
fn the_new_control_routes_refuse_a_bad_body_with_400_and_a_large_record_with_413() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let long = "x".repeat(2000);
    let bad = [
        ("/_test/mail", "{\"to\":5}".to_string()),
        ("/_test/mail", "{\"extra\":1}".to_string()),
        ("/_test/mail", "{\"settle\":\"yes\"}".to_string()),
        ("/_test/mail", json!({"to": long}).to_string()),
        ("/_test/mail", json!({"kind": long}).to_string()),
        ("/_test/push", "{\"extra\":1}".to_string()),
        ("/_test/stats", "{\"extra\":1}".to_string()),
        ("/_test/record", "{".to_string()),
        ("/_test/record", "{\"op\":\"get\"}".to_string()),
        ("/_test/record", "{\"op\":\"nope\",\"collection\":\"kinds/cards\"}".to_string()),
        ("/_test/record", "{\"op\":\"get\",\"collection\":\"kinds/cards\"}".to_string()),
        ("/_test/record", "{\"op\":\"update\",\"collection\":\"kinds/cards\",\"id\":\"x\"}".to_string()),
        ("/_test/record", "{\"op\":\"create\",\"collection\":\"kinds/cards\",\"data\":[1]}".to_string()),
        ("/_test/record", "{\"op\":\"get\",\"collection\":\"no such\",\"id\":\"x\"}".to_string()),
    ];
    for (path, body) in bad {
        let (status, answer) = control_of(&server, path, &body);
        assert_eq!((status, &answer["error"]["code"]), (400, &json!("bad_request")), "{path} {body}: {answer}");
    }
    let large = json!({"op": "create", "collection": "kinds/cards", "data": {"title": "x".repeat(1 << 20)}});
    let (status, answer) = record_of(&server, &large);
    assert_eq!(status, 413, "{answer}");
}

/// Task 5 of plan test-e2e (rulings 20, 21): `/_test/session` with `cookie: true` answers the refresh cookie of spec 7.2,
/// written by auth code (`browser_session_response`), and the body has the id and the access token only (the refresh token
/// is in the cookie alone); the cookie refreshes the session as a browser does (R3 with an `Origin`). With no `cookie`
/// the answer has no cookie.
#[test]
fn the_session_route_with_cookie_sets_the_refresh_cookie_and_keeps_it_out_of_the_body() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let (_, member) = post_user(&server, "{\"role\":\"member\"}");
    let email = format!("{}@example.test", member["id"].as_str().unwrap().to_ascii_lowercase());
    let session = |body: &Value| {
        let response =
            server.control_post("/_test/session").send_string(&body.to_string()).unwrap_or_else(|error| panic!("/_test/session: {error}"));
        let cookie = response.header("Set-Cookie").map(str::to_string);
        (cookie, json_of(response))
    };

    let (cookie, body) = session(&json!({"email": email, "cookie": true}));
    let cookie = cookie.unwrap_or_else(|| panic!("no Set-Cookie: {body}"));
    let (pair, attributes) = cookie.split_once("; ").unwrap_or_else(|| panic!("{cookie}"));
    let refresh = pair.strip_prefix("__Host-fb_refresh=").unwrap_or_else(|| panic!("{cookie}"));
    assert!(refresh.len() > 16, "{cookie}");
    assert!(attributes.starts_with("Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age="), "{cookie}");
    let want: std::collections::BTreeSet<String> = ["id", "token"].into_iter().map(String::from).collect();
    assert_eq!(keys_of(&body), want, "{body}");
    assert_eq!(body["id"], member["id"]);
    assert!(!body.to_string().contains(refresh), "the refresh token is not in the body: {body}");

    let (status, refreshed) = answer_of(
        ureq::post(&format!("{}/api/auth/refresh", server.url))
            .set("Content-Type", "application/json")
            .set("Origin", &server.url)
            .set("Cookie", pair)
            .send_string("{}"),
    );
    assert_eq!(status, 200, "the cookie refreshes the session: {refreshed}");
    assert_eq!(refreshed["user"]["id"], member["id"], "{refreshed}");

    let (cookie, body) = session(&json!({"email": email}));
    assert_eq!(cookie, None, "no cookie with no cookie: {body}");
    assert_eq!(keys_of(&body), want, "{body}");
}

/// Task 6 fix round 1, on a real test server: `/_test/session` with `cookie` and `claim` answers a code and no
/// `Set-Cookie`; `/_test/claim` with the code and no control token answers the refresh cookie of that session (written by
/// auth code), which refreshes it; the code is then used. A code past its 30 s on the server clock (`/_test/clock`) is
/// refused, and a reset empties the codes of the instance before it.
#[test]
fn a_claim_code_gives_the_refresh_cookie_of_its_session_and_a_reset_empties_the_codes() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let (_, member) = post_user(&server, "{\"role\":\"member\"}");
    let email = format!("{}@example.test", member["id"].as_str().unwrap().to_ascii_lowercase());
    let code = || {
        let response = server
            .control_post("/_test/session")
            .send_string(&json!({"email": email, "cookie": true, "claim": true}).to_string())
            .unwrap_or_else(|error| panic!("/_test/session: {error}"));
        assert_eq!(response.header("Set-Cookie"), None, "the claim answer has no cookie");
        let body = json_of(response);
        assert_eq!(body["id"], member["id"], "{body}");
        body["claim"].as_str().unwrap_or_else(|| panic!("no claim: {body}")).to_string()
    };
    // The status, the body, and the refresh cookie pair of a claim answer that sets one.
    let post_claim = |code: &str| -> (u16, Value, Option<String>) {
        let answer = ureq::post(&format!("{}{CLAIM_PATH}", server.url))
            .set("Content-Type", "application/json")
            .send_string(&json!({"code": code}).to_string());
        match answer {
            Ok(response) => {
                let pair = refresh_pair(&response);
                (response.status(), json_of(response), Some(pair))
            }
            Err(error) => {
                let (status, body) = answer_of(Err(error));
                (status, body, None)
            }
        }
    };
    let refused = |code: &str| {
        let (status, body, pair) = post_claim(code);
        assert_eq!((status, &body["error"]["code"], pair), (403, &json!("forbidden"), None), "{body}");
    };

    let first = code();
    let (status, body, pair) = post_claim(&first);
    assert_eq!(status, 200, "{body}");
    let pair = pair.unwrap_or_else(|| panic!("no cookie: {body}"));
    let (status, body, _) = refresh_with(&server, &pair);
    assert_eq!(status, 200, "the claimed cookie refreshes: {body}");
    assert_eq!(body["user"]["id"], member["id"], "the cookie of the session of the code: {body}");
    refused(&first);

    let late = code();
    advance(&server, CLAIM_LIFE_MS);
    refused(&late);

    let kept = code();
    let (status, answer) = reset_of(&server);
    assert_eq!(status, 200, "{answer}");
    refused(&kept);
}

/// Moves the clock of `server` by `ms` with `/_test/clock`.
fn advance(server: &TestServer, ms: i64) {
    server.control("/_test/clock", &json!({ "advanceMs": ms }));
}

/// The `name=value` pair of the refresh cookie of an answer that sets it.
fn refresh_pair(response: &ureq::Response) -> String {
    let cookie = response.header("Set-Cookie").unwrap_or_else(|| panic!("no Set-Cookie"));
    let (pair, _) = cookie.split_once("; ").unwrap_or_else(|| panic!("{cookie}"));
    assert!(pair.starts_with("__Host-fb_refresh="), "{cookie}");
    pair.to_string()
}

/// R3 with the refresh cookie `pair`, as a browser sends it: the status, the body, and the pair of the new cookie when the
/// refresh succeeded.
fn refresh_with(server: &TestServer, pair: &str) -> (u16, Value, Option<String>) {
    let answer = ureq::post(&format!("{}/api/auth/refresh", server.url))
        .set("Content-Type", "application/json")
        .set("Origin", &server.url)
        .set("Cookie", pair)
        .send_string("{}");
    match answer {
        Ok(response) => {
            let next = refresh_pair(&response);
            (response.status(), json_of(response), Some(next))
        }
        Err(ureq::Error::Status(code, response)) => (code, serde_json::from_str(&response.into_string().unwrap()).unwrap(), None),
        Err(error) => panic!("no answer: {error}"),
    }
}

const DAY_MS: i64 = 86_400_000;

/// Task 5b of plan test-e2e (TinyCld G75): auth of the test server reads the clock that `/_test/clock` moves. A session
/// still refreshes one day on; 200 days on (past `auth.sessionMaxDays`, 180 by default) the same live refresh token is
/// refused as of an ended session.
#[test]
fn a_session_ends_on_the_shifted_clock() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let (_, member) = post_user(&server, "{\"role\":\"member\"}");
    let email = format!("{}@example.test", member["id"].as_str().unwrap().to_ascii_lowercase());
    let response = server
        .control_post("/_test/session")
        .send_string(&json!({"email": email, "cookie": true}).to_string())
        .unwrap_or_else(|error| panic!("/_test/session: {error}"));
    let pair = refresh_pair(&response);

    advance(&server, DAY_MS);
    let (status, body, next) = refresh_with(&server, &pair);
    assert_eq!(status, 200, "one day on the session refreshes: {body}");
    let pair = next.unwrap();

    advance(&server, 200 * DAY_MS);
    let (status, body, _) = refresh_with(&server, &pair);
    assert_eq!((status, body["error"]["code"].as_str()), (401, Some("invalid_refresh")), "200 days on the session ended: {body}");
}

/// Task 5b of plan test-e2e: an access token works until its life (`auth.accessTokenSeconds`, at most 3600) on the shifted
/// clock ends, and then the server refuses it.
#[test]
fn an_access_token_expires_on_the_shifted_clock() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let (_, member) = post_user(&server, "{\"role\":\"member\"}");
    let token = member["token"].as_str().unwrap().to_string();
    let me = format!("{}/api/auth/me", server.url);
    let (status, body) = get_with(&me, Some(&token));
    assert_eq!(status, 200, "a new token works: {body}");

    advance(&server, 3_600_000 + 60_000);
    let (status, body) = get_with(&me, Some(&token));
    assert_eq!((status, body["error"]["code"].as_str()), (401, Some("token_expired")), "past its life the token is refused: {body}");
}

/// The answer of R40 for a new invited user, made by a new superuser.
fn invite(server: &TestServer) -> Value {
    let (_, boss) = post_user(server, "{\"role\":\"admin\",\"superuser\":true}");
    let token = boss["token"].as_str().unwrap().to_string();
    let body = json!({"id": ferrobase_sync::test_support::test_id("invited"), "email": "invited@example.test", "role": "member"});
    let (status, invited) = answer_of(
        ureq::post(&format!("{}/api/auth/admin/users", server.url))
            .set("Authorization", &format!("Bearer {token}"))
            .set("Content-Type", "application/json")
            .send_string(&body.to_string()),
    );
    assert_eq!(status, 200, "{invited}");
    invited
}

/// Task 5b of plan test-e2e: an invite link works until its `expiresAt` on the shifted clock, and then R19 refuses it.
/// After a reset auth reads the clock that the reset set: a new invite ends `auth.inviteDays` (7) after it, not after
/// the moved time of before the reset.
#[test]
fn an_invite_expires_on_the_shifted_clock() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let invited = invite(&server);
    let link = json!({"token": invited["invite"]["token"].as_str().unwrap()}).to_string();
    let inspect = || {
        answer_of(ureq::post(&format!("{}/api/auth/invite/inspect", server.url)).set("Content-Type", "application/json").send_string(&link))
    };
    let (status, view) = inspect();
    assert_eq!(status, 200, "a new invite works: {view}");

    let expires_at = invited["invite"]["expiresAt"].as_i64().unwrap();
    advance(&server, expires_at - now_of(&server) + 60_000);
    let (status, view) = inspect();
    assert_eq!((status, view["error"]["code"].as_str()), (400, Some("invalid_token")), "past its expiry the invite is refused: {view}");

    let (status, answer) = reset_of(&server);
    assert_eq!(status, 200, "{answer}");
    let before = now_of(&server);
    let expires_at = invite(&server)["invite"]["expiresAt"].as_i64().unwrap();
    let after = now_of(&server);
    assert!(
        (before + 7 * DAY_MS..=after + 7 * DAY_MS).contains(&expires_at),
        "the invite ends 7 days after the clock of the reset: {expires_at} not in {before}..={after} + 7 days"
    );
}

/// A new superuser of `server` (`/_test/user`), in the role `member` that each fixture app has.
fn superuser_of(server: &TestServer) -> Value {
    let (status, boss) = post_user(server, "{\"role\":\"member\",\"superuser\":true}");
    assert_eq!(status, 200, "{boss}");
    boss
}

/// The times of the `password.set` events of the user `id` (R48, by a new superuser), newest first.
fn password_set_times(server: &TestServer, id: &str) -> Vec<i64> {
    let boss = superuser_of(server);
    let url = format!("{}/api/auth/admin/events?user={id}&event=password.set", server.url);
    let (status, page) = get_with(&url, boss["token"].as_str());
    assert_eq!(status, 200, "{page}");
    page["events"].as_array().unwrap().iter().map(|event| event["at"].as_i64().unwrap()).collect()
}

/// Fix round 1 of Task 5b (one rule: the auth writes of a seed use the clock that auth reads in that process). The make of
/// the snapshot is a fresh run, and its auth reads the seed clock: the user that the seed made has its password set at the
/// start of the seed clock (`startMs`, plus the few ms that the run moves it), not at the real time of the make. The upper
/// bound is the end of the run on the seed clock: `ended_at` of the run in `_seed_runs`, which the snapshot holds.
#[test]
fn the_auth_rows_of_a_fresh_seed_run_are_on_the_seed_clock() {
    let (app, tmp, logs) = (fixture_app(), ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let server = start_seeded(app.path(), tmp.path(), &[], &logs.path().join("one.log"));
    let start = server.ready["seed"]["startMs"].as_i64().unwrap();
    let file = data_of(tmp.path()).join("db/data.sqlite");
    let database = ferrobase_data::connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let ended: i64 = database
        .query_row("SELECT ended_at FROM _seed_runs WHERE env = 'test' AND state = 'done' ORDER BY run DESC LIMIT 1", [], |row| row.get(0))
        .unwrap();
    assert!(ended >= start, "the run ended at {ended}, before the seed start {start}");
    let times = password_set_times(&server, &seed_user_id("ann@example.test"));
    assert_eq!(times.len(), 1, "{times:?}");
    assert!(
        (start..=ended).contains(&times[0]),
        "the seed set the password at {}, not on the seed clock of the run {start}..={ended}",
        times[0]
    );
}

/// Fix round 1 of Task 5b: an in-place seed run (`ferrobase seed` through the control socket of a running test-server, the
/// op `seed.run`) writes with the auth of that server, so on its shifted clock: 30 days after the start, a user that the run
/// makes again has its password set at the moved time, not at the real time.
#[test]
fn the_auth_rows_of_an_in_place_seed_run_are_on_the_server_clock() {
    let (app, tmp, logs) = (fixture_app(), ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let server = start_seeded(app.path(), tmp.path(), &[], &logs.path().join("one.log"));
    let ann = seed_user_id("ann@example.test");
    let boss = superuser_of(&server);
    let (status, body) = answer_of(
        ureq::delete(&format!("{}/api/auth/admin/users/{ann}", server.url))
            .set("Authorization", &format!("Bearer {}", boss["token"].as_str().unwrap()))
            .set("Content-Type", "application/json")
            .call(),
    );
    assert_eq!((status, body), (200, json!({"reassigned": {}, "packages": {}, "dryRun": false})), "the delete of ann");
    advance(&server, 30 * DAY_MS);
    let before = now_of(&server);

    let data = data_of(tmp.path());
    let output = exit_output(&mut ferrobase(&[
        "seed",
        "--data",
        data.to_str().unwrap(),
        "--app",
        app.path().to_str().unwrap(),
        "--env",
        "test",
        "--json",
    ]));
    assert!(output.status.success(), "the in-place run: {}", String::from_utf8_lossy(&output.stderr));
    let after = now_of(&server);

    let times = password_set_times(&server, &ann);
    assert_eq!(times.len(), 2, "the seed of the snapshot and the in-place run each set the password: {times:?}");
    let newest = times[0];
    assert!(
        (before..=after).contains(&newest),
        "the run set the password at {newest}, not on the server clock {before}..={after}: {times:?}\n{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

/// The system time in ms.
fn system_ms() -> i64 {
    i64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

/// G142 (a): a `before` hook and a guard of a client write read the clock of the test server as `Date`, as a route does,
/// also after an advance.
#[test]
fn a_hook_reads_the_shifted_clock_as_date() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let day = 86_400_000;
    let moved = server.control("/_test/clock", &json!({"advanceMs": day}))["now"].as_i64().unwrap();
    // The user is made after the advance: its access token is one of the shifted day.
    let (_, member) = post_user(&server, "{\"role\":\"member\"}");
    let owner = member["id"].as_str().unwrap().to_string();
    let token = member["token"].as_str().unwrap().to_string();
    let rt = runtime();
    let (mut client, _) = rt.block_on(ferrobase_sync::test_support::Client::connect_with_token(port_of(&server), &token));
    let id = ferrobase_sync::test_support::test_id("clock card");
    let row = json!({"id": id, "title": format!("clock:{moved}"), "owner": owner});
    let written = rt.block_on(client.write("w1", json!([{"op": "insert", "collection": "kinds/cards", "row": row}])));
    assert_eq!(written["ok"], true, "the guard reads the shifted time: {written}");
    let got = server.control("/_test/record", &json!({"op": "get", "collection": "kinds/cards", "id": id}));
    let note: i64 = got["record"]["note"].as_str().unwrap_or_else(|| panic!("no note: {got}")).parse().unwrap();
    assert!((moved..moved + hang_guard_ms()).contains(&note), "the hook reads {note}, not the shifted time {moved}");
    let other = ferrobase_sync::test_support::test_id("far card");
    let row = json!({"id": other, "title": "clock:0", "owner": owner});
    let refused = rt.block_on(client.write("w2", json!([{"op": "insert", "collection": "kinds/cards", "row": row}])));
    assert_eq!(refused["ok"], false, "the guard runs: {refused}");
}

/// G142 (b): with `seed.clock = now` the seed starts at the real time, and the clock of the test server is the real time
/// at the start and after each reset.
#[test]
fn seed_clock_now_keeps_real_time() {
    let (app, tmp, logs) = (fixture_app(), ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let before = system_ms();
    let server = start_seeded(app.path(), tmp.path(), &["--set", "seed.clock=now"], &logs.path().join("one.log"));
    let near = |at: i64| (before..system_ms() + hang_guard_ms()).contains(&at);
    let start_ms = server.ready["seed"]["startMs"].as_i64().unwrap();
    assert!(near(start_ms), "seed.startMs {start_ms} is the real time {before}");
    let now = now_of(&server);
    assert!(near(now), "the clock {now} is the real time {before}");

    advance(&server, 86_400_000);
    let (status, answer) = reset_of(&server);
    assert_eq!((status, &answer["seed"]), (200, &server.ready["seed"]), "{answer}");
    let now = now_of(&server);
    assert!(near(now), "after the reset the clock is the real time again: {now}");
}

/// The status of `GET /api/auth/me` with `token`.
fn me_status(server: &TestServer, token: &str) -> u16 {
    get_with(&format!("{}/api/auth/me", server.url), Some(token)).0
}

/// A browser session of `email`: its access token and the pair of its refresh cookie.
fn cookie_session(server: &TestServer, email: &str) -> (String, String) {
    let response = server
        .control_post("/_test/session")
        .send_string(&json!({"email": email, "cookie": true}).to_string())
        .unwrap_or_else(|error| panic!("/_test/session: {error}"));
    let pair = refresh_pair(&response);
    let token = json_of(response)["token"].as_str().unwrap().to_string();
    (token, pair)
}

/// G142 (c): a reset ends each session of the instance before it, also of a user that the seed snapshot brings back:
/// the access token and the refresh token are both refused.
#[test]
fn a_reset_ends_an_earlier_session() {
    let (app, tmp, logs) = (fixture_app(), ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let server = start_seeded(app.path(), tmp.path(), &[], &logs.path().join("one.log"));
    let (token, pair) = cookie_session(&server, "ann@example.test");
    assert_eq!(me_status(&server, &token), 200);
    let (status, answer) = reset_of(&server);
    assert_eq!(status, 200, "{answer}");
    let me = me_status(&server, &token);
    let (refresh, body, _) = refresh_with(&server, &pair);
    assert_eq!((me, refresh), (401, 401), "the access and the refresh token of the instance before the reset: {body}");
    let (fresh, _) = cookie_session(&server, "ann@example.test");
    assert_eq!(me_status(&server, &fresh), 200, "the twin: a session of the new instance");
}

/// G142 (c): an advance past `auth.accessTokenSeconds` (600) ends the access token, and the refresh token gives a new one.
#[test]
fn a_refresh_after_an_advance_past_the_access_token() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_test_server(tmp.path());
    let (_, member) = post_user(&server, "{\"role\":\"member\"}");
    let email = format!("{}@example.test", member["id"].as_str().unwrap().to_ascii_lowercase());
    let (token, pair) = cookie_session(&server, &email);
    assert_eq!(me_status(&server, &token), 200);
    advance(&server, 601_000);
    assert_eq!(me_status(&server, &token), 401, "the access token has ended");
    let (status, body, _) = refresh_with(&server, &pair);
    assert_eq!(status, 200, "{body}");
    assert_eq!(me_status(&server, body["accessToken"].as_str().unwrap()), 200);
}

const HELD_CRON: [&str; 2] = ["--set", "test.cron=held"];

fn start_cron_server(tmp: &Path, more: &[&str]) -> TestServer {
    let harness = cron_harness();
    start_test_server_with(&harness.app, &harness.web, tmp, &[], more, Stdio::inherit())
}

/// The runs of the schedule `every-minute` so far, after the schedules and the jobs are idle.
fn ticks(server: &TestServer) -> u64 {
    assert_eq!(server.control("/_test/jobs-idle", &json!({})), json!({}));
    let value = server.get("/api/notes/mark/tick");
    value["value"].as_str().map_or(0, |count| count.parse().unwrap())
}

/// Moves the clock to just before a minute boundary (a move of the clock, which fires what was due before), then asks
/// for the time until the real time has passed the boundary. Gives the runs before and after the boundary. No move of
/// the clock crosses the boundary: only the real time does.
fn pass_a_minute_by_real_time(server: &TestServer) -> (u64, u64) {
    const MINUTE: i64 = 60_000;
    let boundary = loop {
        let now = server_now(server);
        let boundary = (now / MINUTE + 2) * MINUTE;
        let moved = server.control("/_test/clock", &json!({"advanceMs": boundary - now - 500}))["now"].as_i64().unwrap();
        // A slow request can carry the move over the boundary: then take the next one.
        if moved < boundary {
            break boundary;
        }
    };
    let before = ticks(server);
    while server_now(server) <= boundary {
        std::thread::yield_now();
    }
    (before, ticks(server))
}

/// G146: with `test.cron=held` no schedule fires by real time, also after a reset; an advance fires it.
#[test]
fn a_held_cron_waits_for_an_advance() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_cron_server(tmp.path(), &HELD_CRON);
    for instance in ["the start", "the reset"] {
        assert_eq!(ticks(&server), 0, "{instance}: nothing is due");
        advance(&server, 60_000);
        assert_eq!(ticks(&server), 1, "{instance}: the advance fires the schedule");
        let (before, after) = pass_a_minute_by_real_time(&server);
        assert_eq!(after, before, "{instance}: a held schedule does not fire by real time");
        advance(&server, 60_000);
        assert_eq!(ticks(&server), after + 1, "{instance}: the advance fires the due schedule");
        let (status, answer) = reset_of(&server);
        assert_eq!(status, 200, "{answer}");
    }
}

/// The twin of [`a_held_cron_waits_for_an_advance`]: by default the schedules run by real time.
#[test]
fn the_default_cron_runs_by_real_time() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_cron_server(tmp.path(), &[]);
    let (before, after) = pass_a_minute_by_real_time(&server);
    assert_eq!(after, before + 1, "the schedule fires when the real time passes its minute");
}

/// `/_test/cron-run` fires one schedule now and answers 404 `unknown_schedule` for a name that no package has.
#[test]
fn cron_run_fires_one_schedule() {
    let tmp = ferrobase_testlog::private_tempdir();
    let server = start_cron_server(tmp.path(), &HELD_CRON);
    for runs in 1..=2 {
        assert_eq!(server.control("/_test/cron-run", &json!({"package": "notes", "name": "every-minute"})), json!({}));
        assert_eq!(ticks(&server), runs);
    }
    for (package, name) in [("notes", "nightly"), ("kinds", "every-minute"), ("nope", "every-minute")] {
        let body = json!({"package": package, "name": name}).to_string();
        let (status, answer) = answer_of(server.control_post("/_test/cron-run").send_string(&body));
        assert_eq!((status, &answer["error"]["code"]), (404, &json!("unknown_schedule")), "{package}/{name}: {answer}");
    }
    assert_eq!(ticks(&server), 2);
}
