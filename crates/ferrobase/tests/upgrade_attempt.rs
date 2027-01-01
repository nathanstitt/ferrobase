//! The attempt of an automatic upgrade in one window (lane D, Task 12): one test for each row of the outcome table. The
//! operations are a fake `UpgradeOps`; the runs, the sets, the events and the jobs are in the database of a `TestAuth`,
//! on its `TestClock`.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time. `HANG_GUARD` is a failure path only.
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ferrobase::operator_http::RunBoard;
use ferrobase::upgrade_settings::ResultJob;
use ferrobase::upgrades::attempt::{
    AttemptContext, AttemptEnd, BUSY_RETRY_MS, BoxFuture, Candidate, Expected, GitCandidate, OpEnd, OpsError, UpgradeOps, attempt,
    in_major, mark_at_start,
};
use ferrobase_auth::test_support::TestAuth;
use ferrobase_data::Clock;
use ferrobase_data::operator_runs::{NewRun, RunCredential, RunLinks, RunRow, RunState};
use ferrobase_data::operator_upgrades::{SetState, set_key, window_key};
use ferrobase_data::package_ops::OpState;
use ferrobase_sync::test_support::{HANG_GUARD, TestClock};
use ferrobase_testlog::capture_async;
use serde_json::{Value, json};

use crate::common::operator_scene::patch;

const HOUR: i64 = 60 * 60 * 1000;

/// The answers of the fake operations, each a queue; an empty queue gives the good answer.
#[derive(Default)]
struct Script {
    candidates: VecDeque<Result<Vec<Candidate>, OpsError>>,
    /// By package name: the answers of its dry upgrade. An empty queue: no new version.
    dry_upgrade: BTreeMap<String, VecDeque<Result<Option<String>, OpsError>>>,
    dry_set: VecDeque<Result<(), OpsError>>,
    /// The commits that each good dry run of the set picks for the packages from git.
    dry_set_shas: BTreeMap<String, String>,
    run_set: VecDeque<Result<String, OpsError>>,
    wait_end: VecDeque<Result<OpEnd, OpsError>>,
    dry_downgrade: VecDeque<Result<(), OpsError>>,
    run_downgrade: VecDeque<Result<String, OpsError>>,
    installed: Vec<Candidate>,
    /// Each call, in order.
    calls: Vec<String>,
}

#[derive(Default)]
struct FakeOps(Mutex<Script>);

impl FakeOps {
    fn script(&self) -> MutexGuard<'_, Script> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn calls(&self) -> Vec<String> {
        self.script().calls.clone()
    }

    fn count(&self, prefix: &str) -> usize {
        self.calls().iter().filter(|call| call.starts_with(prefix)).count()
    }

    /// The packages `name` at `from`, each with the new version `to`.
    fn upgrades(moves: &[(&str, &str, &str)]) -> FakeOps {
        let ops = FakeOps::default();
        {
            let mut script = ops.script();
            for (name, from, to) in moves {
                script.installed.push(Candidate { name: (*name).to_string(), version: (*from).to_string(), git: None });
                script.dry_upgrade.entry((*name).to_string()).or_default().push_back(Ok(Some((*to).to_string())));
            }
        }
        ops
    }

    /// The package `name` at `from` from git, of the kind `git`, with the new version `to`.
    fn git_package(&self, name: &str, from: &str, git: GitCandidate, to: &str) {
        let mut script = self.script();
        script.installed.push(Candidate { name: name.to_string(), version: from.to_string(), git: Some(git) });
        script.dry_upgrade.entry(name.to_string()).or_default().push_back(Ok(Some(to.to_string())));
    }
}

fn ready<T: Send + 'static>(value: T) -> BoxFuture<T> {
    Box::pin(async move { value })
}

fn error(code: &str) -> OpsError {
    OpsError { code: code.to_string() }
}

fn ended(state: OpState, code: Option<&str>) -> Result<OpEnd, OpsError> {
    Ok(OpEnd { state, code: code.map(str::to_string), backup_set: Some("set-1".to_string()) })
}

impl UpgradeOps for FakeOps {
    fn candidates(&self) -> BoxFuture<Result<Vec<Candidate>, OpsError>> {
        let mut script = self.script();
        script.calls.push("candidates".to_string());
        let installed = script.installed.clone();
        ready(script.candidates.pop_front().unwrap_or(Ok(installed)))
    }

    fn dry_upgrade(&self, name: &str) -> BoxFuture<Result<Option<String>, OpsError>> {
        let mut script = self.script();
        script.calls.push(format!("dry_upgrade {name}"));
        ready(script.dry_upgrade.get_mut(name).and_then(VecDeque::pop_front).unwrap_or(Err(error("not_an_upgrade"))))
    }

    fn dry_set(&self, specs: &[String]) -> BoxFuture<Result<BTreeMap<String, String>, OpsError>> {
        let mut script = self.script();
        script.calls.push(format!("dry_set {}", specs.join(" ")));
        let shas = script.dry_set_shas.clone();
        ready(script.dry_set.pop_front().unwrap_or(Ok(())).map(|()| shas))
    }

