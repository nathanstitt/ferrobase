//! The operation on a running `serve` (plan 4c, Task 12): the control ops `package.*` (ruling 25), the steps of a live
//! operation and the swap of the live generation under the hold of the writer (rulings 16, 17), the drain of the old pool
//! (ruling 30) and the stop of `serve` during an operation (ruling 51).
//!
//! The steps: (1) the plan, with the one-run mutex taken (ruling 2); (2) the record; (3) the build of the web files and
//! the server bundle into `<data>/packages/ops/<id>/`, and of the native bundles of `serve --native` into its `native/`
//! (Task 14); (4) the memory check, the load of the new pool, its services and the secret keys of the new set, then the
//! stop of each uninstalled Rust package (ruling 7); (5) and (6) one hold of the writer: the backup, the migration
//! transaction and the swap; (7) the release of the native bundles to the update store, then the drain of the old pool.
use std::{
    path::{Path, PathBuf},
    sync::{Arc, PoisonError, Weak},
    time::Duration,
};

use ferrobase_auth::{Auth, AuthError};
use ferrobase_data::{Database, PackageName, files::Files, package_ops::OpState};
use ferrobase_js::{Cron, Jobs, Pool};
use ferrobase_packages::rust_package::RustPackages;
use ferrobase_sync::server::Hub;
use serde_json::{Value, json};

#[cfg(feature = "test-support")]
use super::fault::{self, OpFault, TEST_GATE};
use super::request::{Actor, OpKind, OpRefused, OpRequest, Spec};
use super::steps::{
    DirSettings, MemoryCheck, OPS_LIST_LIMIT, Planned, free_memory, hold_work, memory_check, plan_step, step_error, step_line,
};
use crate::{
    backend::{self, Services},
    live::{CommitCell, Generation, Live},
    mail_service::MailService,
    push_service::PushService,
    rust_runtime::{Activity, PackageState, RustRunning},
    server_ops::{HOLDER_OPERATION, OneRun, OneRunGuard},
    static_files::Site,
};

/// The longest wait of the drain of an old pool (ruling 30).
const DRAIN_LIMIT: Duration = Duration::from_secs(30);

/// What the operations of one `serve` reach (a value of the start). The handles of the start are weak: the auth service
/// owns the ops, and a strong handle would keep the service, the hub and the database open after the stop.
pub(crate) struct OperationsParts {
    pub(crate) live: Weak<Live>,
    pub(crate) data: PathBuf,
    pub(crate) app_dir: PathBuf,
    /// The one-run mutex of `LiveSeed::one_run()` and its holder label (ruling 2).
    pub(crate) one_run: OneRun,
    pub(crate) hub: Weak<Hub>,
    pub(crate) site: Weak<Site>,
    pub(crate) database: Weak<Database>,
    pub(crate) auth: Weak<Auth>,
    pub(crate) files: Weak<Files>,
    pub(crate) mail: Weak<MailService>,
    pub(crate) push: Weak<PushService>,
    pub(crate) jobs: Weak<Jobs>,
    pub(crate) cron: Option<Weak<Cron>>,
    pub(crate) rust: Weak<RustRunning>,
    pub(crate) commit: Arc<CommitCell>,
    /// The settings of the start: the layers, the registry before the keys of the packages, auth, server code, files.
    pub(crate) dir: DirSettings,
    /// The Rust packages of the binary, as the start has them.
    pub(crate) rust_packages: RustPackages,
    pub(crate) source_maps: bool,
    /// `serve --prebuilt`: each operation is refused with `needs_app_source` (ruling 27).
    pub(crate) prebuilt: bool,
    /// The native side of `serve`: step 3 builds the bundles of its platforms, step 7 releases them (Task 14).
    pub(crate) native: crate::NativeServe,
    /// The update service of `serve`, which step 7 loads again after a release; none when `serve` serves no update.
    pub(crate) ota: Option<Arc<crate::ota::OtaService>>,
}

/// The package operations of one `serve`: the control ops, and the task of the operation that runs.
pub(crate) struct Operations {
    parts: OperationsParts,
    /// True from the stop of `serve` on (ruling 51).
    stop: tokio::sync::watch::Sender<bool>,
    /// The starts that are in their plan or their record (M1 of the review of Task 12): the stop waits for them.
    starting: tokio::sync::watch::Sender<usize>,
    /// The task of the operation that runs, or that ran last.
    task: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Goes up at the end of each operation: `package.ops` with `wait` reads the row again.
    ends: tokio::sync::watch::Sender<u64>,
}

/// The strong handles of one operation, taken at its start and held to its end.
struct Context {
    live: Arc<Live>,
    hub: Arc<Hub>,
    site: Arc<Site>,
    database: Arc<Database>,
    auth: Arc<Auth>,
    files: Arc<Files>,
    mail: Arc<MailService>,
    push: Arc<PushService>,
    jobs: Arc<Jobs>,
    cron: Option<Arc<Cron>>,
    rust: Arc<RustRunning>,
}

/// What the task of one operation takes: steps 3 to 7 and the end of its row.
struct Task {
    context: Context,
    planned: Planned,
    id: String,
    request: OpRequest,
    dir: DirSettings,
    guard: OneRunGuard,
}

/// The arguments of `package.install|upgrade|downgrade|uninstall` (ruling 25).
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OpArguments {
    specs: Vec<String>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    allow_data_loss: bool,
    #[serde(default)]
    files_gone: bool,
    #[serde(default)]
    skip_memory_check: bool,
}

