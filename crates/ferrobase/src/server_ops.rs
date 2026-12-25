//! The extra control ops of the server (plan 1e-7, ruling 20): the backup ops of 1e-6 and the push ops, in one hook, because
//! the hook of an auth service is set one time.
//!
//! No answer holds a device token, a title, a body or a data value. A refusal of the push service has its fixed code and
//! text (`rate_limited` is 429, any other 400).
use std::sync::{Arc, PoisonError, Weak};

use anyhow::bail;
use ferrobase_auth::control::{ExtraFuture, ExtraOps};
use ferrobase_auth::{Actor, Auth, AuthError};
use ferrobase_config::{Layers, Registry};
use ferrobase_data::Database;
use ferrobase_js::push::{AppPushRefusal, AppPushRequest, AppPushTarget};
use ferrobase_js::{EngineCounts, Pool};
use serde_json::{Map, Value, json};

use crate::backend::BackendInputs;
use crate::backup_service::{BackupOps, BackupService};
use crate::push_service::PushService;
use crate::rust_runtime::PackageState;
use crate::seed_run::{LiveHandles, LiveWeak, RunKind, SeedRun, run_seeds};
use crate::server_code_settings::ServerCodeSettings;

/// The title of `push.test` when the caller gives none.
const TEST_TITLE: &str = "Test";
/// The text of `push.test` when the caller gives none.
const TEST_BODY: &str = "A test push from ferrobase";

/// The extra ops of the server (ruling 20): the backup ops when a backup service runs, the push ops when a push service
/// runs. An op whose service is not here is `unknown_op`.
pub struct ServerOps {
    /// The backup service of `serve`.
    pub backup: Option<Arc<BackupService>>,
    /// The push service of the backend.
    pub push: Option<Arc<PushService>>,
    /// The installed packages with the state of the Rust ones, for `package.list`.
    pub packages: Option<PackageList>,
    /// What the op `seed.run` needs of the running backend (ruling 29).
    pub seed: Option<Arc<LiveSeed>>,
    /// The package operations of `serve` (plan 4c, ruling 25); `dev` and `test-server` have none (ruling 27), so their
    /// `package.*` ops are `unknown_op`.
    pub(crate) operations: Option<Arc<crate::operation::live::Operations>>,
}

/// What a backend starts the op `seed.run` with: the inputs it runs with, the layers of its start (the settings `seed.*`
/// are read at each op, as they stand in the start), the operator's server-code settings, and the engine counts of the
/// start, which the seed pool gets.
pub(crate) struct SeedSetup {
    inputs: Arc<BackendInputs>,
    layers: Layers,
    registry: Registry,
    server_code: ServerCodeSettings,
    counts: Arc<EngineCounts>,
    /// The test seam `--test-hold-seed`.
    #[cfg(feature = "test-support")]
    hold: bool,
}

impl SeedSetup {
    pub(crate) fn new(
        inputs: Arc<BackendInputs>,
        layers: Layers,
        registry: Registry,
        server_code: ServerCodeSettings,
        counts: Arc<EngineCounts>,
    ) -> SeedSetup {
        SeedSetup {
            inputs,
            layers,
            registry,
            server_code,
            counts,
            #[cfg(feature = "test-support")]
            hold: false,
        }
    }

    /// `--test-hold-seed`: a run waits for a line on stdin after it took the lock of the run.
    #[cfg(feature = "test-support")]
    pub(crate) fn with_hold(mut self, hold: bool) -> SeedSetup {
        self.hold = hold;
        self
    }
}

/// The one-run mutex of a backend (plan 4d; plan 4c, ruling 2) and the label of its holder. A seed run, a package
/// operation and a `SIGHUP` reload of `serve` hold it; `dev` holds the mutex for a restart of its backend. The label is a
/// value of the instance, set when the guard is taken and cleared when it drops: a refusal names the holder.
#[derive(Clone)]
pub(crate) struct OneRun {
    mutex: Arc<tokio::sync::Mutex<()>>,
    holder: Arc<std::sync::Mutex<Option<&'static str>>>,
}