    /// The call text: `<name>=<version>`, then `#<installed commit>` and `><planned commit>` of a package from git.
    fn run_set(&self, specs: &[String], expect: BTreeMap<String, Expected>) -> BoxFuture<Result<String, OpsError>> {
        let mut script = self.script();
        let expect: Vec<String> = expect
            .iter()
            .map(|(name, expected)| {
                let sha = expected.sha.as_ref().map_or_else(String::new, |sha| format!("#{sha}"));
                let to = expected.to_sha.as_ref().map_or_else(String::new, |sha| format!(">{sha}"));
                format!("{name}={}{sha}{to}", expected.version)
            })
            .collect();
        script.calls.push(format!("run_set {} expect {}", specs.join(" "), expect.join(" ")));
        ready(script.run_set.pop_front().unwrap_or(Ok("op-up".to_string())))
    }

    fn wait_end(&self, op: &str) -> BoxFuture<Result<OpEnd, OpsError>> {
        let mut script = self.script();
        script.calls.push(format!("wait_end {op}"));
        ready(script.wait_end.pop_front().unwrap_or_else(|| ended(OpState::Done, None)))
    }

    fn dry_downgrade(&self, specs: &[String]) -> BoxFuture<Result<(), OpsError>> {
        let mut script = self.script();
        script.calls.push(format!("dry_downgrade {}", specs.join(" ")));
        ready(script.dry_downgrade.pop_front().unwrap_or(Ok(())))
    }

    fn run_downgrade(&self, specs: &[String]) -> BoxFuture<Result<String, OpsError>> {
        let mut script = self.script();
        script.calls.push(format!("run_downgrade {}", specs.join(" ")));
        ready(script.run_downgrade.pop_front().unwrap_or(Ok("op-down".to_string())))
    }
}

struct Scene {
    auth: TestAuth,
    ctx: AttemptContext,
    /// The clock of the attempt. It is not the clock of `auth`, so each wait on it is a wait of the attempt.
    clock: TestClock,
}

/// A context with the result job `notify.done` of an installed package.
async fn scene() -> Scene {
    let auth = TestAuth::start(patch()).await;
    let clock = TestClock::at(auth.clock().now_ms());
    let ctx = AttemptContext {
        database: auth.database().clone(),
        auth: auth.auth().clone(),
        board: RunBoard::new(),
        clock: Arc::new(clock.clone()),
        result_job: Some(ResultJob { package: "notify".to_string(), job: "done".to_string() }),
        installed: Arc::new(|| BTreeSet::from(["notify".to_string()])),
    };
    Scene { auth, ctx, clock }
}

/// The end of `future`, or a failure when it does not come.
async fn guarded<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.expect("the step ends before the guard")
}

/// What an attempt left behind.
#[derive(Debug)]
struct Outcome {
    run: RunRow,
    /// The event of the upgrade: the outcome and the reason.
    event: (String, Option<String>),
    job: Value,
}

impl Scene {
    fn window(&self) -> (i64, i64) {
        let now = self.ctx.clock.now_ms();
        (now, now + HOUR)
    }

    async fn run(&self, ops: &FakeOps) -> Outcome {
        let end = guarded(attempt(&self.ctx, ops, self.window())).await.expect("an attempt");
        self.outcome(&end)
    }

    /// The run, the event and the job of `end`, which must agree with the run.
    fn outcome(&self, end: &AttemptEnd) -> Outcome {
        let run = self.ctx.database.run(&end.run).expect("the read").expect("the run");
        assert_eq!((end.state, end.code.as_deref()), (run.state, run.error.as_deref()), "{run:?}");
        assert_eq!((run.group.as_str(), run.function.as_str(), run.actor.as_str()), ("packages", "auto_upgrade", "system"));
        assert_eq!(run.credential, RunCredential::System);
        let mut events: Vec<_> = self.auth.events().into_iter().filter(|event| event.event == "operator.packages.auto_upgrade").collect();
        let event = events.pop().expect("an event");
        assert!(events.is_empty(), "one event of one attempt: {events:?}");
        assert_eq!(event.actor.as_deref(), Some("system"));
        assert_eq!((&event.detail["group"], &event.detail["fn"]), (&json!("packages"), &json!("auto_upgrade")));
        assert_eq!(event.detail["runId"], json!(run.id));
        let event =
            (event.detail["outcome"].as_str().expect("an outcome").to_string(), event.detail["reason"].as_str().map(str::to_string));
        let mut jobs = self.jobs();
        assert_eq!(jobs.len(), 1, "{jobs:?}");
        let (package, name, key, job) = jobs.remove(0);
        assert_eq!((package.as_str(), name.as_str(), key), ("notify", "done", format!("auto_upgrade:{}", run.id)));
        let result = run.result.clone().expect("a result");
        let expected = json!({"runId": run.id, "state": run.state.as_str(), "code": run.error,
            "packages": result["packages"], "wayBack": result["wayBack"]});
        assert_eq!(job, expected);
        Outcome { run, event, job }
    }

