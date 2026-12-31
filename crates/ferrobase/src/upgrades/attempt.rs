//! The attempt of an automatic upgrade in one window (lane D, G15; spec section 9, I6 to I9 and the outcome table).
//!
//! One attempt is one operator run of the group `packages`. It reads the operator packages from npm and from git, asks for
//! the new version of each, and moves them all in one operation. A move never changes the major version ([`in_major`]),
//! and never takes the installed version again. Of git, only a package of a `semver:` ref moves (U3, R12).
//!
//! The record of sets (`_operator_upgrades`) keeps an attempt from a second try: the window row is written before the
//! first step, and the set is `attempting` before the operation starts. A stop in the middle leaves `attempting` rows,
//! which [`mark_at_start`] ends.
//!
//! The operations are behind [`UpgradeOps`]. The attempt spawns each of their futures: the start of an operation must
//! not be dropped in the middle when the attempt is dropped. No lock is held across an `.await`.
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use ferrobase_auth::events::Source;
use ferrobase_auth::operator::OperatorEvent;
use ferrobase_auth::{Actor, Auth};
use ferrobase_data::operator_runs::{NewRun, RunChange, RunCredential, RunLinks, RunState};
use ferrobase_data::operator_upgrades::{SetState, set_key, window_key};
use ferrobase_data::package_ops::OpState;
use ferrobase_data::{Clock, Database, NewJob, Origin, WriteError};
use ferrobase_packages::version::PackageVersion;
use serde_json::{Value, json};

pub use crate::operation::request::Expected;
use crate::operator_http::RunBoard;
use crate::upgrade_settings::ResultJob;

/// The wait before a busy server is tried again.
pub const BUSY_RETRY_MS: i64 = 5 * 60 * 1000;

/// The codes of a `done_with_errors` operation after which the old versions are put back (I9). Each other such code
/// means that the new set serves.
pub const WAY_BACK_CODES: &[&str] = &["swap_failed"];

/// A future of [`UpgradeOps`]. It owns what it needs: the attempt spawns it.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// One operator package from npm or from git.
#[derive(Debug, Clone)]
pub struct Candidate {
    /// The name.
    pub name: String,
    /// The installed version.
    pub version: String,
    /// The stored ref of a package from git; `None` for a package from npm.
    pub git: Option<GitCandidate>,
}

/// What an attempt knows of the stored ref of a package from git (U3).
#[derive(Debug, Clone)]
pub struct GitCandidate {
    /// True when the stored ref is `semver:<range>`: the only git package that an attempt moves.
    pub semver: bool,
    /// True when the stored ref moves: the default branch or a branch. Such a package is left out (`git_moving_ref`).
    pub moving: bool,
    /// True when the stored ref does not parse (a damaged row, or a ref of a later grammar). Such a package is left out
    /// (`git_ref_unparsable`) with a warn line.
    pub unparsable: bool,
    /// The installed commit: the way back is a downgrade to it.
    pub sha: String,
}

/// A refusal or a failure of a call of [`UpgradeOps`].
#[derive(Debug, Clone)]
pub struct OpsError {
    /// The code, such as `operation_running`, `npm_fetch_failed` or a code of a plan.
    pub code: String,
}

impl OpsError {
    fn new(code: &str) -> OpsError {
        OpsError { code: code.to_string() }
    }
}

/// The end of an operation.
#[derive(Debug, Clone)]
pub struct OpEnd {
    /// The state.
    pub state: OpState,
    /// The error code, of a state with an error.
    pub code: Option<String>,
    /// The id of the `pre-migration` backup set of the operation, when it made one.
    pub backup_set: Option<String>,
}