/// The label of a seed run.
pub(crate) const HOLDER_SEED: &str = "seed";
/// The label of a package operation.
pub(crate) const HOLDER_OPERATION: &str = "operation";
/// The label of a `SIGHUP` reload.
pub(crate) const HOLDER_RELOAD: &str = "reload";

/// The guard of [`OneRun`]: its drop lets the mutex go and clears the label.
pub(crate) struct OneRunGuard {
    _guard: tokio::sync::OwnedMutexGuard<()>,
    holder: Arc<std::sync::Mutex<Option<&'static str>>>,
}

impl Drop for OneRunGuard {
    fn drop(&mut self) {
        *self.holder.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

impl OneRun {
    pub(crate) fn new() -> OneRun {
        OneRun { mutex: Arc::new(tokio::sync::Mutex::new(())), holder: Arc::new(std::sync::Mutex::new(None)) }
    }

    /// The mutex itself, for `dev`, which holds it for a restart of its backend (with no label).
    pub(crate) fn mutex(&self) -> Arc<tokio::sync::Mutex<()>> {
        self.mutex.clone()
    }

    /// The guard with the label `label`, or the refusal that names the holder: `seed_running` for a seed run (and for a
    /// holder with no label, a restart of `dev`), else `operation_running`. It never waits.
    pub(crate) fn try_take(&self, label: &'static str) -> Result<OneRunGuard, AuthError> {
        let mut holder = self.holder.lock().unwrap_or_else(PoisonError::into_inner);
        match self.mutex.clone().try_lock_owned() {
            Ok(guard) => {
                *holder = Some(label);
                drop(holder);
                Ok(OneRunGuard { _guard: guard, holder: self.holder.clone() })
            }
            Err(_) => Err(match *holder {
                Some(HOLDER_SEED) | None => {
                    AuthError::new("seed_running", 409, "a seed run is in progress on this server: wait for it to end")
                }
                // M4 of the review of Task 12: the text names the reload when a reload holds the mutex.
                Some(HOLDER_RELOAD) => AuthError::new(
                    "operation_running",
                    409,
                    "a reload of the server code (SIGHUP) is in progress on this server: wait for it to end",
                ),
                Some(_) => {
                    AuthError::new("operation_running", 409, "a package operation is in progress on this server: wait for it to end")
                }
            }),
        }
    }

    /// The guard with the label `label`, when the holder lets it go (a `SIGHUP` reload waits; ruling 50).
    pub(crate) async fn take(&self, label: &'static str) -> OneRunGuard {
        let guard = self.mutex.clone().lock_owned().await;
        *self.holder.lock().unwrap_or_else(PoisonError::into_inner) = Some(label);
        OneRunGuard { _guard: guard, holder: self.holder.clone() }
    }
}

/// What a seed run reads of the current generation: the inputs to seed with, the number of the generation, and whether a
/// reload made it (its code is newer than its inputs).
pub(crate) struct SeedGeneration {
    pub(crate) inputs: Arc<BackendInputs>,
    pub(crate) number: u64,
    pub(crate) reloaded: bool,
}

/// The current generation of a backend, for a seed run: `None` when the backend stopped.
pub(crate) type SeedSource = Arc<dyn Fn() -> Option<SeedGeneration> + Send + Sync>;

/// What the op `seed.run` needs of a running backend (ruling 29). It holds the backend's handles weakly: the auth service
/// owns the ops, so a strong handle would keep the service, the job runner and the database open after the stop.
pub struct LiveSeed {
    /// The generation now: the inputs of the start and the generation of the pool (`dev`), or the live generation of
    /// `serve`, which an operation replaces (plan 4c).
    current: SeedSource,
    handles: LiveWeak,
    layers: Layers,
    registry: Registry,
    server_code: ServerCodeSettings,
    /// The engine counts of the start: the seed pool of each run gets them.
    counts: Arc<EngineCounts>,
    /// One run at a time. `dev` holds a restart of the backend while it is locked (it shares the mutex); an operation and a
    /// reload of `serve` hold it too.
    one_run: OneRun,
    #[cfg(feature = "test-support")]
    hold: bool,
}

/// The arguments of `seed.run`.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RunArguments {
    /// The app directory of the command: the server seeds with the app of its start, so the two must be one.
    app: std::path::PathBuf,
    env: Option<String>,
    #[serde(default)]
    production_seed: bool,
    limit_ms: Option<u64>,
}

/// The refusals of a seed that have a code of their own.
const SEED_CODES: [&str; 7] = [
    "seed_env_name",
    "invalid_config",
    "seed_job_failed",
    "seed_failed",
    "production_seed_needed",
    "seed_migrations_pending",
    "seed_app_mismatch",
];

impl LiveSeed {
    /// The op of a backend with one pool (`dev`): the inputs of `setup`, and the generation of `pool` (a reload swaps it).
    pub(crate) fn new(setup: SeedSetup, handles: &LiveHandles, pool: &Arc<Pool>) -> LiveSeed {
        let (inputs, pool, start) = (setup.inputs.clone(), Arc::downgrade(pool), pool.generation().0);
        let current: SeedSource = Arc::new(move || {
            let number = pool.upgrade()?.generation().0;
            Some(SeedGeneration { inputs: inputs.clone(), number, reloaded: number != start })
        });
        LiveSeed::with_source(setup, handles, current, OneRun::new())
    }

