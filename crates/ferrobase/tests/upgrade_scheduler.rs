//! The scheduler of the automatic upgrades (lane D, Task 13). The first tests run it in the test process with a fake
//! `UpgradeOps` on a `TestClock`. The others run `serve` on the npm scene and start one attempt with the test route
//! `_test/auto-upgrade`, or check where no scheduler runs.
//!
//! Test rules: no sleep, no poll, no time bound, no fixed port, no network. A test waits on the gauge of the scheduler, a
//! log line, the answer of a request or the exit of a process; `HANG_GUARD` is a failure path only.
use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::{TimeZone as _, Utc};
use ferrobase::operator_http::RunBoard;
use ferrobase::upgrade_settings::{UpgradeSettings, Window};
use ferrobase::upgrades::attempt::{AttemptContext, BoxFuture, Candidate, Expected, OpEnd, OpsError, UpgradeOps};
use ferrobase::upgrades::{self, Scheduler};
use ferrobase_auth::test_support::TestAuth;
use ferrobase_data::operator_upgrades::window_key;
use ferrobase_packages::npm::fake::FakeVersion;
use ferrobase_sync::test_support::{HANG_GUARD, TestClock, test_id};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::common::npm_scene::{
    Fixture, OldCrm, Serving, back_to_1_0_0, crm_version, database, get, registry, registry_env, stored, strings, system_op,
};
use crate::common::operator_scene::patch;
use crate::common::{auth_json, exit_output, ferrobase, token_for};
use crate::dev_server::{dev_command, dev_copy, start_dev_command};
use crate::git_ops::{CRM, NEXT, NEXT_AGAIN, SAME, crm_spec, env_of, forge};
use crate::remote_support::request;

const HOUR: i64 = 60 * 60 * 1000;
const DAY: i64 = 24 * HOUR;

/// The time `hour:minute` UTC of a fixed day.
fn at(hour: u32, minute: u32) -> i64 {
    Utc.with_ymd_and_hms(2027, 1, 10, hour, minute, 0).unwrap().timestamp_millis()
}

/// Operations with no operator package; it counts the attempts.
#[derive(Default)]
struct NoPackages(AtomicUsize);

fn ready<T: Send + 'static>(value: T) -> BoxFuture<T> {
    Box::pin(async move { value })
}

fn unused<T: Send + 'static>() -> BoxFuture<Result<T, OpsError>> {
    ready(Err(OpsError { code: "server_error".to_string() }))
}

impl UpgradeOps for NoPackages {
    fn candidates(&self) -> BoxFuture<Result<Vec<Candidate>, OpsError>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        ready(Ok(Vec::new()))
    }

    fn dry_upgrade(&self, _: &str) -> BoxFuture<Result<Option<String>, OpsError>> {
        unused()
    }

    fn dry_set(&self, _: &[String]) -> BoxFuture<Result<BTreeMap<String, String>, OpsError>> {
        unused()
    }

    fn run_set(&self, _: &[String], _: BTreeMap<String, Expected>) -> BoxFuture<Result<String, OpsError>> {
        unused()
    }

    fn wait_end(&self, _: &str) -> BoxFuture<Result<OpEnd, OpsError>> {
        unused()
    }

    fn dry_downgrade(&self, _: &[String]) -> BoxFuture<Result<(), OpsError>> {
        unused()
    }

    fn run_downgrade(&self, _: &[String]) -> BoxFuture<Result<String, OpsError>> {
        unused()
    }
}

/// The settings `auto` with the window `window` in UTC.
fn settings(auto: bool, window: &str) -> UpgradeSettings {
    UpgradeSettings { auto, window: Window::parse(window).unwrap(), ..UpgradeSettings::default() }
}

struct Scene {
    auth: TestAuth,
    clock: TestClock,
    ops: Arc<NoPackages>,
    settings: watch::Sender<(u64, UpgradeSettings)>,
}

impl Scene {
    async fn at(now: i64, auto: bool) -> Scene {
        let auth = TestAuth::start(patch()).await;
        let (settings, _) = watch::channel((0, settings(auto, "03:00-05:00")));
        Scene { auth, clock: TestClock::at(now), ops: Arc::new(NoPackages::default()), settings }
    }