/// The package operations of an attempt. A spec is `<name>@=<version>`; the way back of a package from git is
/// `<name>@<installed commit>`.
pub trait UpgradeOps: Send + Sync {
    /// Each operator package from npm or from git, with its installed version.
    fn candidates(&self) -> BoxFuture<Result<Vec<Candidate>, OpsError>>;
    /// The new version of the package `name` in its stored range, from a dry run; `None` (or the error
    /// `not_an_upgrade`) when there is none.
    fn dry_upgrade(&self, name: &str) -> BoxFuture<Result<Option<String>, OpsError>>;
    /// The dry run of the upgrade of the whole set, with no permission for data loss and no grant. Gives the commit
    /// that its plan picks for each package from git, by name.
    fn dry_set(&self, specs: &[String]) -> BoxFuture<Result<BTreeMap<String, String>, OpsError>>;
    /// Starts the upgrade, when each package of `expect` is still as it says, and its plan picks the commit that it
    /// names. Gives the id of the operation.
    fn run_set(&self, specs: &[String], expect: BTreeMap<String, Expected>) -> BoxFuture<Result<String, OpsError>>;
    /// The end of the operation `op`, an id of [`UpgradeOps::run_set`] or [`UpgradeOps::run_downgrade`].
    fn wait_end(&self, op: &str) -> BoxFuture<Result<OpEnd, OpsError>>;
    /// The dry run of the downgrade to `specs`, with no permission for data loss.
    fn dry_downgrade(&self, specs: &[String]) -> BoxFuture<Result<(), OpsError>>;
    /// Starts the downgrade. Gives the id of the operation.
    fn run_downgrade(&self, specs: &[String]) -> BoxFuture<Result<String, OpsError>>;
}

/// What an attempt works on.
#[derive(Clone)]
pub struct AttemptContext {
    /// The database.
    pub database: Arc<Database>,
    /// The auth service, which writes the event.
    pub auth: Arc<Auth>,
    /// The notifier of the runs.
    pub board: Arc<RunBoard>,
    /// The clock of the instance.
    pub clock: Arc<dyn Clock>,
    /// `upgrades.resultJob`.
    pub result_job: Option<ResultJob>,
    /// The names of the packages that are in the live set.
    pub installed: Arc<dyn Fn() -> BTreeSet<String> + Send + Sync>,
}

/// The end of an attempt.
#[derive(Debug, Clone)]
pub struct AttemptEnd {
    /// The run.
    pub run: String,
    /// The state of the run. `Interrupted` for a server that stops: the next start marks the run.
    pub state: RunState,
    /// The error of the run.
    pub code: Option<String>,
}

/// True when the move from `from` to `to` is one that an automatic upgrade makes (I7): the same major, for `0.x` the
/// same minor, for `0.0.x` the same patch, and `to` is no pre-release. False for a text that is not a version.
#[must_use]
pub fn in_major(from: &str, to: &str) -> bool {
    let (Some((from, _)), Some((to, false))) = (release_of(from), release_of(to)) else { return false };
    match (from, to) {
        ([0, 0, patch], [0, 0, other]) => patch == other,
        ([0, minor, _], [0, other, _]) => minor == other && minor != 0,
        ([major, ..], [other, ..]) => major == other,
    }
}

/// The three numbers of a version, and true for a pre-release.
fn release_of(text: &str) -> Option<([u64; 3], bool)> {
    let version = PackageVersion::parse(text).ok()?;
    let (core, pre) = match version.as_str().split_once('-') {
        Some((core, _)) => (core, true),
        None => (version.as_str(), false),
    };
    let mut numbers = core.split('.').map(|number| number.parse::<u64>().ok());
    Some(([numbers.next()??, numbers.next()??, numbers.next()??], pre))
}

/// One package that the attempt moves.
struct Move {
    name: String,
    from: String,
    to: String,
    /// The spec of the way back: `<name>@=<from>` of npm, `<name>@<installed commit>` of git.
    back: String,
    /// The installed commit of a package from git.
    from_sha: Option<String>,
}

/// The end of the steps of an attempt, before it is written.
struct End {
    state: RunState,
    code: Option<String>,
    /// False for an event with the outcome `failed`.
    ok: bool,
    operation: Option<String>,
    way_back: Value,
    skipped: bool,
    /// The last write of the record of the set.
    set: Option<SetWrite>,
}