    fn jobs(&self) -> Vec<(String, String, String, Value)> {
        self.ctx
            .database
            .auth_read(|conn| {
                conn.prepare("SELECT package, name, key, payload FROM _jobs ORDER BY id")?
                    .query_map([], |row| {
                        let payload: String = row.get(3)?;
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, serde_json::from_str(&payload).unwrap_or(Value::Null)))
                    })?
                    .collect()
            })
            .expect("the jobs")
    }

    fn set(&self, moves: &[(&str, &str)]) -> Option<SetState> {
        let packages: Vec<(String, String)> = moves.iter().map(|(name, to)| ((*name).to_string(), (*to).to_string())).collect();
        self.ctx.database.upgrade_set(&set_key(&packages)).expect("the read").map(|(state, _)| state)
    }

    fn window_state(&self, window: (i64, i64)) -> Option<SetState> {
        self.ctx.database.upgrade_set(&window_key(window.0)).expect("the read").map(|(state, _)| state)
    }
}

fn result(outcome: &Outcome) -> Value {
    outcome.run.result.clone().expect("a result")
}

fn ok() -> (String, Option<String>) {
    ("ok".to_string(), None)
}

fn failed(reason: &str) -> (String, Option<String>) {
    ("failed".to_string(), Some(reason.to_string()))
}

fn state(outcome: &Outcome) -> (RunState, Option<&str>) {
    (outcome.run.state, outcome.run.error.as_deref())
}

const ONE: &[(&str, &str, &str)] = &[("crm", "1.0.0", "1.1.0")];

fn moved() -> Value {
    json!([{"name": "crm", "from": "1.0.0", "to": "1.1.0"}])
}

#[tokio::test]
async fn no_candidate_is_done_with_no_packages() {
    let scene = scene().await;
    let window = scene.window();
    let outcome = scene.run(&FakeOps::default()).await;
    assert_eq!(state(&outcome), (RunState::Done, None));
    assert_eq!(result(&outcome), json!({"packages": [], "operation": null, "wayBack": null}));
    assert_eq!(outcome.event, ok());
    assert_eq!(scene.window_state(window), Some(SetState::Done));
}

#[tokio::test]
async fn a_set_that_failed_before_is_skipped() {
    for recorded in [SetState::Failed, SetState::Refused, SetState::Attempting] {
        let scene = scene().await;
        scene.ctx.database.upgrade_put("crm@1.1.0", recorded, None).expect("the set");
        let ops = FakeOps::upgrades(ONE);
        let outcome = scene.run(&ops).await;
        assert_eq!(state(&outcome), (RunState::Done, None));
        assert_eq!(result(&outcome)["skipped"], json!("set_failed_before"));
        assert_eq!(result(&outcome)["packages"], moved());
        assert_eq!(outcome.event, ("ok".to_string(), Some("set_failed_before".to_string())));
        assert_eq!(scene.set(&[("crm", "1.1.0")]), Some(recorded), "the record stays");
        assert_eq!((ops.count("dry_set"), ops.count("run_set")), (0, 0));
    }
}

#[tokio::test]
async fn a_refused_plan_marks_the_set_refused() {
    let scene = scene().await;
    let ops = FakeOps::upgrades(ONE);
    ops.script().dry_set.push_back(Err(error("data_loss_needs_permission")));
    let outcome = scene.run(&ops).await;
    assert_eq!(state(&outcome), (RunState::Failed, Some("data_loss_needs_permission")));
    assert_eq!(outcome.event, failed("data_loss_needs_permission"));
    assert_eq!(result(&outcome)["wayBack"], Value::Null);
    assert_eq!(scene.set(&[("crm", "1.1.0")]), Some(SetState::Refused));
    assert_eq!(ops.count("run_set"), 0);
}

/// A package with no stored range fails the same way in each window: the set is refused, so no night repeats it.
#[tokio::test]
async fn a_package_with_no_stored_range_marks_the_set_refused() {
    let scene = scene().await;
    let ops = FakeOps::upgrades(ONE);
    ops.script().dry_set.push_back(Err(error("npm_range_missing")));
    let outcome = scene.run(&ops).await;
    assert_eq!(state(&outcome), (RunState::Failed, Some("npm_range_missing")));
    assert_eq!(scene.set(&[("crm", "1.1.0")]), Some(SetState::Refused));
}

/// An attempt of the set `crm@1.1.0` in a later window; it must upgrade.
async fn upgrades_in_a_later_window(scene: &Scene, step: &str) {
    scene.clock.advance(Duration::from_millis(u64::try_from(2 * HOUR).expect("positive")));
    let ops = FakeOps::upgrades(ONE);
    let end = guarded(attempt(&scene.ctx, &ops, scene.window())).await.expect("an attempt");
    assert_eq!((end.state, ops.count("run_set")), (RunState::Done, 1), "{step}");
}

#[tokio::test]
async fn a_dry_run_error_that_is_not_of_the_plan_is_transient() {
    for code in ["server_error", "operation_unknown", "app_invalid", "plan_internal_error"] {
        let scene = scene().await;
        let ops = FakeOps::upgrades(ONE);
        ops.script().dry_set.push_back(Err(error(code)));
        let outcome = scene.run(&ops).await;
        assert_eq!(state(&outcome), (RunState::Failed, Some(code)));
        assert_eq!(outcome.event, failed(code));
        assert_eq!(scene.set(&[("crm", "1.1.0")]), None, "{code}");
        assert_eq!(ops.count("run_set"), 0, "{code}");
        upgrades_in_a_later_window(&scene, code).await;
    }
}