    fn start(&self) -> Scheduler {
        let ctx = AttemptContext {
            database: self.auth.database().clone(),
            auth: self.auth.auth().clone(),
            board: RunBoard::new(),
            clock: Arc::new(self.clock.clone()),
            result_job: None,
            installed: Arc::new(BTreeSet::new),
        };
        upgrades::start(ctx, self.ops.clone(), self.settings.subscribe())
    }

    fn attempts(&self) -> usize {
        self.ops.0.load(Ordering::SeqCst)
    }

    fn send(&self, auto: bool, window: &str) {
        self.settings.send_modify(|(order, value)| {
            *order += 1;
            *value = settings(auto, window);
        });
    }
}

/// Waits until the scheduler waits for `wanted`.
async fn waits_for(scheduler: &Scheduler, wanted: Option<i64>) {
    let mut sleeping = scheduler.sleeping();
    let seen = tokio::time::timeout(HANG_GUARD, sleeping.wait_for(|value| *value == wanted)).await;
    let seen = seen.map(|end| end.map(drop));
    assert!(matches!(seen, Ok(Ok(()))), "the scheduler does not wait for {wanted:?}: it waits for {:?}", *scheduler.sleeping().borrow());
}

#[tokio::test]
async fn the_scheduler_waits_for_the_window_and_runs_one_attempt() {
    let scene = Scene::at(at(12, 0), true).await;
    let next = at(3, 0) + DAY;
    let scheduler = scene.start();
    waits_for(&scheduler, Some(next)).await;
    assert_eq!(scene.attempts(), 0);

    scene.clock.set(next);
    waits_for(&scheduler, Some(next + DAY)).await;
    assert_eq!(scene.attempts(), 1);

    scene.clock.set(next + HOUR);
    scene.clock.set(next + DAY);
    waits_for(&scheduler, Some(next + 2 * DAY)).await;
    assert_eq!(scene.attempts(), 2, "one attempt in each window");
}

#[tokio::test]
async fn a_start_inside_a_window_runs_its_attempt_at_once() {
    let scene = Scene::at(at(3, 30), true).await;
    let scheduler = scene.start();
    waits_for(&scheduler, Some(at(3, 0) + DAY)).await;
    assert_eq!(scene.attempts(), 1);

    let used = Scene::at(at(3, 30), true).await;
    assert!(used.auth.database().upgrade_claim(&window_key(at(3, 0))).unwrap());
    let scheduler = used.start();
    waits_for(&scheduler, Some(at(3, 0) + DAY)).await;
    assert_eq!(used.attempts(), 0, "the window has its row");
}

#[tokio::test]
async fn a_change_of_the_settings_wakes_the_scheduler() {
    let scene = Scene::at(at(12, 0), false).await;
    let scheduler = scene.start();

    scene.send(true, "03:00-05:00");
    waits_for(&scheduler, Some(at(3, 0) + DAY)).await;
    scene.send(true, "04:00-05:00");
    waits_for(&scheduler, Some(at(4, 0) + DAY)).await;
    scene.send(false, "04:00-05:00");
    waits_for(&scheduler, None).await;
    assert_eq!(scene.attempts(), 0);
}

#[tokio::test]
async fn an_off_on_toggle_does_not_repeat_a_window() {
    let scene = Scene::at(at(3, 30), true).await;
    let scheduler = scene.start();
    waits_for(&scheduler, Some(at(3, 0) + DAY)).await;

    scene.send(false, "03:00-05:00");
    waits_for(&scheduler, None).await;
    scene.send(true, "03:00-05:00");
    waits_for(&scheduler, Some(at(3, 0) + DAY)).await;
    assert_eq!(scene.attempts(), 1);
}

// ---- serve ----

const AUTO_UPGRADE: &str = "/api/ferrobase/v1/operator/_test/auto-upgrade";

/// A window around now, whose start is `back` seconds ago.
fn window_now(back: i64) -> Value {
    let now = Utc::now().timestamp_millis();
    json!({"windowStart": now - back * 1000, "windowEnd": now + HOUR})
}

/// A run of the table `_operator_runs`.
struct Run {
    state: String,
    error: String,
    result: Value,
}

fn run_of(crm: &OldCrm, id: &str) -> Run {
    let sql = "SELECT state, error, result, actor, function FROM _operator_runs WHERE id = ?1";
    let row = strings(&database(crm.fixture.data()), sql, [id]).remove(0);
    assert_eq!((row[3].as_str(), row[4].as_str()), ("system", "auto_upgrade"));
    Run { state: row[0].clone(), error: row[1].clone(), result: serde_json::from_str(&row[2]).unwrap_or(Value::Null) }
}