    /// The op of `serve` (plan 4c): the inputs and the number of the live generation `current`, and the one-run mutex
    /// `one_run` that the operations and the reloads share.
    pub(crate) fn with_source(setup: SeedSetup, handles: &LiveHandles, current: SeedSource, one_run: OneRun) -> LiveSeed {
        LiveSeed {
            current,
            handles: handles.downgrade(),
            layers: setup.layers,
            registry: setup.registry,
            server_code: setup.server_code,
            counts: setup.counts,
            one_run,
            #[cfg(feature = "test-support")]
            hold: setup.hold,
        }
    }

    /// The lock of the run.
    pub(crate) fn one_run(&self) -> Arc<tokio::sync::Mutex<()>> {
        self.one_run.mutex()
    }

    /// The op `seed.run { env, productionSeed, limitMs }`: the seeds on the database of this backend. It answers when the run
    /// ends (ruling 49).
    async fn run(&self, args: Value) -> Result<Value, AuthError> {
        let RunArguments { app, env, production_seed, limit_ms } =
            ferrobase_json::from_value(args).map_err(|_| invalid("seed.run", "the arguments are app, env, productionSeed and limitMs"))?;
        let stopping = || AuthError::new("unavailable_here", 503, "the server is stopping");
        let start = (self.current)().ok_or_else(stopping)?;
        let own = std::fs::canonicalize(&start.inputs.app.dir)
            .map_err(|error| AuthError::storage(format!("cannot read {}: {error}", start.inputs.app.dir.display())))?;
        if std::fs::canonicalize(&app).ok().as_ref() != Some(&own) {
            return Err(AuthError::new(
                "seed_app_mismatch",
                409,
                format!("the server runs the app {}, not {}: give its app directory", own.display(), app.display()),
            ));
        }
        let plan =
            crate::seed_command::plan_of(&self.layers, &self.registry, env.as_deref(), limit_ms).map_err(|error| seed_refusal(&error))?;
        let handles = self.handles.upgrade().ok_or_else(stopping)?;
        let _run = self.one_run.try_take(HOLDER_SEED)?;
        // Under the lock: an operation or a reload ends before a run reads the generation.
        let start = (self.current)().ok_or_else(stopping)?;
        self.check_generation(&start, "after its start")?;
        let database = handles.database.clone();
        let marked = blocking(move || {
            // The writer reads it: a static statement, and the one connection that sees each commit.
            database
                .with_writer(|conn| {
                    conn.query_row("SELECT EXISTS (SELECT 1 FROM _meta WHERE key = 'dev')", [], |row| row.get::<_, bool>(0))
                })
                .map_err(|error| AuthError::storage(format!("the dev mark could not be read: {error}")))?
                .map_err(|error| AuthError::storage(format!("the dev mark could not be read: {error}")))
        })
        .await?;
        if !marked {
            if !production_seed {
                return Err(AuthError::new(
                    "production_seed_needed",
                    409,
                    "this database was not made by `ferrobase dev` or a seed run: give --production-seed to seed it",
                ));
            }
            tracing::warn!(event = "production_seed", env = %plan.env.as_str(), "production_seed: seeding a database that no development run marked");
        }
        #[cfg(feature = "test-support")]
        if self.hold {
            crate::seed_snapshot::hold_line("seed_run_held").await.map_err(|error| AuthError::storage(format!("{error:#}")))?;
        }
        // A reload can come while the run waits for the lock or for the hold: the check is made again just before the run.
        self.check_generation(&start, "while the seed waited")?;
        let run = SeedRun {
            inputs: &start.inputs,
            kind: RunKind::InPlace(handles),
            env: plan.env,
            start_ms: plan.start_ms,
            utc_offset_minutes: plan.utc_offset_minutes,
            limit: crate::seed_run::SeedLimit::timer(plan.limit),
            server_code: self.server_code.clone(),
            counts: self.counts.clone(),
        };
        let report = run_seeds(run).await.map_err(|error| failed(&error))?;
        // A reload during the run: the seed pool ran the old code beside the new one. The run is done and recorded, but it is
        // not reported as a success: the next run, after a restart, runs the code that the server runs.
        self.check_generation(&start, "during the run")?;
        serde_json::to_value(report).map_err(|error| AuthError::storage(format!("the report does not serialize: {error}")))
    }