#[tokio::test]
async fn a_refusal_of_the_real_operation_is_transient() {
    for code in ["not_enough_memory", "path_conflict", "app_invalid", "package_setting_invalid", "server_error", "peer_missing"] {
        let scene = scene().await;
        let ops = FakeOps::upgrades(ONE);
        ops.script().run_set.push_back(Err(error(code)));
        let outcome = scene.run(&ops).await;
        assert_eq!(state(&outcome), (RunState::Failed, Some(code)));
        assert_eq!(outcome.event, failed(code));
        assert_eq!(result(&outcome)["wayBack"], Value::Null, "{code}");
        assert_eq!(scene.set(&[("crm", "1.1.0")]), None, "{code}");
        upgrades_in_a_later_window(&scene, code).await;
    }
}

#[tokio::test]
async fn a_refused_dry_run_of_one_package_leaves_it_out() {
    for code in ["peer_conflict", "data_loss_needs_permission"] {
        let scene = scene().await;
        let ops = FakeOps::upgrades(&[("crm", "1.0.0", "1.1.0"), ("gone", "1.0.0", "1.1.0")]);
        ops.script().dry_upgrade.insert("gone".to_string(), VecDeque::from([Err(error(code))]));
        let outcome = scene.run(&ops).await;
        assert_eq!(state(&outcome), (RunState::Done, None), "{code}");
        assert_eq!(outcome.event, ok());
        assert_eq!(result(&outcome)["packages"], moved());
        assert_eq!(result(&outcome)["leftOut"], json!([{"name": "gone", "from": "1.0.0", "reason": code}]));
        assert_eq!(scene.set(&[("crm", "1.1.0")]), Some(SetState::Done));
        assert!(ops.calls().contains(&"dry_set crm@=1.1.0".to_string()), "{:?}", ops.calls());
    }
}

#[tokio::test]
async fn two_attempts_of_one_window_run_one_time() {
    let scene = scene().await;
    let window = scene.window();
    let ops = FakeOps::upgrades(ONE);
    let (one, other) = tokio::join!(guarded(attempt(&scene.ctx, &ops, window)), guarded(attempt(&scene.ctx, &ops, window)));
    assert_eq!([one.is_some(), other.is_some()].into_iter().filter(|ran| *ran).count(), 1, "{one:?} {other:?}");
    assert_eq!((ops.count("candidates"), ops.count("run_set")), (1, 1));
}

#[tokio::test]
async fn an_unreachable_registry_is_transient() {
    let ops_of = |step: usize| {
        let ops = FakeOps::upgrades(ONE);
        match step {
            0 => ops.script().dry_upgrade.insert("crm".to_string(), VecDeque::from([Err(error("npm_fetch_failed"))])),
            1 => {
                ops.script().dry_set.push_back(Err(error("npm_fetch_failed")));
                None
            }
            _ => {
                ops.script().run_set.push_back(Err(error("npm_fetch_failed")));
                None
            }
        };
        ops
    };
    for step in 0..3 {
        let scene = scene().await;
        let outcome = scene.run(&ops_of(step)).await;
        assert_eq!(state(&outcome), (RunState::Failed, Some("npm_unreachable")), "step {step}");
        assert_eq!(outcome.event, failed("npm_unreachable"), "step {step}");
        assert_eq!(result(&outcome)["wayBack"], Value::Null, "step {step}");
        assert_eq!(scene.set(&[("crm", "1.1.0")]), None, "step {step}");
    }
}

#[tokio::test]
async fn a_busy_server_is_tried_every_five_minutes_until_the_window_ends() {
    let five = Duration::from_millis(u64::try_from(BUSY_RETRY_MS).expect("positive"));

    let free = scene().await;
    let ops = FakeOps::upgrades(ONE);
    ops.script().run_set.extend([Err(error("operation_running")), Err(error("seed_running"))]);
    let start = free.ctx.clock.now_ms();
    let (outcome, ()) = tokio::join!(free.run(&ops), async {
        guarded(free.clock.sleeping_until(start + BUSY_RETRY_MS)).await;
        assert_eq!(free.set(&[("crm", "1.1.0")]), None, "no set row while the attempt waits");
        free.clock.advance(five);
        guarded(free.clock.sleeping_until(start + 2 * BUSY_RETRY_MS)).await;
        free.clock.advance(five);
    });
    assert_eq!(state(&outcome), (RunState::Done, None));
    assert_eq!(ops.count("run_set"), 3);
    assert_eq!(free.set(&[("crm", "1.1.0")]), Some(SetState::Done));

    let closed = scene().await;
    let ops = FakeOps::upgrades(ONE);
    ops.script().run_set.extend([Err(error("operation_running")), Err(error("operation_running"))]);
    let start = closed.ctx.clock.now_ms();
    let end = start + BUSY_RETRY_MS + 60_000;
    let (ended, ()) = tokio::join!(guarded(attempt(&closed.ctx, &ops, (start, end))), async {
        guarded(closed.clock.sleeping_until(start + BUSY_RETRY_MS)).await;
        closed.clock.advance(five);
        guarded(closed.clock.sleeping_until(end)).await;
        closed.clock.advance(Duration::from_secs(60));
    });
    let outcome = closed.outcome(&ended.expect("an attempt"));
    assert_eq!(state(&outcome), (RunState::Failed, Some("window_closed")));
    assert_eq!(outcome.event, failed("window_closed"));
    assert_eq!(result(&outcome)["wayBack"], Value::Null);
    assert_eq!(ops.count("run_set"), 2);
    assert_eq!(closed.set(&[("crm", "1.1.0")]), None);
    assert_eq!(closed.window_state((start, end)), Some(SetState::Done));
}