/// The arguments of `package.ops`.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OpsArguments {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    wait: bool,
}

/// The end of a step that did not go on: the end state of the row and its error.
type Ended = (OpState, Option<Value>);

fn stopping() -> AuthError {
    AuthError::new("unavailable_here", 503, "the server is stopping")
}

fn storage(error: impl std::fmt::Display) -> AuthError {
    AuthError::storage(error.to_string())
}

/// The answer of a refusal of a plan: `{refused: {code, message, details}}`. Its code is a code of the planner or of a
/// step-1 check, which the CLI shows as it shows a refusal with no server.
fn refusal(refused: &OpRefused) -> Value {
    json!({ "refused": { "code": refused.code, "message": refused.message, "details": refused.details } })
}

/// The count of one start of an operation (`Operations::starting`): its drop counts the end.
struct Starting<'a>(&'a tokio::sync::watch::Sender<usize>);

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count = count.saturating_sub(1));
    }
}

/// Runs `work` on a blocking thread.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, AuthError> {
    tokio::task::spawn_blocking(work).await.map_err(|_| AuthError::storage("a blocking step of the operation stopped"))
}

impl Operations {
    pub(crate) fn new(parts: OperationsParts) -> Arc<Operations> {
        Arc::new(Operations {
            parts,
            stop: tokio::sync::watch::Sender::new(false),
            starting: tokio::sync::watch::Sender::new(0),
            task: std::sync::Mutex::new(None),
            ends: tokio::sync::watch::Sender::new(0),
        })
    }

    /// A control op `package.*` of `actor` (the peer of the control socket).
    pub(crate) async fn run(self: &Arc<Self>, actor: &ferrobase_auth::Actor, op: &str, args: Value) -> Result<Value, AuthError> {
        let kind = match op {
            "package.ops" => return self.ops(args).await,
            "package.install" => OpKind::Install,
            "package.upgrade" => OpKind::Upgrade,
            "package.downgrade" => OpKind::Downgrade,
            "package.uninstall" => OpKind::Uninstall,
            _ => return Err(AuthError::new("unknown_op", 400, "this server has no such op")),
        };
        // The row names the uid of the peer of the socket (M5 of the review of Task 12).
        let actor = match actor {
            ferrobase_auth::Actor::Cli { uid } => Actor::CliPeer(*uid),
            ferrobase_auth::Actor::User { .. } | ferrobase_auth::Actor::System => Actor::Cli,
        };
        self.start(kind, args, actor).await
    }

    /// The stop of `serve` (ruling 51): an operation before its hold is cancelled (`failed`, `stopped`), the hold is waited
    /// for, and the drain is cut. It waits first for each start that is still in its plan or its record (M1 of the review
    /// of Task 12): such a start sees the stop and spawns no task, or spawns its task before this wait ends. Resolves when
    /// the task of the operation ended.
    pub(crate) async fn stop(&self) {
        self.stop.send_replace(true);
        let mut starting = self.starting.subscribe();
        let _ = starting.wait_for(|count| *count == 0).await;
        let task = self.task.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }

    /// Counts a start until its drop (`stop` waits for it).
    fn starting(&self) -> Starting<'_> {
        self.starting.send_modify(|count| *count += 1);
        Starting(&self.starting)
    }

    fn context(&self) -> Option<Context> {
        let parts = &self.parts;
        Some(Context {
            live: parts.live.upgrade()?,
            hub: parts.hub.upgrade()?,
            site: parts.site.upgrade()?,
            database: parts.database.upgrade()?,
            auth: parts.auth.upgrade()?,
            files: parts.files.upgrade()?,
            mail: parts.mail.upgrade()?,
            push: parts.push.upgrade()?,
            jobs: parts.jobs.upgrade()?,
            cron: match &parts.cron {
                Some(cron) => Some(cron.upgrade()?),
                None => None,
            },
            rust: parts.rust.upgrade()?,
        })
    }

    /// A copy of the settings of the start for one plan (the plan adds the keys of the new set to its registry).
    fn dir(&self) -> DirSettings {
        let dir = &self.parts.dir;
        DirSettings {
            server_code: dir.server_code.clone(),
            files: dir.files.clone(),
            timer: dir.timer.clone(),
            layers: dir.layers.clone(),
            registry: dir.registry.clone(),
            auth: dir.auth.clone(),
            env_values: dir.env_values.clone(),
        }
    }

    /// Steps 1 and 2 of `package.<kind>`, and the task of the other steps; the answer comes at once (ruling 25).
    async fn start(self: &Arc<Self>, kind: OpKind, args: Value, actor: Actor) -> Result<Value, AuthError> {
        let _starting = self.starting();
        let arguments: OpArguments = serde_json::from_value(args).map_err(|_| {
            AuthError::new("invalid_request", 400, "the arguments are specs, dryRun, allowDataLoss, filesGone and skipMemoryCheck")
        })?;
        if self.parts.prebuilt {
            return Err(AuthError::new(
                "needs_app_source",
                409,
                "this server serves a prebuilt directory: a package operation builds the app, so it needs a server of the app source",
            ));
        }
        let mut specs = Vec::with_capacity(arguments.specs.len());
        for text in &arguments.specs {
            match Spec::parse(text) {
                Ok(spec) => specs.push(spec),
                Err(text) => return Ok(refusal(&OpRefused::of_text(&text, "invalid_spec"))),
            }
        }
        let request = OpRequest {
            kind,
            specs,
            dry_run: arguments.dry_run,
            allow_data_loss: arguments.allow_data_loss,
            files_gone: arguments.files_gone,
            skip_memory_check: arguments.skip_memory_check,
            actor,
        };
        if *self.stop.borrow() {
            return Err(stopping());
        }
        // Held from step 1 to the end of step 7 (Global Constraints); a refusal names the holder (ruling 2).
        let guard = self.parts.one_run.try_take(HOLDER_OPERATION)?;
        let context = self.context().ok_or_else(stopping)?;
        let mut dir = self.dir();
        let (app_dir, data) = (self.parts.app_dir.clone(), self.parts.data.clone());
        let planned = match plan_step(&app_dir, &data, &request, &mut dir, self.parts.rust_packages.clone(), MemoryCheck::AtLoad).await {
            Ok(planned) => planned,
            Err(refused) => {
                tracing::error!(code = %refused.code, "operation_refused: {refused}");
                return Ok(refusal(&refused));
            }
        };
        if request.dry_run {
            return Ok(json!({ "operation": Value::Null, "plan": planned.plan, "state": OpState::Planned.as_str() }));
        }
        // A stop that came during the plan: no row is begun (M1).
        if *self.stop.borrow() {
            return Err(stopping());
        }
        let (database, plan, kind_text, actor_text) = (context.database.clone(), planned.plan.clone(), request.kind.as_str(), actor.text());
        let id = blocking(move || database.op_begin(kind_text, &plan, &actor_text))
            .await?
            .map_err(|error| AuthError::new(error.code(), 409, error.to_string()))?;
        step_line(&id, "plan", "ok");
        let answer = json!({ "operation": id, "plan": planned.plan, "state": OpState::Planned.as_str() });
        let task = self.spawn_task(Task { context, planned, id, request, dir, guard }, None);
        *self.task.lock().unwrap_or_else(PoisonError::into_inner) = Some(task);
        Ok(answer)
    }

    /// Spawns the task of steps 3 to 7 of one operation; `ended` gets a message when the task ended. A panic of the task
    /// ends the row `failed` with `operation_panicked` (M5 of the review of Task 13): a `package.ops` waiter and a reload
    /// that waits get a failed operation, not a stop.
    fn spawn_task(self: &Arc<Self>, task: Task, ended: Option<tokio::sync::oneshot::Sender<()>>) -> tokio::task::JoinHandle<()> {
        let this = self.clone();
        let (database, id) = (task.context.database.clone(), task.id.clone());
        tokio::spawn(async move {
            let Task { context, planned, id: task_id, request, dir, guard } = task;
            let run = std::panic::AssertUnwindSafe(this.run_task(context, planned, task_id, request, dir, guard));
            if futures_util::FutureExt::catch_unwind(run).await.is_err() {
                tracing::error!(operation = %id, "operation_panicked: the task of the operation panicked");
                let error = step_error("operation_panicked", "task", "the task of the operation panicked");
                let end_id = id.clone();
                match blocking(move || database.op_end(&end_id, OpState::Failed, Some(&error))).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => tracing::error!(operation = %id, error = %error, "the end of the operation was not recorded"),
                    Err(error) => tracing::error!(operation = %id, error = %error.message, "the end of the operation was not recorded"),
                }
                this.ends.send_modify(|count| *count += 1);
            }
            if let Some(ended) = ended {
                let _ = ended.send(());
            }
        })
    }

    /// A `SIGHUP` whose build has another base set or schema (ruling 50): the change of the set as one `base_set`
    /// operation of actor `sighup`, through the live steps. `guard` is the one-run mutex that the reload took (it waited
    /// for an operation or a seed run); the operation holds it to its end. The plan loads the app with the operator rows of
    /// the live generation and never uninstalls an operator package; it downgrades and uninstalls nothing (no
    /// `--allow-*` of a reload). Resolves when the operation ended: its id and its end state.
    ///
    /// # Errors
    /// The refusal of the plan (nothing was written), or a stop of `serve`.
    pub(crate) async fn base_set(self: &Arc<Self>, guard: OneRunGuard) -> Result<(String, OpState), OpRefused> {
        let _starting = self.starting();
        let stopped = || OpRefused::new("stopping", "the server is stopping");
        if *self.stop.borrow() {
            return Err(stopped());
        }
        let context = self.context().ok_or_else(stopped)?;
        let mut dir = self.dir();
        let (app_dir, data) = (self.parts.app_dir.clone(), self.parts.data.clone());
        let operator = context.live.current().operator.clone();
        let app = crate::app::App::load(&app_dir, &dir.auth.manager_roles, self.parts.rust_packages.clone(), &operator)
            .await
            .map_err(|error| OpRefused::of_text(&format!("{error:#}"), "app_invalid"))?;
        crate::rust_runtime::check_paths(&app).map_err(|error| OpRefused::of_text(&format!("{error:#}"), "path_conflict"))?;
        let settings = crate::package_settings::resolve_package_settings(&app, &dir.layers, &mut dir.registry)
            .map_err(|error| OpRefused::of_text(&format!("{error:#}"), "package_setting_invalid"))?;
        let pool_settings = app
            .pool_settings(dir.server_code.pool(), settings.config.clone())
            .map_err(|error| OpRefused::new("plan_internal_error", format!("{error:#}")))?;
        let memory_need = crate::memory::pool_need_bytes(&pool_settings);
        let mut secret_keys: Vec<String> = dir.registry.secret_keys().map(String::from).collect();
        secret_keys.extend(settings.secret_keys);
        // The reads of the plan block (the database, the `dbstat` counts): on a blocking thread, with the app back after.
        let (plan, app) = tokio::task::spawn_blocking(move || {
            let read = super::record::read_only(&data)
                .map_err(|error| OpRefused::new("plan_internal_error", format!("{error:#}")))?
                .ok_or_else(|| OpRefused::new("no_database", "the database is gone"))?;
            let plan = super::base_set::plan_base_set(&read, &app, &super::base_set::Allow::default())?;
            Ok::<_, OpRefused>((plan, app))
        })
        .await
        .map_err(|_| OpRefused::new("plan_internal_error", "the plan of the reload stopped"))??;
        let planned = plan.into_planned(app, settings.config, secret_keys, memory_need);
        // A stop that came during the plan: no row is begun (M1).
        if *self.stop.borrow() {
            return Err(stopped());
        }

        let (database, plan_json) = (context.database.clone(), planned.plan.clone());
        let id = blocking(move || database.op_begin(OpKind::BaseSet.as_str(), &plan_json, &Actor::Sighup.text()))
            .await
            .map_err(|error| OpRefused::new(error.code, error.message))?
            .map_err(|error| OpRefused::new(error.code(), error.to_string()))?;
        step_line(&id, "plan", "ok");
        let request = OpRequest {
            kind: OpKind::BaseSet,
            specs: Vec::new(),
            dry_run: false,
            allow_data_loss: false,
            files_gone: false,
            skip_memory_check: false,
            actor: Actor::Sighup,
        };
        // The task of the operation is the one that a stop of `serve` waits for (ruling 51); the reload waits for its end.
        let (ended, end) = tokio::sync::oneshot::channel();
        let task = self.spawn_task(Task { context, planned, id: id.clone(), request, dir, guard }, Some(ended));
        *self.task.lock().unwrap_or_else(PoisonError::into_inner) = Some(task);
        // The task sends at its end, also after a panic of the operation; only a runtime that ends drops it unsent.
        end.await.map_err(|_| stopped())?;
        let database = self.parts.database.upgrade().ok_or_else(stopped)?;
        let row_id = id.clone();
        let row = blocking(move || database.op(&row_id))
            .await
            .map_err(|error| OpRefused::new(error.code, error.message))?
            .map_err(|error| OpRefused::new("storage", error.to_string()))?
            .ok_or_else(|| OpRefused::new("operation_unknown", format!("no operation has the id {id}")))?;
        Ok((id, row.state))
    }

    /// Steps 3 to 7, then the end of the row; the guard of the one-run mutex goes at the end.
    async fn run_task(&self, context: Context, planned: Planned, id: String, request: OpRequest, dir: DirSettings, guard: OneRunGuard) {
        let ops_dir = self.parts.data.join("packages").join("ops").join(&id);
        let (state, error) = self.steps(&context, planned, &id, &request, &dir, &ops_dir).await;
        // Only an operation whose swap did not run (`failed`) leaves its build output unused: after the swap (`done`, and
        // `done_with_errors` after the commit) the live site serves from it and owns it (I2 of the review of Task 12).
        if state == OpState::Failed
            && let Err(error) = tokio::fs::remove_dir_all(&ops_dir).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(operation = %id, error = %error, "the build directory of the operation was not removed");
        }
        let (database, end_id, end_error) = (context.database.clone(), id.clone(), error.clone());
        match blocking(move || database.op_end(&end_id, state, end_error.as_ref())).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::error!(operation = %id, error = %error, "the end of the operation was not recorded"),
            Err(error) => tracing::error!(operation = %id, error = %error.message, "the end of the operation was not recorded"),
        }
        if let Some(error) = &error {
            tracing::error!(operation = %id, code = %error["code"].as_str().unwrap_or_default(), "operation_failed");
        }
        drop(guard);
        drop(context);
        self.ends.send_modify(|count| *count += 1);
    }

    /// The stop of `serve`, or `work` (a step before the hold): a stop cancels the step (ruling 51).
    async fn until_stop<T>(&self, step: &str, work: impl Future<Output = Result<T, Ended>>) -> Result<T, Ended> {
        let mut stop = self.stop.subscribe();
        tokio::select! {
            biased;
            _ = stop.wait_for(|stopped| *stopped) => {
                Err((OpState::Failed, Some(step_error("stopped", step, "the server stopped during the operation"))))
            }
            result = work => result,
        }
    }

    /// Steps 3 to 7 (ruling 25): the end state and the error JSON.
    async fn steps(&self, context: &Context, planned: Planned, id: &str, request: &OpRequest, dir: &DirSettings, ops_dir: &Path) -> Ended {
        #[cfg(feature = "test-support")]
        if fault::is(OpFault::TaskPanic) {
            std::panic::panic_any("the task of the operation panicked (test fault)");
        }
        let failed = |code: &str, step: &str, message: String| -> Ended {
            step_line(id, step, "failed");
            (OpState::Failed, Some(step_error(code, step, &message)))
        };
        let record = |step: &'static str| {
            let (database, id) = (context.database.clone(), id.to_string());
            async move {
                match blocking(move || database.op_set(&id, OpState::Running, step)).await {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(error)) => Err(error.to_string()),
                    Err(error) => Err(error.message),
                }
            }
        };

        // Step 3: the web files and the server bundle of the new set.
        let built = self.until_stop("build", async {
            record("build").await.map_err(|message| failed("storage", "build", message))?;
            #[cfg(feature = "test-support")]
            if fault::is(OpFault::BuildGate) {
                fault::build_gate(&self.parts.data.join(TEST_GATE))
                    .await
                    .map_err(|error| failed("test_gate", "build", error.to_string()))?;
            }
            #[cfg(feature = "test-support")]
            if fault::is(OpFault::Build) {
                return Err(failed("build_failed", "build", "the build failed (test fault)".to_string()));
            }
            let loaded = self.build(&planned, ops_dir, dir).await.map_err(|message| failed("build_failed", "build", message))?;
            let native = self.build_native(&planned, ops_dir).await.map_err(|message| failed("build_failed", "build", message))?;
            Ok((loaded, native))
        });
        let (loaded, native) = match built.await {
            Ok(built) => built,
            Err(ended) => return ended,
        };
        step_line(id, "build", "ok");

        // Step 4: the memory check, the pool of the new set and its services; then the stop of the uninstalled Rust
        // packages (ruling 7), the last step before the hold.
        let pool = self.until_stop("load", async {
            record("load").await.map_err(|message| failed("storage", "load", message))?;
            // The free memory comes from files of `/proc` and of the cgroup: read on a blocking thread.
            let free = tokio::task::spawn_blocking(free_memory)
                .await
                .map_err(|error| failed("memory_read_failed", "memory", format!("the free memory was not read: {error}")))?;
            memory_check(request, planned.memory_need, free).map_err(|refused| failed(&refused.code, "memory", refused.message))?;
            #[cfg(feature = "test-support")]
            if fault::is(OpFault::Load) {
                return Err(failed("load_failed", "load", "the load failed (test fault)".to_string()));
            }
            let app = &planned.new_app;
            let settings = app
                .pool_settings(dir.server_code.pool(), planned.package_config.clone())
                .map_err(|error| failed("load_failed", "load", format!("{error:#}")))?;
            let pool = backend::start_pool(loaded.server.clone(), app.schema.clone(), settings, dir.timer.clone())
                .await
                .map_err(|error| failed("load_failed", "load", format!("{error:#}")))?;
            // The id of the pool is the number of the generation that it will serve: no other pool of the process has it
            // (M6 of the review of Task 12).
            pool.set_id(context.live.current().number + 1);
            let services = Services {
                database: context.database.clone(),
                auth: context.auth.clone(),
                files: context.files.clone(),
                mail: context.mail.clone(),
                push: context.push.clone(),
            };
            backend::attach_services(&pool, &services, app);
            // `secret set` and `secrets.get` of the new set know its secret keys (ruling 41).
            context.auth.add_secret_keys(&planned.secret_keys);
            Ok(pool)
        });
        let pool = match pool.await {
            Ok(pool) => pool,
            Err(ended) => return ended,
        };
        step_line(id, "load", "ok");
        let uninstalled = planned.uninstalled();
        let mut stopped = Vec::new();
        for package in &uninstalled {
            if context.rust.stop_one(package).await {
                stopped.push(package.clone());
            }
        }
        if *self.stop.borrow() {
            self.after_failure(context, &pool, &stopped).await;
            return (OpState::Failed, Some(step_error("stopped", "load", "the server stopped during the operation")));
        }

        // Steps 5 and 6: one hold of the writer (ruling 17). A stop waits for it (ruling 51).
        let old = context.live.current();
        let work = hold_work(
            &self.parts.data,
            dir.server_code.migration_step_limit,
            planned.hold(),
            id,
            pool.clone(),
            context.files.store().clone(),
        );
        let Planned { new_app, new_rows, operator, package_config, data_change, .. } = planned;
        let set = NewSet {
            app: new_app,
            new_rows,
            operator,
            package_config,
            uninstalled,
            server: loaded.server.clone(),
            build_id: loaded.build_id.clone(),
            client_build_id: loaded.client_build_id.clone(),
            // One more than the generation of the writer: the hold installs it (no other operation runs meanwhile).
            write_stamp: context.database.write_generation() + 1,
        };
        // It reads the migration files and the mail templates of the new set: on a blocking thread.
        let next = {
            let (rust_packages, old, pool) = (self.parts.rust_packages.clone(), old.clone(), pool.clone());
            tokio::task::spawn_blocking(move || next_generation(&rust_packages, &old, set, &pool)).await
        };
        let (next_generation, next) = match next {
            Ok(Ok(next)) => next,
            Ok(Err(message)) => {
                self.after_failure(context, &pool, &stopped).await;
                return failed("plan_internal_error", "migrate", message);
            }
            Err(error) => {
                self.after_failure(context, &pool, &stopped).await;
                return failed("plan_internal_error", "migrate", format!("the next generation was not made: {error}"));
            }
        };
        let swap = {
            let (commit, site, live, hub) = (self.parts.commit.clone(), context.site.clone(), context.live.clone(), context.hub.clone());
            let (new_pool, new_site, version, client_build) =
                (pool.clone(), loaded.site.clone(), next_generation.schema_version.clone(), next_generation.client_build_id.clone());
            let id = id.to_string();
            move || {
                // Pointer replacements only (ruling 17): no lock that a writer command can wait for.
                commit.set(&new_pool);
                site.replace(new_site);
                live.replace(next_generation);
                hub.set_generation(version, client_build);
                step_line(&id, "swap", "ok");
                // An operation that changes data reloads each client one time (ruling 19). One that changes no data (a
                // `SIGHUP` of a new rule or setting) closes only a socket whose hello names another schema version or
                // build, as a reload does.
                if data_change {
                    hub.close_generation();
                } else {
                    hub.close_stale();
                }
                #[cfg(feature = "test-support")]
                if fault::is(OpFault::SwapPanic) {
                    std::panic::panic_any("the swap panicked after its last replacement (test fault)");
                }
            }
        };
        let database = context.database.clone();
        let result = match tokio::task::spawn_blocking(move || database.operation(work, next, swap)).await {
            Ok(result) => result,
            Err(error) => {
                self.after_failure(context, &pool, &stopped).await;
                return failed("operation_failed", "migrate", format!("the hold did not end: {error}"));
            }
        };
        let committed = match result {
            Ok(()) => {
                step_line(id, "migrate", "ok");
                None
            }
            Err(ferrobase_data::OperationError::Work(text)) => {
                step_line(id, "migrate", "failed");
                self.after_failure(context, &pool, &stopped).await;
                let error = serde_json::from_str(&text).unwrap_or_else(|_| step_error("operation_failed", "migrate", &text));
                return (OpState::Failed, Some(error));
            }
            Err(ferrobase_data::OperationError::Writer(error)) => {
                step_line(id, "migrate", "failed");
                let (database, row_id) = (context.database.clone(), id.to_string());
                let committed = blocking(move || database.op(&row_id))
                    .await
                    .ok()
                    .and_then(|row| row.ok().flatten())
                    .is_some_and(|row| row.step.as_deref() == Some("committed"));
                if !committed {
                    self.after_failure(context, &pool, &stopped).await;
                    return (OpState::Failed, Some(step_error("writer", "migrate", &error.to_string())));
                }
                // The change is in the database and the swap ran: the operation is done with errors (ruling 28).
                Some(step_error("writer", "migrate", &error.to_string()))
            }
        };
        loaded.site.own_dir(ops_dir.to_path_buf());
        if let Some(cron) = &context.cron {
            cron.pool_replaced();
        }

        // Step 7: the release of the native bundles, then the drain of the old pool (ruling 30). A stop before the release
        // skips it; a stop cuts the drain (ruling 51).
        let published = if *self.stop.borrow() && !native.is_empty() {
            step_line(id, "publish", "failed");
            Err(step_error("stopped", "publish", "the server stopped before the release of the native bundles"))
        } else {
            self.publish(context, id, native).await
        };
        self.drain(context, &old).await;
        drop(old);
        match (committed, published) {
            (Some(error), _) | (None, Err(error)) => (OpState::DoneWithErrors, Some(error)),
            // The change is complete and released: a stop cut only the wait of the drain.
            (None, Ok(())) => (OpState::Done, None),
        }
    }

    /// Step 3, the native side: builds the bundle of each platform of `serve --native` (not one of a `--prebuilt-native`
    /// directory) for the new set into `<ops_dir>/native/<platform>`. None with no `--native`.
    async fn build_native(&self, planned: &Planned, ops_dir: &Path) -> Result<Vec<crate::ota::BuiltNative>, String> {
        let native = &self.parts.native;
        let platforms = crate::ota::operation_platforms(native);
        for platform in native.platforms.iter().filter(|platform| !platforms.contains(platform)) {
            tracing::warn!(
                event = "operation_prebuilt_native_kept",
                %platform,
                "operation_prebuilt_native_kept: the {platform} bundle of --prebuilt-native is not built again; its clients keep it"
            );
        }
        if platforms.is_empty() {
            return Ok(Vec::new());
        }
        let app = &planned.new_app;
        let schema_version = backend::schema_version_of(app).map_err(|error| format!("{error:#}"))?;
        let server_entries = backend::server_entries_of(app);
        let inputs =
            crate::ota::NativeBuildInputs { data: &self.parts.data, server_entries: &server_entries, schema_version: &schema_version };
        crate::ota::build_native_for(&app.dir, &platforms, &ops_dir.join("native"), inputs).await.map_err(|error| format!("{error:#}"))
    }

    /// Step 7, the release: imports and releases each native bundle of step 3 with the source `serve`, loads the update
    /// service again, and closes each native socket whose update is now stale (ruling 18). A failure is one `error` line
    /// `operation_release_failed` and the error `{code, step: "publish", message}`: the new generation serves, and
    /// `ferrobase ota publish` can release the bundle again.
    async fn publish(&self, context: &Context, id: &str, native: Vec<crate::ota::BuiltNative>) -> Result<(), Value> {
        if native.is_empty() {
            return Ok(());
        }
        let failed = |code: &str, message: String| {
            step_line(id, "publish", "failed");
            tracing::error!(event = "operation_release_failed", operation = %id, code, "operation_release_failed: {message}");
            step_error(code, "publish", &message)
        };
        let dirs: Vec<String> = native.iter().map(|built| built.dir.display().to_string()).collect();
        let again = format!("the bundles in {} were not released; `ferrobase ota publish` can release them", dirs.join(", "));
        #[cfg(feature = "test-support")]
        if fault::is(OpFault::Publish) {
            return Err(failed("release_failed", format!("the release failed (test fault): {again}")));
        }
        let store = crate::ota::Store::open(&self.parts.data);
        let channel = self.parts.native.channel.clone().unwrap_or_else(crate::ota::Channel::production);
        let plain_js = if self.parts.native.allow_plain_js { crate::ota::PlainJs::Allow } else { crate::ota::PlainJs::Refuse };
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs());
        let released = match blocking(move || crate::ota::release_built(&store, &channel, &native, plain_js, now)).await {
            Ok(Ok(released)) => released,
            Ok(Err(error)) => return Err(failed(error.code(), format!("{error}: {again}"))),
            Err(error) => return Err(failed("release_failed", format!("{}: {again}", error.message))),
        };
        for (imported, line) in &released {
            tracing::info!(
                operation = %id,
                platform = %imported.platform,
                fingerprint = %imported.fingerprint,
                update_id = %imported.update_id,
                current = %line.current,
                "operation_released: the native bundle is released"
            );
        }
        if let Some(service) = &self.parts.ota {
            service.reload().await;
        }
        // A native client of the update of before now gets 4005; a client of another update keeps its socket.
        context.hub.close_stale();
        step_line(id, "publish", "ok");
        Ok(())
    }

    /// Step 3: builds the web files and the server bundle of the new set into `ops_dir` (ruling 20), and loads them.
    async fn build(&self, planned: &Planned, ops_dir: &Path, dir: &DirSettings) -> Result<crate::LoadedBuild, String> {
        use std::os::unix::fs::PermissionsExt as _;
        let app = &planned.new_app;
        let make = {
            let ops_dir = ops_dir.to_path_buf();
            move || -> std::io::Result<()> {
                std::fs::create_dir_all(&ops_dir)?;
                // `<data>/packages`, `ops/` and `ops/<id>/`: private to the user, as the rest of the data directory.
                let parents = ops_dir.parent().into_iter().chain(ops_dir.parent().and_then(Path::parent));
                for dir in parents.chain([ops_dir.as_path()]) {
                    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
                }
                Ok(())
            }
        };
        tokio::task::spawn_blocking(make)
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| format!("the build directory {} cannot be made: {error}", ops_dir.display()))?;
        let fields_modules = crate::types_command::fields_modules(app).map_err(|error| format!("{error:#}"))?;
        let maps = if self.parts.source_maps { ferrobase_build::SourceMaps::Served } else { ferrobase_build::SourceMaps::None };
        crate::build_web(app, fields_modules, ops_dir, false, maps, self.parts.data.join("cache"))
            .await
            .map_err(|error| format!("{error:#}"))?;
        crate::load_build(ops_dir, &dir.auth, app).await.map_err(|error| format!("{error:#}"))
    }

    /// After a failure that left the old generation: the new pool ends on a blocking thread, and a Rust package that the
    /// operation stopped stays stopped and inactive with `restart_needed` until a restart (ruling 7).
    async fn after_failure(&self, context: &Context, pool: &Arc<Pool>, stopped: &[PackageName]) {
        let pool = pool.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || pool.retire()).await {
            tracing::error!(error = %error, "the pool of a failed operation did not end");
        }
        if stopped.is_empty() {
            return;
        }
        let current = context.live.current();
        let mut routes = current.rust_routes.clone();
        for package in stopped {
            tracing::warn!(
                event = "package_stopped_by_failed_operation",
                package = %package,
                "package_stopped_by_failed_operation: the package {package} stays stopped until a restart"
            );
            routes = routes.stopped(package.as_str());
        }
        let mut generation = current.reloaded(current.build_id.clone(), current.client_build_id.clone());
        generation.number = current.number;
        generation.reloaded = current.reloaded;
        generation.rust_routes = routes;
        // `package.list` reads the states: a stopped package is inactive (M2 of the review of Task 12).
        for state in &mut generation.states {
            if stopped.iter().any(|package| package.as_str() == state.package) {
                state.state = Activity::Inactive;
            }
        }
        context.live.replace(Arc::new(generation));
    }

    /// Step 7: waits until the `after` runs and the job runs of the old pool end, or the drain limit, then retires the old
    /// pool on a blocking thread (ruling 30). A stop of `serve` cuts the wait.
    async fn drain(&self, context: &Context, old: &Arc<Generation>) {
        let old_pool = old.pool.clone();
        let limit = drain_limit();
        let started = std::time::Instant::now();
        // The wait for the calls (routes, streams, client writes) blocks on the pool's own signal: on a blocking thread, and
        // `cancel` ends it at the stop or at the limit.
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let quiet = {
            let (settled, jobs) = (old_pool.settled(), context.jobs.ended_on(&old_pool));
            let (pool, cancel) = (old_pool.clone(), cancel.clone());
            async move {
                settled.await;
                jobs.await;
                let rest = limit.saturating_sub(started.elapsed());
                tokio::task::spawn_blocking(move || pool.wait_idle(rest, &cancel)).await.unwrap_or(false)
            }
        };
        let mut stop = self.stop.subscribe();
        tokio::select! {
            biased;
            _ = stop.wait_for(|stopped| *stopped) => {
                tracing::warn!(generation = old.number, "drain_stopped: the server stops; the calls of the old pool are cut");
            }
            idle = tokio::time::timeout(limit, quiet) => {
                if !matches!(idle, Ok(true)) {
                    tracing::warn!(generation = old.number, "drain_limit: calls of the old pool still ran at the drain limit; they are cut");
                }
            }
        }
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        old_pool.wake_waits();
        let retired = old_pool.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || retired.retire()).await {
            tracing::error!(error = %error, "the old pool did not end");
        }
        tracing::info!(event = "pool_retired", generation = old.number, "pool_retired: the pool of generation {} ended", old.number);
        #[cfg(feature = "test-support")]
        context.live.note_retired(old.number, old_pool);
    }

    /// `package.ops {id?, wait?}`: the newest rows, or the row of `id`; with `wait`, when the operation ends.
    async fn ops(&self, args: Value) -> Result<Value, AuthError> {
        let OpsArguments { id, wait } =
            serde_json::from_value(args).map_err(|_| AuthError::new("invalid_request", 400, "the arguments are id and wait"))?;
        let database = self.parts.database.upgrade().ok_or_else(stopping)?;
        let Some(id) = id else {
            let rows = blocking(move || database.ops(OPS_LIST_LIMIT)).await?.map_err(storage)?;
            return Ok(json!({ "ops": rows }));
        };
        let mut ends = self.ends.subscribe();
        let mut stop = self.stop.subscribe();
        loop {
            ends.borrow_and_update();
            let (reader, of) = (database.clone(), id.clone());
            let row = blocking(move || reader.op(&of))
                .await?
                .map_err(storage)?
                .ok_or_else(|| AuthError::new("operation_unknown", 404, format!("no operation has the id {id}")))?;
            let active = matches!(row.state, OpState::Planned | OpState::Running);
            if !wait || !active || *stop.borrow() {
                return serde_json::to_value(row).map_err(storage);
            }
            tokio::select! {
                changed = ends.changed() => if changed.is_err() { return Err(stopping()) },
                _ = stop.wait_for(|stopped| *stopped) => {}
            }
        }
    }
}