/// The last write of the record of a set.
enum SetWrite {
    Put(SetState),
    Remove,
}

impl End {
    fn done() -> End {
        End { state: RunState::Done, code: None, ok: true, operation: None, way_back: Value::Null, skipped: false, set: None }
    }

    /// A run that failed with `code`, with no change of the record of the set.
    fn failed(code: &str) -> End {
        End { state: RunState::Failed, code: Some(run_code(code).to_string()), ok: false, ..End::done() }
    }

    fn with_set(self, state: SetState) -> End {
        End { set: Some(SetWrite::Put(state)), ..self }
    }

    /// The end as the error of a step. An end is large, so the error holds a box.
    fn stop<T>(self) -> Result<T, Box<End>> {
        Err(Box::new(self))
    }
}

/// The code of an operation as a run holds it: the one fetch code of the server is "the registry does not answer"
/// (ruling 20).
fn run_code(code: &str) -> &str {
    if code == "npm_fetch_failed" { "npm_unreachable" } else { code }
}

/// What the steps know of the packages: the result of the run and the key of the set.
#[derive(Default)]
struct Plan {
    moves: Vec<Move>,
    left_out: Vec<Value>,
    key: Option<String>,
    /// The commit that the dry run of the set picked for each package from git: the run must pick it too.
    to_shas: BTreeMap<String, String>,
}

impl Plan {
    fn result(&self, operation: Option<&str>, way_back: &Value, skipped: bool) -> Value {
        let packages: Vec<Value> = self.moves.iter().map(|one| json!({"name": one.name, "from": one.from, "to": one.to})).collect();
        let mut result = json!({"packages": packages, "operation": operation, "wayBack": way_back});
        if !self.left_out.is_empty() {
            result["leftOut"] = Value::from(self.left_out.clone());
        }
        if skipped {
            result["skipped"] = Value::from("set_failed_before");
        }
        result
    }
}

/// A server that is busy with another operation: tried again (ruling 34).
fn busy(code: &str) -> bool {
    matches!(code, "operation_running" | "seed_running")
}

/// An error of the dry run of one package that says nothing about the package, so no other package can be asked.
fn not_of_the_set(code: &str) -> bool {
    busy(code) || matches!(code, "npm_fetch_failed" | "set_changed" | "unavailable_here" | "storage")
}

/// The refusals of the plan that judge the set itself. Only one of these, from the dry run of the set, marks it
/// `refused`. Each other error can pass with no change of the set (memory, paths, the server's settings, a step that did
/// not end), so the next window tries the set again.
const PLAN_CODES: &[&str] = &[
    // The changes against the installed packages.
    "invalid_version",
    "not_an_upgrade",
    "package_installed",
    "package_not_installed",
    "package_origin_app",
    "package_required_by",
    "package_twice",
    "rust_version_fixed",
    // The set of packages and their peers.
    "dependency_cycle",
    "no_solution",
    "package_name_reserved_by_binary",
    "package_name_taken",
    "peer_conflict",
    "peer_missing",
    // The npm packages.
    "npm_case_conflict",
    "npm_dependency_is_package",
    "npm_metadata",
    "npm_name_mismatch",
    "npm_no_version",
    "npm_not_found",
    "npm_peer_conflict",
    "npm_range_missing",
    "npm_platform",
    "npm_too_large",
    // The manifests.
    "manifest_field",
    "manifest_invalid",
    "manifest_name",
    "manifest_peer_sources",
    "manifest_peers",
    // The permissions of the owner.
    "data_loss_needs_permission",
    "grant_missing",
    "grant_not_asked",
    "manifest_capability",
    // The migration files.
    "app_file_refused",
    "applied_missing",
    "bad_name",
    "changed_checksum",
    "duplicate",
    "gap",
    "irreversible_migration",
    "needs_data_step",
    "not_utf8",
    "out_of_order",
    "parse",
];

/// The server stops: nothing more is written, and the next start ends the attempt.
const STOPPING: &str = "unavailable_here";