/// The state of the set `key` in the record.
fn set_state(crm: &OldCrm, key: &str) -> Vec<Vec<String>> {
    strings(&database(crm.fixture.data()), "SELECT state FROM _operator_upgrades WHERE set_key = ?1", [key])
}

/// Runs one attempt and gives its run.
async fn auto_upgrade(crm: &OldCrm, window: Value) -> (String, Run) {
    let (status, answer) = system_op(crm.serving.url(AUTO_UPGRADE), crm.token.clone(), window).await;
    assert_eq!(status, 200, "{answer}");
    let id = answer["run"].as_str().unwrap_or_else(|| panic!("no run: {answer}")).to_string();
    let run = run_of(crm, &id);
    assert_eq!((answer["state"].as_str(), answer["code"].as_str().unwrap_or_default()), (Some(run.state.as_str()), run.error.as_str()));
    (id, run)
}

fn moved() -> Value {
    json!([{"name": "crm", "from": "1.0.0", "to": "1.1.0"}])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_automatic_upgrade_keeps_the_stored_range() {
    let crm = OldCrm::start(&[]).await;
    let (_, run) = auto_upgrade(&crm, window_now(60)).await;
    assert_eq!((run.state.as_str(), run.error.as_str()), ("done", ""), "{}", run.result);
    assert_eq!(run.result["packages"], moved(), "{}", run.result);
    assert_eq!(crm.stored(), stored("1.1.0", "^1"));
    let rows = crm.op_rows();
    let last = rows.last().unwrap();
    assert_eq!((last[1].as_str(), last[2].as_str()), ("upgrade", "system"), "{rows:?}");
}

/// A server with `env` on which `crm` is installed from git by `semver:^1` at the tag `v1.0.0`; then the tag `v1.1.0`
/// is added. The forge is kept alive for the attempt.
async fn git_crm(env: &[(&'static str, &str)]) -> (OldCrm, ferrobase_packages::npm::git::fake::FakeForge) {
    let (registry, forge) = (registry().await, forge().await);
    forge.set_ref("refs/tags/v1.0.0", CRM);
    let fixture = Arc::new(Fixture::new());
    let mut all = env_of(&registry, &forge);
    all.extend(env.iter().map(|(name, value)| (*name, (*value).to_string())));
    let serving = fixture.serve(&all);
    let data = fixture.data().to_path_buf();
    let token = ferrobase_log::spawn_blocking(move || token_for(&data, "ann")).await.unwrap();
    fixture.op_async(&["install", &crm_spec(&forge, "semver:^1")]).await.done();
    forge.set_ref("refs/tags/v1.1.0", NEXT);
    (OldCrm { registry, fixture, serving, token }, forge)
}

/// The version of `crm`, and the `ref` and the `sha` of its source.
fn git_stored(crm: &OldCrm) -> (String, Value, Value) {
    let rows = strings(&database(crm.fixture.data()), "SELECT version, source FROM _packages WHERE name = 'crm'", []);
    let source: Value = serde_json::from_str(&rows[0][1]).unwrap();
    (rows[0][0].clone(), source["ref"].clone(), source["sha"].clone())
}

/// U3: a package from git whose stored ref is `semver:^1` moves to the highest tag in its range, and keeps the ref.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_semver_git_package_upgrades_in_its_window() {
    let (crm, _forge) = git_crm(&[]).await;
    let (_, run) = auto_upgrade(&crm, window_now(60)).await;
    assert_eq!((run.state.as_str(), run.error.as_str()), ("done", ""), "{}", run.result);
    assert_eq!(run.result["packages"], moved(), "{}", run.result);
    assert_eq!(git_stored(&crm), ("1.1.0".to_string(), json!("semver:^1"), json!(NEXT)));
}

/// The way back of a git set that cannot serve is a downgrade to the installed commit: the old commit serves again, and
/// the stored `semver:` ref stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_swap_failure_of_a_git_set_goes_back_to_the_old_commit() {
    let (crm, _forge) = git_crm(&[("FERROBASE_TEST_OP_FAULT", "swap-panic-early-upgrade")]).await;
    let (_, run) = auto_upgrade(&crm, window_now(60)).await;
    assert_eq!((run.state.as_str(), run.error.as_str()), ("done_with_errors", "swap_failed"), "{}", run.result);
    assert_eq!(run.result["wayBack"]["kind"], "downgraded", "{}", run.result);
    assert_eq!(git_stored(&crm), ("1.0.0".to_string(), json!("semver:^1"), json!(CRM)));
    assert_eq!(get(&crm.serving.url("/api/crm/hello")), (200, "crm 1.0.0 debug-4.0.0+ms-2.1.0".to_string()));
    assert_eq!(set_state(&crm, "crm@1.1.0"), [["failed"]]);
    let rows = crm.op_rows();
    let kinds: Vec<&str> = rows.iter().map(|row| row[1].as_str()).collect();
    assert_eq!(kinds, ["install", "upgrade", "downgrade"], "{rows:?}");
}

/// The refs path of acme/crm on the fake forge.
const CRM_REFS: &str = "/acme/crm.git/info/refs";

/// Writes the commit `sha` in the source of `crm`: the record of a move of the operator to another commit of the
/// installed version. No operation can run while a dry run of the attempt holds the one-run mutex, so the test writes it.
fn set_sha(crm: &OldCrm, sha: &str) {
    let conn = ferrobase_data::connection::open(crm.fixture.data().join("db/data.sqlite")).unwrap();
    let changed = conn.execute("UPDATE _packages SET source = json_set(source, '$.sha', ?1) WHERE name = 'crm'", [sha]).unwrap();
    assert_eq!(changed, 1);
}

/// M3: the operator moves a git package to another commit of the installed version after the attempt read the
/// candidates. The run is `set_changed`, so no upgrade and no way back runs, and the commit of the operator stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_to_another_commit_of_the_version_is_set_changed() {
    let (crm, forge) = git_crm(&[]).await;
    let gate = forge.hold(CRM_REFS);
    let drive = async {
        // The first refs request of the attempt is of its dry upgrade, after the candidates.
        gate.reached().await;
        set_sha(&crm, SAME);
        gate.release();
    };
    let ((_, run), ()) = tokio::time::timeout(HANG_GUARD, async { tokio::join!(auto_upgrade(&crm, window_now(60)), drive) })
        .await
        .expect("the attempt did not end");
    assert_eq!((run.state.as_str(), run.error.as_str()), ("failed", "set_changed"), "{}", run.result);
    assert_eq!(git_stored(&crm), ("1.0.0".to_string(), json!("semver:^1"), json!(SAME)));
    let rows = crm.op_rows();
    let kinds: Vec<&str> = rows.iter().map(|row| row[1].as_str()).collect();
    assert_eq!(kinds, ["install"], "{rows:?}");
}