    /// A reload swapped the code: the inputs of the generation are older than the code that serves, and a seed pool beside
    /// a newer main pool would run code that the server does not run (ruling 43). The generation must also be the one that
    /// the run started with. `when` says where the reload came.
    fn check_generation(&self, start: &SeedGeneration, when: &str) -> Result<(), AuthError> {
        let current = (self.current)().map(|now| (now.number, now.reloaded));
        if current == Some((start.number, false)) {
            return Ok(());
        }
        Err(AuthError::new(
            "seed_reload_pending",
            409,
            format!("the server reloaded its server code {when}: restart the server, then run the seed again"),
        ))
    }
}

/// The refusal for an error whose text starts with a code of a seed.
fn seed_refusal(error: &anyhow::Error) -> AuthError {
    let text = format!("{error:#}");
    let code = SEED_CODES.iter().find(|code| text.starts_with(*code)).copied().unwrap_or("invalid_request");
    AuthError::new(code, 400, text)
}

/// The failure of a run: the code of the text, else `seed_failed`.
fn failed(error: &anyhow::Error) -> AuthError {
    let text = format!("{error:#}");
    // The text of a failed in-place run starts with the advice; the code of the cause follows it.
    let cause = text.strip_prefix(crate::seed_run::PARTLY_DONE).unwrap_or(&text);
    let code = SEED_CODES.iter().find(|code| cause.starts_with(*code)).copied().unwrap_or("seed_failed");
    AuthError::new(code, 500, text)
}

/// What the op `package.list` answers from: the database for the rows of `_packages`, and the states that the start decided
/// (they change only at a restart, ruling 16).
pub struct PackageList {
    /// The open database.
    pub database: Arc<Database>,
    /// The state of each installed Rust package.
    pub states: Vec<PackageState>,
    /// The live generation of `serve`, whose states win over `states` (an operation changes them, plan 4c).
    pub(crate) live: Option<Weak<crate::live::Live>>,
}

impl ServerOps {
    /// The ops of a backend that runs no package operation (`dev`, a test): the backup, push, package list and seed ops.
    #[must_use]
    pub fn without_operations(
        backup: Option<Arc<BackupService>>,
        push: Option<Arc<PushService>>,
        packages: Option<PackageList>,
        seed: Option<Arc<LiveSeed>>,
    ) -> ServerOps {
        ServerOps { backup, push, packages, seed, operations: None }
    }

    /// Sets the hook on `auth`. The hook is set one time, so this is the one call of a backend.
    ///
    /// # Errors
    /// Another part of the server holds the hook already.
    pub fn install(self, auth: &Auth) -> anyhow::Result<()> {
        if !auth.set_extra_ops(Arc::new(self)) {
            bail!("the control ops of the server could not be set: another part of the server holds the hook of the extra ops");
        }
        Ok(())
    }