/// What the generation of the new set takes of the plan and of the build.
struct NewSet {
    app: crate::app::App,
    new_rows: Vec<ferrobase_data::PackageRow>,
    operator: Vec<ferrobase_data::PackageRow>,
    package_config: Arc<ferrobase_js::PackageConfig>,
    uninstalled: Vec<PackageName>,
    server: ferrobase_js::Bundle,
    build_id: String,
    client_build_id: String,
    /// The generation of the writer that the hold installs.
    write_stamp: u64,
}

/// The generation of the new set and the schema and access of the writer (ruling 16). It reads the migration files and
/// the mail templates of the set: the caller runs it on a blocking thread.
fn next_generation(
    rust_packages: &RustPackages,
    old: &Arc<Generation>,
    set: NewSet,
    pool: &Arc<Pool>,
) -> Result<(Arc<Generation>, ferrobase_data::NextGeneration), String> {
    let NewSet { app, new_rows, operator, package_config, uninstalled, server, build_id, client_build_id, write_stamp } = set;
    let migrations = backend::migrations_of(&app).map_err(|error| format!("{error:#}"))?;
    let ledger: backend::Ledger =
        backend::migration_files(&migrations).into_iter().map(|(package, name, checksum)| (package, name.to_string(), checksum)).collect();
    let schema_version = crate::schema_version::schema_version(&app.compiled, &ledger);
    let access = backend::access_of(&app).map_err(|error| format!("{error:#}"))?;
    let templates = backend::load_templates(&app).map_err(|error| format!("{error:#}"))?;
    let (base_set, setting_keys, schema) = (crate::reload::base_set_of(&app), crate::reload::setting_keys_of(&app), app.schema.clone());
    let inputs = backend::BackendInputs::of_build(app, server, templates, package_config).map_err(|error| format!("{error:#}"))?;
    // A Rust package installed on the running server is inactive until the next start (ruling 7).
    let removed: Vec<String> = uninstalled.iter().map(ToString::to_string).collect();
    let installed: Vec<(String, Vec<String>)> = new_rows
        .iter()
        .filter(|row| row.kind == "rust" && old.rust_routes.package(&row.name).is_none())
        .map(|row| {
            let paths = rust_packages.find(&row.name).map(|package| package.decl().top_level_paths).unwrap_or_default();
            (row.name.clone(), paths.iter().map(|path| (*path).to_string()).collect())
        })
        .collect();
    let mut states: Vec<PackageState> = old.states.iter().filter(|state| !removed.contains(&state.package)).cloned().collect();
    states.extend(installed.iter().map(|(name, _)| PackageState { package: name.clone(), state: Activity::Inactive, missing: Vec::new() }));
    let generation = Generation {
        pool: pool.clone(),
        inputs: Arc::new(inputs),
        rust_routes: old.rust_routes.after_operation(&installed, &removed),
        states,
        schema_version,
        build_id,
        client_build_id,
        ledger,
        base_set,
        setting_keys,
        operator,
        number: old.number + 1,
        reloaded: false,
        write_stamp,
        handle: old.handle.clone(),
    };
    let next = ferrobase_data::NextGeneration { schema, access: Some(Arc::new(access)) };
    Ok((Arc::new(generation), next))
}

/// The limit of the drain: 30 s; with the feature `test-support`, `FERROBASE_TEST_DRAIN_MS` (read at each operation).
fn drain_limit() -> Duration {
    #[cfg(feature = "test-support")]
    if let Some(ms) = std::env::var("FERROBASE_TEST_DRAIN_MS").ok().and_then(|text| text.parse::<u64>().ok()) {
        return Duration::from_millis(ms);
    }
    DRAIN_LIMIT
}