/// M3 (NOTE 6): the tag of the new version moves after the dry run of the set. The plan of the run picks another commit
/// than the dry run did, so the run is `set_changed` and installs nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tag_that_moves_after_the_dry_run_is_set_changed() {
    let (crm, forge) = git_crm(&[]).await;
    let drive = async {
        let mut gate = forge.hold(CRM_REFS);
        loop {
            gate.reached().await;
            // The set is `attempting` just before the run starts: this refs request is of the plan of the run.
            if set_state(&crm, "crm@1.1.0") == [["attempting"]] {
                forge.set_ref("refs/tags/v1.1.0", NEXT_AGAIN);
                gate.release();
                break;
            }
            let next = forge.hold(CRM_REFS);
            gate.release();
            gate = next;
        }
    };
    let ((_, run), ()) = tokio::time::timeout(HANG_GUARD, async { tokio::join!(auto_upgrade(&crm, window_now(60)), drive) })
        .await
        .expect("the attempt did not end");
    assert_eq!((run.state.as_str(), run.error.as_str()), ("failed", "set_changed"), "{}", run.result);
    assert_eq!(git_stored(&crm), ("1.0.0".to_string(), json!("semver:^1"), json!(CRM)));
    assert_eq!(get(&crm.serving.url("/api/crm/hello")), (200, "crm 1.0.0 debug-4.0.0+ms-2.1.0".to_string()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_swap_failure_goes_back_to_the_old_set() {
    let crm = OldCrm::start(&[("FERROBASE_TEST_OP_FAULT", "swap-panic-early-upgrade")]).await;
    let (_, run) = auto_upgrade(&crm, window_now(60)).await;
    assert_eq!((run.state.as_str(), run.error.as_str()), ("done_with_errors", "swap_failed"), "{}", run.result);
    assert_eq!(run.result["wayBack"]["kind"], "downgraded", "{}", run.result);
    assert_eq!(crm.stored(), stored("1.0.0", "^1"));
    assert_eq!(get(&crm.serving.url("/api/crm/hello")), (200, "crm 1.0.0 debug-4.0.0+ms-2.1.0".to_string()));
    assert_eq!(set_state(&crm, "crm@1.1.0"), [["failed"]]);
}

/// A minor version of `crm` that asks the capability `fetch`, which needs a grant of the owner.
fn crm_that_asks_fetch() -> FakeVersion {
    let mut version = crm_version("1.1.0");
    for (path, bytes) in &mut version.files {
        if path == "manifest.ts" {
            let text = String::from_utf8(bytes.clone()).unwrap();
            *bytes = text.replace("defineManifest({\n", "defineManifest({\n    capabilities: { fetch: ['127.0.0.1'] },\n").into_bytes();
        }
    }
    version
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_plan_applies_nothing() {
    let crm = OldCrm::publishing(&[], vec![crm_that_asks_fetch()]).await;
    let before = crm.op_rows();
    let (_, run) = auto_upgrade(&crm, window_now(60)).await;
    assert_eq!((run.state.as_str(), run.error.as_str()), ("failed", "grant_missing"), "{}", run.result);
    assert_eq!(set_state(&crm, "crm@1.1.0"), [["refused"]]);

    let (_, again) = auto_upgrade(&crm, window_now(30)).await;
    assert_eq!((again.state.as_str(), again.error.as_str()), ("done", ""), "{}", again.result);
    assert_eq!(again.result["skipped"], "set_failed_before", "{}", again.result);
    assert_eq!(crm.op_rows(), before, "no operation row");
    assert_eq!(crm.stored(), stored("1.0.0", "^1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_in_an_attempt_is_never_retried() {
    // The install runs on a server with no fault, then a server with the fault takes the upgrade.
    let OldCrm { registry, fixture, serving, token } = OldCrm::start(&[]).await;
    drop(serving);
    let mut env = registry_env(&registry);
    env.push(("FERROBASE_TEST_OP_FAULT", "kill-after-commit".to_string()));
    let serving = fixture.serve(&env);
    let (url, bearer) = (serving.url(AUTO_UPGRADE), format!("Bearer {token}"));
    let body = window_now(60).to_string();
    // The process aborts during the request, so it has no answer.
    ferrobase_log::spawn_blocking(move || {
        let answer = ureq::post(&url).timeout(HANG_GUARD).set("authorization", &bearer).set("content-type", "application/json");
        assert!(answer.send_string(&body).is_err(), "the server answers");
    })
    .await
    .unwrap();
    let (status, lines) = serving.exit();
    assert!(!status.success(), "{}", lines.join("\n"));

    let serving = fixture.serve(&registry_env(&registry));
    // The start after an unclean stop takes no token of before.
    let data = fixture.data().to_path_buf();
    let token = ferrobase_log::spawn_blocking(move || token_for(&data, "bea")).await.unwrap();
    let crm = OldCrm { registry, fixture, serving, token };
    let runs = strings(&database(crm.fixture.data()), "SELECT id FROM _operator_runs WHERE function = 'auto_upgrade'", []);
    let run = run_of(&crm, &runs[0][0]);
    assert_eq!((run.state.as_str(), run.error.as_str()), ("interrupted", "interrupted"), "{}", run.result);
    let backup = strings(&database(crm.fixture.data()), "SELECT backup FROM _package_ops ORDER BY rowid DESC LIMIT 1", []);
    let backup: Value = serde_json::from_str(&backup[0][0]).unwrap_or(Value::Null);
    assert!(backup["set"].is_string(), "{backup}");
    assert_eq!(run.result["wayBack"], json!({"kind": "manual", "preMigrationSet": backup["set"]}), "{}", run.result);
    assert_eq!(set_state(&crm, "crm@1.1.0"), [["failed"]]);

    // The owner goes back by hand. The next window finds the same set and does not try it.
    assert_eq!(crm.system(back_to_1_0_0()).await["state"], "done");
    let before = crm.op_rows();
    let (_, next) = auto_upgrade(&crm, window_now(30)).await;
    assert_eq!((next.state.as_str(), next.result["skipped"].as_str()), ("done", Some("set_failed_before")), "{}", next.result);
    assert_eq!(crm.op_rows(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_result_job_gets_the_payload() {
    let crm = OldCrm::start(&[("FERROBASE_UPGRADES_RESULT_JOB", "crm.upgraded")]).await;
    let (id, run) = auto_upgrade(&crm, window_now(60)).await;
    assert_eq!(run.state, "done", "{}", run.result);
    let jobs = strings(&database(crm.fixture.data()), "SELECT package, name, payload FROM _jobs WHERE name = 'upgraded'", []);
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    assert_eq!((jobs[0][0].as_str(), jobs[0][1].as_str()), ("crm", "upgraded"));
    let payload: Value = serde_json::from_str(&jobs[0][2]).unwrap();
    assert_eq!(payload, json!({"runId": id, "state": "done", "code": null, "packages": moved(), "wayBack": null}));
}

/// The lines of the warning that no scheduler runs.
fn not_here(lines: &[String]) -> usize {
    lines.iter().filter(|line| line.contains("auto_upgrades_not_here")).count()
}

#[test]
fn a_write_of_auto_on_with_no_scheduler_writes_the_warning() {
    let fixture = Fixture::new();
    let out = ferrobase_testlog::private_tempdir();
    let mut build = ferrobase(&["build", "--app", fixture.app.to_str().unwrap(), "--out", out.path().to_str().unwrap()]);
    let built = exit_output(build.stdin(Stdio::null()));
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut command = fixture.serve_command(&[]);
    command.arg("--prebuilt").arg(out.path());
    let serving = Serving::start(command);
    let data = fixture.data();
    // The first token makes the user; the token of a superuser is made after the change of the user.
    token_for(data, "ann");
    auth_json(data, &["set-superuser", "--user", &test_id("ann"), "--on"], "");
    let token = token_for(data, "ann");
    let path = "/api/ferrobase/v1/operator/settings/upgrades.auto";
    for (value, status) in [("off", 200), ("on", 200)] {
        let answer = request(&serving.server.url, "PUT", path, Some(&token), Some(&json!({"value": value})));
        assert_eq!(answer.0, status, "{value}: {}", answer.1);
    }
    serving.signal(nix::sys::signal::Signal::SIGTERM);
    let (status, lines) = serving.exit();
    assert!(status.success(), "{}", lines.join("\n"));
    assert_eq!(not_here(&lines), 1, "the write of `on` alone: {}", lines.join("\n"));
    assert!(lines.iter().any(|line| line.contains("auto_upgrades_not_here") && line.contains("prebuilt")), "{}", lines.join("\n"));
}

#[test]
fn the_scheduler_does_not_run_where_it_must_not() {
    let (_dir, app, data) = dev_copy();
    let path = app.join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    package["ferrobase"]["upgrades"] = json!({"auto": "on"});
    std::fs::write(&path, package.to_string()).unwrap();
    let server = start_dev_command(dev_command(&app, &data));
    server.wait_stderr(|line| line.contains("auto_upgrades_not_here") && line.contains("reason=\"dev\""));
    server.stop();

    let fixture = Fixture::new();
    let out = ferrobase_testlog::private_tempdir();
    let mut build = ferrobase(&["build", "--app", fixture.app.to_str().unwrap(), "--out", out.path().to_str().unwrap()]);
    let built = exit_output(build.stdin(Stdio::null()));
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut command = fixture.serve_command(&[("FERROBASE_UPGRADES_AUTO", "on".to_string())]);
    command.arg("--prebuilt").arg(out.path());
    let serving = Serving::start(command);
    serving.signal(nix::sys::signal::Signal::SIGTERM);
    let (status, lines) = serving.exit();
    assert!(status.success(), "{}", lines.join("\n"));
    assert_eq!(not_here(&lines), 1, "{}", lines.join("\n"));
    assert!(lines.iter().any(|line| line.contains("auto_upgrades_not_here") && line.contains("prebuilt")), "{}", lines.join("\n"));

    // A `serve` of the app source runs the scheduler and writes no line.
    let fixture = Fixture::new();
    let serving = fixture.serve(&[("FERROBASE_UPGRADES_AUTO", "on".to_string())]);
    serving.signal(nix::sys::signal::Signal::SIGTERM);
    let (status, lines) = serving.exit();
    assert!(status.success(), "{}", lines.join("\n"));
    assert_eq!(not_here(&lines), 0, "{}", lines.join("\n"));
}