    /// The rows of `_packages` with the state of each Rust package, as the server knows it.
    async fn package_list(&self, args: Value) -> Result<Value, AuthError> {
        Arguments::read("package.list", args, &[])?;
        let list = self.packages.as_ref().ok_or_else(unknown_op)?;
        let live = list.live.as_ref().and_then(Weak::upgrade).map(|live| live.current().states.clone());
        let (database, states) = (list.database.clone(), live.unwrap_or_else(|| list.states.clone()));
        let rows = blocking(move || database.package_rows().map_err(|error| AuthError::storage(error.to_string()))).await?;
        let packages =
            crate::package_command::rows_json(&rows, &states, "server").map_err(|error| AuthError::storage(format!("{error:#}")))?;
        Ok(json!({ "packages": packages }))
    }

    /// What the package `name` asks, has and who gives it (`package.grants { name }`, ruling 13). A `dev` session answers it
    /// too: it writes nothing (ruling 40).
    async fn package_grants(&self, args: Value) -> Result<Value, AuthError> {
        let name = Arguments::read("package.grants", args, &["name"])?.required("name")?;
        let database = self.packages.as_ref().ok_or_else(unknown_op)?.database.clone();
        let rows = blocking(move || database.package_rows().map_err(|error| AuthError::storage(error.to_string()))).await?;
        let Some(row) = rows.iter().find(|row| row.name == name) else {
            return Err(AuthError::new("package_not_installed", 404, crate::grants_command::not_installed(&name).message));
        };
        crate::grants_command::show(row).map_err(|error| AuthError::storage(format!("{error:#}")))
    }

    async fn push_op(&self, op: &str, args: Value) -> Result<Value, AuthError> {
        let service = self.push.as_ref().ok_or_else(unknown_op)?;
        match op {
            "push.devices" => {
                let user = Arguments::read(op, args, &["user"])?.required("user")?;
                let auth = auth_of(service)?;
                let id = resolve(&auth, user).await?;
                let devices = blocking(move || auth.push_devices(&id)).await?;
                Ok(json!({ "devices": devices }))
            }
            "push.remove" => {
                let id = Arguments::read(op, args, &["id"])?.required("id")?;
                let auth = auth_of(service)?;
                let removed = blocking(move || auth.push_device_remove(None, &id)).await?;
                // The operator acts on any user's row: the line is the trace. No id and no token is in it.
                tracing::info!(event = "push_operator_remove", removed, "an operator removed a push device");
                Ok(json!({ "removed": removed }))
            }
            "push.test" => {
                let mut arguments = Arguments::read(op, args, &["user", "title", "body"])?;
                let (user, title, body) = (arguments.required("user")?, arguments.optional("title")?, arguments.optional("body")?);
                let id = resolve(&auth_of(service)?, user).await?;
                let request = AppPushRequest {
                    target: AppPushTarget::Users(vec![id]),
                    title: Some(title.unwrap_or_else(|| TEST_TITLE.to_owned())),
                    body: Some(body.unwrap_or_else(|| TEST_BODY.to_owned())),
                    data: std::collections::BTreeMap::new(),
                    badge: None,
                    sound: None,
                    collapse_key: None,
                    tag: None,
                    ttl_seconds: None,
                };
                let counts = service.send(request).await.map_err(refusal)?;
                tracing::info!(
                    event = "push_operator_test",
                    sent = counts.sent,
                    failed = counts.failed,
                    disabled = counts.disabled,
                    "an operator sent a test push"
                );
                // The transport is in the answer: with `capture`, `sent` means that the push was written to the capture file.
                Ok(json!({ "transport": service.transport(), "sent": counts.sent, "failed": counts.failed, "disabled": counts.disabled }))
            }
            "push.captured" => {
                Arguments::read(op, args, &[])?;
                Ok(json!({ "transport": service.transport(), "pushes": service.captured() }))
            }
            _ => Err(unknown_op()),
        }
    }
}

impl ExtraOps for ServerOps {
    fn names(&self) -> &'static [&'static str] {
        &[
            "backup.now",
            "backup.list",
            "package.list",
            "package.grants",
            "package.revoke",
            "package.grant",
            "package.install",
            "package.upgrade",
            "package.downgrade",
            "package.uninstall",
            "package.ops",
            "push.devices",
            "push.remove",
            "push.test",
            "push.captured",
            "seed.run",
        ]
    }