#[tokio::test]
async fn a_busy_dry_run_is_tried_again() {
    let scene = scene().await;
    let ops = FakeOps::upgrades(ONE);
    ops.script().dry_upgrade.insert("crm".to_string(), VecDeque::from([Err(error("operation_running")), Ok(Some("1.1.0".to_string()))]));
    let start = scene.ctx.clock.now_ms();
    let (outcome, ()) = tokio::join!(scene.run(&ops), async {
        guarded(scene.clock.sleeping_until(start + BUSY_RETRY_MS)).await;
        assert_eq!(scene.set(&[("crm", "1.1.0")]), None, "no set row before the dry runs end");
        scene.clock.advance(Duration::from_millis(u64::try_from(BUSY_RETRY_MS).expect("positive")));
    });
    assert_eq!(state(&outcome), (RunState::Done, None));
    assert_eq!(ops.count("dry_upgrade"), 2);
    assert_eq!(ops.count("candidates"), 1);
}

#[tokio::test]
async fn a_changed_set_is_set_changed() {
    let scene = scene().await;
    let ops = FakeOps::upgrades(ONE);
    ops.script().run_set.push_back(Err(error("set_changed")));
    let outcome = scene.run(&ops).await;
    assert_eq!(state(&outcome), (RunState::Failed, Some("set_changed")));
    assert_eq!(outcome.event, failed("set_changed"));
    assert_eq!(result(&outcome)["wayBack"], Value::Null);
    assert_eq!(scene.set(&[("crm", "1.1.0")]), None, "not a failed set");
}

#[tokio::test]
async fn a_done_op_marks_the_set_done() {
    let scene = scene().await;
    let ops = FakeOps::upgrades(&[("crm", "1.0.0", "1.1.0"), ("abc", "2.0.0", "2.0.1")]);
    let outcome = scene.run(&ops).await;
    assert_eq!(state(&outcome), (RunState::Done, None));
    let packages = json!([{"name": "abc", "from": "2.0.0", "to": "2.0.1"}, {"name": "crm", "from": "1.0.0", "to": "1.1.0"}]);
    assert_eq!(result(&outcome), json!({"packages": packages, "operation": "op-up", "wayBack": null}));
    assert_eq!(outcome.run.links.package_op.as_deref(), Some("op-up"));
    assert_eq!(outcome.event, ok());
    assert_eq!(scene.set(&[("abc", "2.0.1"), ("crm", "1.1.0")]), Some(SetState::Done));
    let calls = ops.calls();
    assert!(calls.contains(&"dry_set abc@=2.0.1 crm@=1.1.0".to_string()), "{calls:?}");
    assert!(calls.contains(&"run_set abc@=2.0.1 crm@=1.1.0 expect abc=2.0.0 crm=1.0.0".to_string()), "{calls:?}");
}

#[tokio::test]
async fn a_failed_op_needs_no_way_back() {
    let scene = scene().await;
    let ops = FakeOps::upgrades(ONE);
    ops.script().wait_end.push_back(ended(OpState::Failed, Some("migrate_failed")));
    let outcome = scene.run(&ops).await;
    assert_eq!(state(&outcome), (RunState::Failed, Some("migrate_failed")));
    assert_eq!(result(&outcome)["wayBack"], json!({"kind": "notNeeded"}));
    assert_eq!(outcome.event, failed("migrate_failed"));
    assert_eq!(scene.set(&[("crm", "1.1.0")]), Some(SetState::Failed));
    assert_eq!(ops.count("dry_downgrade"), 0);
}

fn swap_failed(ops: &FakeOps) {
    ops.script().wait_end.push_back(ended(OpState::DoneWithErrors, Some("swap_failed")));
}

#[tokio::test]
async fn a_swap_failure_downgrades() {
    let scene = scene().await;
    let ops = FakeOps::upgrades(&[("crm", "1.0.0", "1.1.0"), ("abc", "2.0.0", "2.0.1")]);
    swap_failed(&ops);
    let outcome = scene.run(&ops).await;
    assert_eq!(state(&outcome), (RunState::DoneWithErrors, Some("swap_failed")));
    assert_eq!(result(&outcome)["wayBack"], json!({"kind": "downgraded", "operation": "op-down"}));
    assert_eq!(result(&outcome)["operation"], json!("op-up"));
    assert_eq!(outcome.event, failed("swap_failed"));
    assert_eq!(scene.set(&[("abc", "2.0.1"), ("crm", "1.1.0")]), Some(SetState::Failed));
    let calls = ops.calls();
    assert!(calls.contains(&"dry_downgrade abc@=2.0.0 crm@=1.0.0".to_string()), "{calls:?}");
    assert!(calls.contains(&"run_downgrade abc@=2.0.0 crm@=1.0.0".to_string()), "{calls:?}");
}