/// Runs `future` in its own task, which goes on when the attempt is dropped.
async fn spawned<T: Send + 'static>(future: BoxFuture<Result<T, OpsError>>) -> Result<T, OpsError> {
    ferrobase_log::spawn(future).await.unwrap_or_else(|error| {
        tracing::error!(event = "auto_upgrade_task_failed", %error, "auto_upgrade_task_failed: a step of an upgrade did not end");
        Err(OpsError::new("server_error"))
    })
}

fn write_failed(what: &str, error: &dyn std::fmt::Display) {
    tracing::error!(event = "auto_upgrade_write_failed", what, %error, "auto_upgrade_write_failed: {what} cannot be written");
}

/// Runs `work`, which reads or writes the database, on a blocking thread.
async fn blocking<T: Send + 'static>(ctx: &AttemptContext, work: impl FnOnce(&AttemptContext) -> T + Send + 'static) -> Option<T> {
    let ctx = ctx.clone();
    ferrobase_log::spawn_blocking(move || work(&ctx)).await.inspect_err(|error| write_failed("a step of the record", error)).ok()
}

/// Claims the window that starts at `start` and begins the run. `None` when the window has its row.
fn begin(ctx: &AttemptContext, start: i64) -> Option<String> {
    let window = window_key(start);
    match ctx.database.upgrade_claim(&window) {
        Ok(true) => {}
        Ok(false) => return None,
        Err(error) => {
            write_failed("the window", &error);
            return None;
        }
    }
    let new = NewRun {
        group: "packages".to_string(),
        function: "auto_upgrade".to_string(),
        actor: "system".to_string(),
        credential: RunCredential::System,
        state: RunState::Running,
        links: RunLinks::default(),
    };
    let run = ctx.board.begin(&ctx.database, new).map(|row| row.id).inspect_err(|error| write_failed("the run", error));
    let ended = match &run {
        Ok(run) => ctx.database.upgrade_put(&window, SetState::Attempting, Some(run)),
        Err(_) => ctx.database.upgrade_put(&window, SetState::Done, None),
    };
    if let Err(error) = ended {
        write_failed("the window", &error);
    }
    run.ok()
}

/// Ends the run, writes its event and enqueues the result job. A write that fails is one `error` line; the others
/// still run.
fn report(ctx: &AttemptContext, run: &str, state: RunState, code: Option<&str>, ok: bool, result: &Value) {
    let change = RunChange { state: Some(state), error: code.map(str::to_string), result: Some(result.clone()), ..RunChange::default() };
    if let Err(error) = ctx.board.change(&ctx.database, run, change) {
        write_failed("the end of the run", &error);
    }
    let mut extra = json!({"runId": run});
    if let Some(reason) = code.or_else(|| result["skipped"].as_str()) {
        extra["reason"] = Value::from(reason);
    }
    let source = Source::default();
    let event = OperatorEvent {
        at: ctx.clock.now_ms(),
        actor: &Actor::System,
        source: &source,
        group: "packages",
        function: Some("auto_upgrade"),
        outcome: if ok { "ok" } else { "failed" },
        extra,
    };
    if let Err(error) = ctx.auth.operator_event("operator.packages.auto_upgrade", event) {
        write_failed("the event", &error.message);
    }
    let Some(job) = &ctx.result_job else { return };
    if !(ctx.installed)().contains(&job.package) {
        tracing::warn!(
            event = "auto_upgrade_job_skipped",
            package = %job.package,
            job = %job.job,
            "auto_upgrade_job_skipped: the package of upgrades.resultJob is not installed"
        );
        return;
    }
    let payload =
        json!({"runId": run, "state": state.as_str(), "code": code, "packages": result["packages"], "wayBack": result["wayBack"]});
    let new = NewJob {
        package: job.package.clone(),
        name: job.job.clone(),
        payload: payload.to_string(),
        key: Some(format!("auto_upgrade:{run}")),
        delay_ms: 0,
    };
    if let Err(error) = ctx.database.enqueue_job(&Origin::new(String::new(), None), new, None) {
        tracing::warn!(event = "auto_upgrade_job_failed", %error.message, "auto_upgrade_job_failed: the result job is not enqueued");
    }
}