    fn run<'a>(&'a self, actor: &'a Actor, op: &'a str, args: Value) -> ExtraFuture<'a> {
        Box::pin(async move {
            if op == "package.list" {
                return self.package_list(args).await;
            }
            if op == "package.grants" {
                return self.package_grants(args).await;
            }
            if op.starts_with("package.") {
                return self.operations.as_ref().ok_or_else(unknown_op)?.run(actor, op, args).await;
            }
            if op == "seed.run" {
                return self.seed.as_ref().ok_or_else(unknown_op)?.run(args).await;
            }
            if op.starts_with("backup.") {
                let service = self.backup.as_ref().ok_or_else(unknown_op)?;
                return BackupOps(service.clone()).run(actor, op, args).await;
            }
            self.push_op(op, args).await
        })
    }
}

fn unknown_op() -> AuthError {
    AuthError::new("unknown_op", 400, "this server has no such op")
}

/// The refusal of the push service as an error: its code and text, `429` for a rate limit, else `400`.
fn refusal(refusal: AppPushRefusal) -> AuthError {
    AuthError::new(refusal.code, if refusal.code == "rate_limited" { 429 } else { 400 }, refusal.message)
}

fn auth_of(service: &PushService) -> Result<Arc<Auth>, AuthError> {
    service.auth().ok_or_else(|| AuthError::new("unavailable_here", 503, "the server is stopping"))
}

/// Runs `work` on a blocking thread.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, AuthError> + Send + 'static) -> Result<T, AuthError> {
    ferrobase_log::spawn_blocking(work).await.map_err(|_| AuthError::storage("the push work stopped before it ended"))?
}

/// The id of the user that `user` names (an id or an email).
async fn resolve(auth: &Arc<Auth>, user: String) -> Result<String, AuthError> {
    let auth = auth.clone();
    blocking(move || auth.resolve_user(&user)).await
}

/// The arguments of an op: an object with no member besides the allowed ones.
struct Arguments {
    op: String,
    members: Map<String, Value>,
}

impl Arguments {
    fn read(op: &str, args: Value, allowed: &[&str]) -> Result<Arguments, AuthError> {
        let members = match args {
            Value::Null => Map::new(),
            Value::Object(members) => members,
            _ => return Err(invalid(op, "the arguments are an object")),
        };
        // The name of the argument is the caller's text: it is not echoed.
        if members.keys().any(|name| !allowed.contains(&name.as_str())) {
            return Err(invalid(op, "an argument is not known"));
        }
        Ok(Arguments { op: op.to_owned(), members })
    }

    fn optional(&mut self, name: &str) -> Result<Option<String>, AuthError> {
        match self.members.remove(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(_) => Err(invalid(&self.op, &format!("{name} is a text"))),
        }
    }

    fn required(&mut self, name: &str) -> Result<String, AuthError> {
        self.optional(name)?.ok_or_else(|| invalid(&self.op, &format!("{name} is required")))
    }
}

fn invalid(op: &str, message: &str) -> AuthError {
    AuthError::new("invalid_request", 400, format!("the op {op}: {message}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The refusal of the one-run mutex names its holder (ruling 2; M4 of the review of Task 12 of plan 4c).
    #[test]
    fn a_refusal_names_the_holder() {
        let one_run = OneRun::new();
        let refusal = |label| {
            one_run
                .try_take(HOLDER_OPERATION)
                .err()
                .map(|error| (error.code, error.message))
                .map(|(code, text)| (code, text.contains(label)))
        };
        for (holder, code, label) in [
            (HOLDER_RELOAD, "operation_running", "reload"),
            (HOLDER_OPERATION, "operation_running", "package operation"),
            (HOLDER_SEED, "seed_running", "seed run"),
        ] {
            let guard = one_run.try_take(holder).unwrap();
            assert_eq!(refusal(label), Some((code, true)), "{holder}");
            drop(guard);
        }
        assert!(one_run.try_take(HOLDER_OPERATION).is_ok(), "the twin: a free mutex is taken");
    }
}