#[tokio::test]
async fn a_refused_downgrade_is_manual() {
    // A refused dry run, a refused start, and a downgrade that fails.
    let cases = [("down_needs_permission", 0), ("set_changed", 1), ("migrate_failed", 2)];
    for (code, step) in cases {
        let scene = scene().await;
        let ops = FakeOps::upgrades(ONE);
        swap_failed(&ops);
        match step {
            0 => ops.script().dry_downgrade.push_back(Err(error(code))),
            1 => ops.script().run_downgrade.push_back(Err(error(code))),
            _ => ops.script().wait_end.push_back(ended(OpState::Failed, Some(code))),
        }
        let outcome = scene.run(&ops).await;
        assert_eq!(state(&outcome), (RunState::Failed, Some("swap_failed")), "{code}");
        assert_eq!(result(&outcome)["wayBack"], json!({"kind": "manual", "code": code, "preMigrationSet": "set-1"}));
        assert_eq!(outcome.event, failed("swap_failed"));
        assert_eq!(scene.set(&[("crm", "1.1.0")]), Some(SetState::Failed));
    }
}

/// The one fetch code of a run is `npm_unreachable`, in the way back too.
#[tokio::test]
async fn a_downgrade_with_no_registry_is_manual_with_npm_unreachable() {
    for step in 0..3 {
        let scene = scene().await;
        let ops = FakeOps::upgrades(ONE);
        swap_failed(&ops);
        match step {
            0 => ops.script().dry_downgrade.push_back(Err(error("npm_fetch_failed"))),
            1 => ops.script().run_downgrade.push_back(Err(error("npm_fetch_failed"))),
            _ => ops.script().wait_end.push_back(ended(OpState::Failed, Some("npm_fetch_failed"))),
        }
        let outcome = scene.run(&ops).await;
        let way_back = json!({"kind": "manual", "code": "npm_unreachable", "preMigrationSet": "set-1"});
        assert_eq!(result(&outcome)["wayBack"], way_back, "step {step}");
    }
}

#[tokio::test]
async fn another_done_with_errors_runs_no_way_back() {
    let scene = scene().await;
    let ops = FakeOps::upgrades(ONE);
    ops.script().wait_end.push_back(ended(OpState::DoneWithErrors, Some("release_failed")));
    let outcome = scene.run(&ops).await;
    assert_eq!(state(&outcome), (RunState::DoneWithErrors, Some("release_failed")));
    assert_eq!(result(&outcome)["wayBack"], json!({"kind": "notRun", "code": "release_failed"}));
    assert_eq!(outcome.event, ("ok".to_string(), Some("release_failed".to_string())));
    assert_eq!(scene.set(&[("crm", "1.1.0")]), Some(SetState::Done));
    assert_eq!(ops.count("dry_downgrade"), 0);
}

#[tokio::test]
async fn an_end_that_was_not_written_is_a_manual_way_back() {
    let scene = scene().await;
    let ops = FakeOps::upgrades(ONE);
    ops.script().wait_end.push_back(Err(error("operation_end_unrecorded")));
    let outcome = scene.run(&ops).await;
    assert_eq!(state(&outcome), (RunState::Failed, Some("operation_end_unrecorded")));
    let way_back = json!({"kind": "manual", "code": "operation_end_unrecorded", "preMigrationSet": null});
    assert_eq!(result(&outcome)["wayBack"], way_back);
    assert_eq!(scene.set(&[("crm", "1.1.0")]), Some(SetState::Failed));
}

#[tokio::test]
async fn a_stop_leaves_the_attempt_for_the_next_start() {
    let scene = scene().await;
    let ops = FakeOps::upgrades(ONE);
    ops.script().wait_end.push_back(Err(error("unavailable_here")));
    let window = scene.window();
    let end = guarded(attempt(&scene.ctx, &ops, window)).await.expect("an attempt");
    let run = scene.ctx.database.run(&end.run).expect("the read").expect("the run");
    assert_eq!(run.state, RunState::Running);
    assert_eq!(scene.set(&[("crm", "1.1.0")]), Some(SetState::Attempting));
    assert_eq!(scene.window_state(window), Some(SetState::Attempting));
    assert!(scene.jobs().is_empty());
    mark_at_start(&scene.ctx).expect("the start");
    let outcome = scene.outcome(&AttemptEnd { run: end.run, state: RunState::Interrupted, code: Some("interrupted".to_string()) });
    assert_eq!(result(&outcome)["packages"], moved());
    assert_eq!(scene.set(&[("crm", "1.1.0")]), Some(SetState::Failed));
    assert_eq!(scene.window_state(window), Some(SetState::Done));
}