/// Writes the end of an attempt. The record of the set is after the report: a stop between them leaves the set
/// `attempting`, so the next start marks it `failed`.
fn finish(ctx: &AttemptContext, run: &str, window: i64, plan: &Plan, end: &End) {
    let result = plan.result(end.operation.as_deref(), &end.way_back, end.skipped);
    report(ctx, run, end.state, end.code.as_deref(), end.ok, &result);
    if let (Some(key), Some(set)) = (&plan.key, &end.set) {
        let written = match set {
            SetWrite::Put(state) => ctx.database.upgrade_put(key, *state, Some(run)),
            SetWrite::Remove => ctx.database.upgrade_remove(key).map(drop),
        };
        if let Err(error) = written {
            write_failed("the set", &error);
        }
    }
    if let Err(error) = ctx.database.upgrade_put(&window_key(window), SetState::Done, Some(run)) {
        write_failed("the window", &error);
    }
}

/// The steps of one attempt. Each gives `Err(end)` when the attempt ends there; an end of `None` is a server that stops.
struct Steps<'a> {
    ctx: &'a AttemptContext,
    ops: &'a dyn UpgradeOps,
    run: &'a str,
    window_end: i64,
}

impl Steps<'_> {
    /// The wait before a busy server is tried again; false when the window ends first.
    async fn pause(&self) -> bool {
        let now = self.ctx.clock.now_ms();
        if now >= self.window_end {
            return false;
        }
        self.ctx.clock.sleep_until(now.saturating_add(BUSY_RETRY_MS).min(self.window_end)).await;
        self.ctx.clock.now_ms() < self.window_end
    }

    /// The answer of `call`, tried again while the server is busy, until the window ends.
    async fn patient<T: Send + 'static>(&self, call: impl Fn() -> BoxFuture<Result<T, OpsError>> + Send) -> Result<T, OpsError> {
        loop {
            match spawned(call()).await {
                Err(error) if busy(&error.code) => {
                    if !self.pause().await {
                        return Err(OpsError::new("window_closed"));
                    }
                }
                answer => return answer,
            }
        }
    }

    /// Step 1: the packages that have a new version that the attempt may take.
    async fn candidates(&self, plan: &mut Plan) -> Result<(), Box<End>> {
        let candidates = self.patient(|| self.ops.candidates()).await.map_err(|error| Box::new(End::failed(&error.code)))?;
        for Candidate { name, version: from, git } in candidates {
            let from_sha = git.as_ref().map(|git| git.sha.clone());
            // U3: only a `semver:` ref of git moves. A branch runs code that no one reviewed, and a tag or a commit has no
            // new version.
            let back = match &git {
                None => format!("{name}@={from}"),
                Some(git) if git.semver => format!("{name}@{}", git.sha),
                Some(git) if git.unparsable => {
                    // The ref text is not in the line: a damaged row can hold any text.
                    tracing::warn!(
                        event = "auto_upgrade_git_ref_unparsable",
                        package = name.as_str(),
                        "auto_upgrade_git_ref_unparsable: the stored ref of a package from git does not parse; it is left out"
                    );
                    plan.left_out.push(json!({"name": name, "from": from, "reason": "git_ref_unparsable"}));
                    continue;
                }
                Some(git) => {
                    if git.moving {
                        plan.left_out.push(json!({"name": name, "from": from, "reason": "git_moving_ref"}));
                    }
                    continue;
                }
            };
            match self.patient(|| self.ops.dry_upgrade(&name)).await {
                // R12: an equal version is no move, also when it is a new commit of git.
                Ok(Some(to)) if to == from => {}
                Ok(Some(to)) if in_major(&from, &to) => plan.moves.push(Move { name, from, to, back, from_sha }),
                Ok(Some(to)) => plan.left_out.push(json!({"name": name, "from": from, "to": to, "reason": "major"})),
                Ok(None) => {}
                Err(error) if error.code == "not_an_upgrade" => {}
                // These say nothing about this package: no other package can be asked.
                Err(error) if not_of_the_set(&error.code) || matches!(error.code.as_str(), "window_closed" | "server_error") => {
                    return End::failed(&error.code).stop();
                }
                // A refusal of the plan of this package, or npm has no version of it: the others go on.
                Err(error) => plan.left_out.push(json!({"name": name, "from": from, "reason": error.code})),
            }
        }
        plan.moves.sort_by(|one, other| one.name.cmp(&other.name));
        Ok(())
    }

    /// Steps 2 and 3: the set was not tried before, and its plan is not refused.
    async fn check_set(&self, plan: &mut Plan, specs: &[String]) -> Result<(), Box<End>> {
        let packages: Vec<(String, String)> = plan.moves.iter().map(|one| (one.name.clone(), one.to.clone())).collect();
        let key = set_key(&packages);
        let of = key.clone();
        let recorded = blocking(self.ctx, move |ctx| ctx.database.upgrade_set(&of)).await;
        match recorded {
            Some(Ok(Some((SetState::Failed | SetState::Refused | SetState::Attempting, _)))) => {
                return End { skipped: true, ..End::done() }.stop();
            }
            Some(Ok(_)) => {}
            Some(Err(error)) => {
                tracing::error!(event = "auto_upgrade_read_failed", %error, "auto_upgrade_read_failed: the upgrade does not run");
                return End::failed("storage").stop();
            }
            None => return End::failed("server_error").stop(),
        }
        plan.key = Some(key);
        plan.to_shas = self.patient(|| self.ops.dry_set(specs)).await.map_err(|error| {
            let end = End::failed(&error.code);
            Box::new(if PLAN_CODES.contains(&error.code.as_str()) { end.with_set(SetState::Refused) } else { end })
        })?;
        Ok(())
    }

    /// Step 4: records the set `attempting`, then starts the upgrade. Gives the id of the operation.
    async fn start(&self, plan: &Plan, specs: &[String]) -> Result<String, Box<End>> {
        let Some(key) = plan.key.clone() else { return End::failed("server_error").stop() };
        // A move of the operator between the candidates and this start (another version, or another commit of the
        // version) is `set_changed`, so the way back never puts back a commit that the operator removed; a tag that
        // moved after the dry run is `set_changed` too.
        let expect: BTreeMap<String, Expected> = plan
            .moves
            .iter()
            .map(|one| {
                let expected =
                    Expected { version: one.from.clone(), sha: one.from_sha.clone(), to_sha: plan.to_shas.get(&one.name).cloned() };
                (one.name.clone(), expected)
            })
            .collect();
        // The run has the packages before the operation starts: the start after a stop reads them there.
        let result = plan.result(None, &Value::Null, false);
        loop {
            let (of, run, result) = (key.clone(), self.run.to_string(), result.clone());
            let recorded = blocking(self.ctx, move |ctx| {
                ctx.database.upgrade_put(&of, SetState::Attempting, Some(&run))?;
                ctx.board.change(&ctx.database, &run, RunChange { result: Some(result), ..RunChange::default() }).map(drop)
            })
            .await;
            if !matches!(recorded, Some(Ok(()))) {
                if let Some(Err(error)) = recorded {
                    write_failed("the set before the upgrade", &error);
                }
                return End { set: Some(SetWrite::Remove), ..End::failed("storage") }.stop();
            }
            match spawned(self.ops.run_set(specs, expect.clone())).await {
                Ok(op) => return Ok(op),
                Err(error) if busy(&error.code) => {
                    // Nothing started, so a stop in the wait must not leave a set that is never tried again.
                    let of = key.clone();
                    if let Some(Err(error)) = blocking(self.ctx, move |ctx| ctx.database.upgrade_remove(&of)).await {
                        write_failed("the set", &error);
                    }
                    if !self.pause().await {
                        return End::failed("window_closed").stop();
                    }
                }
                // Only the dry run of the set judges it. A refusal here can be of the moment, such as a short memory; the
                // dry run of the next window finds one that is of the set.
                Err(error) => return End { set: Some(SetWrite::Remove), ..End::failed(&error.code) }.stop(),
            }
        }
    }

    /// The id of the `pre-migration` set of the operation `op`, from its row.
    async fn pre_migration_set(&self, op: &str) -> Option<String> {
        let op = op.to_string();
        blocking(self.ctx, move |ctx| pre_migration_set(&ctx.database, &op)).await.flatten()
    }

    /// Step 5: the end of the upgrade `op`. `None` when the server stops.
    async fn end_of(&self, plan: &Plan, op: &str) -> Option<End> {
        let end = match spawned(self.ops.wait_end(op)).await {
            Ok(end) => end,
            Err(error) if error.code == STOPPING => return None,
            Err(error) => return Some(self.unknown_end(op, &error.code).await),
        };
        let code = end.code.as_deref();
        Some(match end.state {
            OpState::Done => End::done().with_set(SetState::Done),
            OpState::Failed | OpState::Interrupted => {
                let way_back = json!({"kind": "notNeeded"});
                End { way_back, ..End::failed(code.unwrap_or("interrupted")) }.with_set(SetState::Failed)
            }
            OpState::DoneWithErrors => {
                let code = code.unwrap_or("done_with_errors");
                let with_errors = End { state: RunState::DoneWithErrors, code: Some(code.to_string()), ..End::done() };
                if !WAY_BACK_CODES.contains(&code) {
                    let way_back = json!({"kind": "notRun", "code": code});
                    return Some(End { way_back, ..with_errors }.with_set(SetState::Done));
                }
                match self.way_back(plan).await? {
                    Ok(operation) => {
                        let way_back = json!({"kind": "downgraded", "operation": operation});
                        End { way_back, ok: false, ..with_errors }.with_set(SetState::Failed)
                    }
                    Err(refused) => {
                        let way_back = json!({"kind": "manual", "code": refused, "preMigrationSet": end.backup_set});
                        End { way_back, ..End::failed(code) }.with_set(SetState::Failed)
                    }
                }
            }
            OpState::Planned | OpState::Running => self.unknown_end(op, "operation_end_unrecorded").await,
        })
    }

    /// The upgrade `op` whose end is not known: the set is not tried again, and the operator looks.
    async fn unknown_end(&self, op: &str, code: &str) -> End {
        let way_back = json!({"kind": "manual", "code": code, "preMigrationSet": self.pre_migration_set(op).await});
        End { way_back, ..End::failed(code) }.with_set(SetState::Failed)
    }

    /// The way back (I9): one downgrade of the whole set, with no data loss, tried one time. Gives its operation, or the
    /// code that stopped it; `None` when the server stops.
    async fn way_back(&self, plan: &Plan) -> Option<Result<String, String>> {
        let specs: Vec<String> = plan.moves.iter().map(|one| one.back.clone()).collect();
        let started = match self.patient(|| self.ops.dry_downgrade(&specs)).await {
            Ok(()) => self.patient(|| self.ops.run_downgrade(&specs)).await,
            Err(error) => Err(error),
        };
        let ended = match started {
            Ok(op) => spawned(self.ops.wait_end(&op)).await.map(|end| (op, end)),
            Err(error) => Err(error),
        };
        match ended {
            Ok((op, end)) if end.state == OpState::Done => Some(Ok(op)),
            Ok((_, end)) => Some(Err(run_code(&end.code.unwrap_or_else(|| end.state.as_str().to_string())).to_string())),
            Err(error) if error.code == STOPPING => None,
            Err(error) => Some(Err(run_code(&error.code).to_string())),
        }
    }

    /// The attempt after its run began. `None` when the server stops.
    async fn run(&self, plan: &mut Plan) -> Option<End> {
        if let Err(end) = self.candidates(plan).await {
            return Some(*end);
        }
        if plan.moves.is_empty() {
            return Some(End::done());
        }
        let specs: Vec<String> = plan.moves.iter().map(|one| format!("{}@={}", one.name, one.to)).collect();
        if let Err(end) = self.check_set(plan, &specs).await {
            return Some(*end);
        }
        let op = match self.start(plan, &specs).await {
            Ok(op) => op,
            Err(end) => return Some(*end),
        };
        let (run, linked) = (self.run.to_string(), op.clone());
        let change = blocking(self.ctx, move |ctx| {
            let links = RunLinks { package_op: Some(linked), backup_set: None };
            ctx.board.change(&ctx.database, &run, RunChange { links: Some(links), ..RunChange::default() }).map(drop)
        })
        .await;
        if let Some(Err(error)) = change {
            write_failed("the operation of the run", &error);
        }
        let end = self.end_of(plan, &op).await?;
        Some(End { operation: Some(op), ..end })
    }
}