#[tokio::test]
async fn a_major_move_is_left_out() {
    let scene = scene().await;
    let ops =
        FakeOps::upgrades(&[("a", "1.0.0", "2.0.0"), ("b", "0.1.0", "0.2.0"), ("c", "1.0.0", "1.1.0-beta.1"), ("d", "1.0.0", "1.1.0")]);
    let outcome = scene.run(&ops).await;
    assert_eq!(state(&outcome), (RunState::Done, None));
    assert_eq!(result(&outcome)["packages"], json!([{"name": "d", "from": "1.0.0", "to": "1.1.0"}]));
    let left = json!([
        {"name": "a", "from": "1.0.0", "to": "2.0.0", "reason": "major"},
        {"name": "b", "from": "0.1.0", "to": "0.2.0", "reason": "major"},
        {"name": "c", "from": "1.0.0", "to": "1.1.0-beta.1", "reason": "major"},
    ]);
    assert_eq!(result(&outcome)["leftOut"], left);
    assert!(ops.calls().contains(&"dry_set d@=1.1.0".to_string()), "{:?}", ops.calls());
}

#[tokio::test]
async fn a_package_with_no_version_is_left_out() {
    for code in ["npm_not_found", "npm_no_version"] {
        let scene = scene().await;
        let ops = FakeOps::upgrades(&[("crm", "1.0.0", "1.1.0"), ("gone", "1.0.0", "1.1.0")]);
        ops.script().dry_upgrade.insert("gone".to_string(), VecDeque::from([Err(error(code))]));
        let outcome = scene.run(&ops).await;
        assert_eq!(state(&outcome), (RunState::Done, None));
        assert_eq!(result(&outcome)["packages"], moved());
        assert_eq!(result(&outcome)["leftOut"], json!([{"name": "gone", "from": "1.0.0", "reason": code}]));
        assert_eq!(scene.set(&[("crm", "1.1.0")]), Some(SetState::Done));
    }
}

#[tokio::test]
async fn a_window_with_its_row_runs_no_attempt() {
    let scene = scene().await;
    let window = scene.window();
    scene.ctx.database.upgrade_put(&window_key(window.0), SetState::Done, None).expect("the window");
    let ops = FakeOps::upgrades(ONE);
    assert!(guarded(attempt(&scene.ctx, &ops, window)).await.is_none());
    assert!(ops.calls().is_empty(), "{:?}", ops.calls());
    let runs = scene
        .ctx
        .database
        .auth_read(|conn| conn.query_row("SELECT count(*) FROM _operator_runs", [], |row| row.get::<_, i64>(0)))
        .expect("the runs");
    assert_eq!(runs, 0);
}

/// A run that a stop left in the middle of its operation `op`, with the set attempting.
fn cut_attempt(scene: &Scene) -> (String, String) {
    let database = &scene.ctx.database;
    let new = NewRun {
        group: "packages".to_string(),
        function: "auto_upgrade".to_string(),
        actor: "system".to_string(),
        credential: RunCredential::System,
        state: RunState::Running,
        links: RunLinks::default(),
    };
    let run = scene.ctx.board.begin(database, new).expect("the run").id;
    let op = database.op_begin("upgrade", &json!({}), "system").expect("the op");
    database.op_backup(&op, &json!({"root": "r", "set": "S"})).expect("the backup");
    let change = ferrobase_data::operator_runs::RunChange {
        links: Some(RunLinks { package_op: Some(op.clone()), backup_set: None }),
        result: Some(json!({"packages": moved(), "operation": null, "wayBack": null})),
        ..Default::default()
    };
    scene.ctx.board.change(database, &run, change).expect("the change");
    database.upgrade_put("crm@1.1.0", SetState::Attempting, Some(&run)).expect("the set");
    (run, op)
}

#[tokio::test]
async fn the_start_marks_an_attempting_set() {
    let scene = scene().await;
    let (run, op) = cut_attempt(&scene);
    mark_at_start(&scene.ctx).expect("the start");
    assert_eq!(scene.set(&[("crm", "1.1.0")]), Some(SetState::Failed));
    let end = AttemptEnd { run, state: RunState::Interrupted, code: Some("interrupted".to_string()) };
    let outcome = scene.outcome(&end);
    let expected = json!({"packages": moved(), "operation": op, "wayBack": {"kind": "manual", "preMigrationSet": "S"}});
    assert_eq!(result(&outcome), expected);
    assert_eq!(outcome.event, failed("interrupted"));
    assert_eq!(outcome.job["state"], json!("interrupted"));
    // A second start marks nothing.
    mark_at_start(&scene.ctx).expect("the start");
    assert_eq!(scene.jobs().len(), 1);
}

#[tokio::test]
async fn a_job_of_a_package_that_is_not_installed_is_not_enqueued() {
    let mut scene = scene().await;
    scene.ctx.installed = Arc::new(BTreeSet::new);
    let window = scene.window();
    let ops = FakeOps::default();
    let (captured, end) = capture_async(guarded(attempt(&scene.ctx, &ops, window))).await;
    assert_eq!(end.expect("an attempt").state, RunState::Done);
    let warns: Vec<_> = captured.events.iter().filter(|event| event.field("event") == Some("auto_upgrade_job_skipped")).collect();
    assert_eq!(warns.len(), 1, "{:?}", captured.events);
    assert_eq!(warns[0].level, tracing::Level::WARN);
    assert!(scene.jobs().is_empty());
}