/// Runs the attempt of the window `(start, end)`, in milliseconds. `None` when the window has its row, so no run is
/// begun (ruling 21); also when the record cannot be read or the run cannot begin, with one `error` line.
pub async fn attempt(ctx: &AttemptContext, ops: &dyn UpgradeOps, window: (i64, i64)) -> Option<AttemptEnd> {
    let (start, window_end) = window;
    let run = blocking(ctx, move |ctx| begin(ctx, start)).await??;
    let steps = Steps { ctx, ops, run: &run, window_end };
    let mut plan = Plan::default();
    let Some(end) = steps.run(&mut plan).await else {
        return Some(AttemptEnd { run, state: RunState::Interrupted, code: Some("interrupted".to_string()) });
    };
    let ended = AttemptEnd { run: run.clone(), state: end.state, code: end.code.clone() };
    blocking(ctx, move |ctx| finish(ctx, &run, start, &plan, &end)).await;
    Some(ended)
}

fn pre_migration_set(database: &Database, op: &str) -> Option<String> {
    let row = database
        .op(op)
        .inspect_err(|error| tracing::error!(event = "auto_upgrade_read_failed", %error, "auto_upgrade_read_failed"))
        .ok()??;
    row.backup?.get("set")?.as_str().map(str::to_string)
}

/// Ends the attempts that a stop cut (ruling 22): each `attempting` set becomes `failed`, and its run ends
/// `interrupted` with a manual way back, its event and the result job. The start calls it before it marks the other
/// runs. A read-only app takes no write: that is one `warn` line, and the next start marks them.
///
/// # Errors
///
/// Each other error of the write of the sets or of the read of a run.
pub fn mark_at_start(ctx: &AttemptContext) -> Result<(), WriteError> {
    let sets = match ctx.database.upgrades_at_start() {
        Ok(sets) => sets,
        Err(WriteError::ReadOnly) => {
            tracing::warn!(
                event = "auto_upgrades_not_marked",
                "auto_upgrades_not_marked: the app is read-only: the upgrades that a stop cut are marked at the next start"
            );
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    for (set, run) in sets {
        tracing::warn!(event = "auto_upgrade_interrupted", set, "auto_upgrade_interrupted: a stop cut an automatic upgrade");
        let Some(run) = run else { continue };
        let row = ctx.database.run(&run).map_err(|error| WriteError::Storage(error.to_string()))?;
        // An ended run has its report already.
        let Some(row) = row.filter(|row| row.state.is_active()) else { continue };
        let op = row.links.package_op;
        let pre_migration = op.as_deref().and_then(|op| pre_migration_set(&ctx.database, op));
        let mut result = row.result.unwrap_or_else(|| json!({"packages": []}));
        result["operation"] = json!(op);
        result["wayBack"] = json!({"kind": "manual", "preMigrationSet": pre_migration});
        report(ctx, &run, RunState::Interrupted, Some("interrupted"), false, &result);
    }
    Ok(())
}