const SHA: &str = "1111111111111111111111111111111111111111";
/// The commit that the dry run of the set picks.
const NEXT_SHA: &str = "2222222222222222222222222222222222222222";

fn git(semver: bool, moving: bool) -> GitCandidate {
    GitCandidate { semver, moving, unparsable: false, sha: SHA.to_string() }
}

/// A stored ref that does not parse is left out with its own reason and a warn line that holds no ref text; no dry run
/// asks for it.
#[tokio::test]
async fn an_unparsable_ref_is_left_out_with_a_warn_line() {
    let scene = scene().await;
    let ops = FakeOps::upgrades(ONE);
    ops.git_package("odd", "1.0.0", GitCandidate { unparsable: true, ..git(false, false) }, "1.1.0");
    let window = scene.window();
    let (captured, end) = capture_async(guarded(attempt(&scene.ctx, &ops, window))).await;
    let outcome = scene.outcome(&end.expect("an attempt"));
    assert_eq!(state(&outcome), (RunState::Done, None));
    assert_eq!(result(&outcome)["leftOut"], json!([{"name": "odd", "from": "1.0.0", "reason": "git_ref_unparsable"}]));
    assert_eq!(ops.count("dry_upgrade odd"), 0, "{:?}", ops.calls());
    let warns: Vec<_> = captured.events.iter().filter(|event| event.field("event") == Some("auto_upgrade_git_ref_unparsable")).collect();
    assert_eq!(warns.len(), 1, "{:?}", captured.events);
    assert_eq!((warns[0].level, warns[0].field("package")), (tracing::Level::WARN, Some("odd")));
}

/// U3: a package from git on a branch is left out with `git_moving_ref`; one on a tag or a commit has no new version. No
/// dry run asks for either.
#[tokio::test]
async fn a_branch_package_is_left_out() {
    let scene = scene().await;
    let ops = FakeOps::upgrades(ONE);
    ops.git_package("branch", "1.0.0", git(false, true), "1.1.0");
    ops.git_package("pinned", "1.0.0", git(false, false), "1.1.0");
    let outcome = scene.run(&ops).await;
    assert_eq!(state(&outcome), (RunState::Done, None));
    assert_eq!(result(&outcome)["packages"], moved());
    assert_eq!(result(&outcome)["leftOut"], json!([{"name": "branch", "from": "1.0.0", "reason": "git_moving_ref"}]));
    assert_eq!((ops.count("dry_upgrade branch"), ops.count("dry_upgrade pinned")), (0, 0), "{:?}", ops.calls());
    assert!(ops.calls().contains(&"dry_set crm@=1.1.0".to_string()), "{:?}", ops.calls());
}

/// R12: an equal version (of git: a new commit of the installed version) is never moved, of npm or of git.
#[tokio::test]
async fn an_equal_version_is_never_moved() {
    let scene = scene().await;
    let ops = FakeOps::upgrades(&[("crm", "1.0.0", "1.0.0")]);
    ops.git_package("lib", "2.0.0", git(true, false), "2.0.0");
    let outcome = scene.run(&ops).await;
    assert_eq!(state(&outcome), (RunState::Done, None));
    assert_eq!(result(&outcome), json!({"packages": [], "operation": null, "wayBack": null}));
    assert_eq!((ops.count("dry_set"), ops.count("run_set")), (0, 0), "{:?}", ops.calls());
}

/// The way back of a move of a package from git is a downgrade to its installed commit; of npm to its installed version.
#[tokio::test]
async fn the_way_back_of_a_git_move_names_its_sha() {
    let scene = scene().await;
    let ops = FakeOps::default();
    ops.git_package("crm", "1.0.0", git(true, false), "1.1.0");
    ops.script().dry_set_shas.insert("crm".to_string(), NEXT_SHA.to_string());
    swap_failed(&ops);
    let outcome = scene.run(&ops).await;
    assert_eq!(state(&outcome), (RunState::DoneWithErrors, Some("swap_failed")));
    assert_eq!(result(&outcome)["packages"], moved());
    assert_eq!(result(&outcome)["wayBack"], json!({"kind": "downgraded", "operation": "op-down"}));
    let calls = ops.calls();
    // The run expects the installed commit and the commit of the dry run of the set (M3).
    assert!(calls.contains(&format!("run_set crm@=1.1.0 expect crm=1.0.0#{SHA}>{NEXT_SHA}")), "{calls:?}");
    assert!(calls.contains(&format!("dry_downgrade crm@{SHA}")), "{calls:?}");
    assert!(calls.contains(&format!("run_downgrade crm@{SHA}")), "{calls:?}");
}

#[test]
fn in_major_is_the_semver_rule() {
    let cases = [
        ("1.2.0", "1.9.0", true),
        ("1.0.0", "2.0.0", false),
        ("0.1.0", "0.1.5", true),
        ("0.1.0", "0.2.0", false),
        ("0.1.0", "1.1.0", false),
        ("0.0.1", "0.0.2", false),
        ("1.0.0", "1.1.0-beta.1", false),
        ("1.0.0-rc.1", "1.0.0", true),
        ("1.0.0", "not a version", false),
    ];
    for (from, to, expected) in cases {
        assert_eq!(in_major(from, to), expected, "{from} -> {to}");
    }
}
