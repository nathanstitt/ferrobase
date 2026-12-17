//! The extra control ops of the server (plan 1e-7, ruling 20): the backup ops of 1e-6 and the push ops, in one hook, because
//! the hook of an auth service is set one time.
//!
//! No answer holds a device token, a title, a body or a data value. A refusal of the push service has its fixed code and
//! text (`rate_limited` is 429, any other 400).
use std::sync::{Arc, Weak};

use anyhow::bail;
use ferrobase_auth::control::{ExtraFuture, ExtraOps};
use ferrobase_auth::{Actor, Auth, AuthError};
use ferrobase_config::{Layers, Registry};
use ferrobase_data::Database;
use ferrobase_js::Pool;
use ferrobase_js::push::{AppPushRefusal, AppPushRequest, AppPushTarget};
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
}

/// What a backend starts the op `seed.run` with: the inputs it runs with, the layers of its start (the settings `seed.*`
/// are read at each op, as they stand in the start), the operator's server-code settings.
pub(crate) struct SeedSetup {
    inputs: Arc<BackendInputs>,
    layers: Layers,
    registry: Registry,
    server_code: ServerCodeSettings,
    /// The test seam `--test-hold-seed`.
    #[cfg(feature = "test-support")]
    hold: bool,
}

impl SeedSetup {
    pub(crate) fn new(inputs: Arc<BackendInputs>, layers: Layers, registry: Registry, server_code: ServerCodeSettings) -> SeedSetup {
        SeedSetup {
            inputs,
            layers,
            registry,
            server_code,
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

/// What the op `seed.run` needs of a running backend (ruling 29). It holds the backend's handles weakly: the auth service
/// owns the ops, so a strong handle would keep the service, the job runner and the database open after the stop.
pub struct LiveSeed {
    inputs: Arc<BackendInputs>,
    handles: LiveWeak,
    pool: Weak<Pool>,
    layers: Layers,
    registry: Registry,
    server_code: ServerCodeSettings,
    /// The generation of the pool at the start: a reload of `serve` swaps it.
    generation: u64,
    /// One run at a time. `dev` holds a restart of the backend while it is locked (it shares the `Arc`).
    one_run: Arc<tokio::sync::Mutex<()>>,
    #[cfg(feature = "test-support")]
    hold: bool,
}

/// The arguments of `seed.run`.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RunArguments {
    env: Option<String>,
    #[serde(default)]
    production_seed: bool,
    limit_ms: Option<u64>,
}

/// The refusals of a seed that have a code of their own.
const SEED_CODES: [&str; 6] =
    ["seed_env_name", "invalid_config", "seed_job_failed", "seed_failed", "production_seed_needed", "seed_migrations_pending"];

impl LiveSeed {
    pub(crate) fn new(setup: SeedSetup, handles: &LiveHandles, pool: &Arc<Pool>) -> LiveSeed {
        LiveSeed {
            inputs: setup.inputs,
            handles: handles.downgrade(),
            pool: Arc::downgrade(pool),
            layers: setup.layers,
            registry: setup.registry,
            server_code: setup.server_code,
            generation: pool.generation().0,
            one_run: Arc::new(tokio::sync::Mutex::new(())),
            #[cfg(feature = "test-support")]
            hold: setup.hold,
        }
    }

    /// The lock of the run.
    pub(crate) fn one_run(&self) -> Arc<tokio::sync::Mutex<()>> {
        self.one_run.clone()
    }

    /// The op `seed.run { env, productionSeed, limitMs }`: the seeds on the database of this backend. It answers when the run
    /// ends (ruling 49).
    async fn run(&self, args: Value) -> Result<Value, AuthError> {
        let RunArguments { env, production_seed, limit_ms } =
            serde_json::from_value(args).map_err(|_| invalid("seed.run", "the arguments are env, productionSeed and limitMs"))?;
        let plan =
            crate::seed_command::plan_of(&self.layers, &self.registry, env.as_deref(), limit_ms).map_err(|error| seed_refusal(&error))?;
        let handles = self.handles.upgrade().ok_or_else(|| AuthError::new("unavailable_here", 503, "the server is stopping"))?;
        // A reload swapped the pool: the inputs of this op are those of the start, and a seed pool beside a newer main pool
        // would run code that the server does not run (ruling 43).
        let current = self.pool.upgrade().map(|pool| pool.generation().0);
        if current != Some(self.generation) {
            return Err(AuthError::new(
                "seed_reload_pending",
                409,
                "the server reloaded its server code after its start: restart the server, then run the seed again",
            ));
        }
        let _run = self
            .one_run
            .clone()
            .try_lock_owned()
            .map_err(|_| AuthError::new("seed_running", 409, "a seed run is in progress on this server: wait for it to end"))?;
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
        let run = SeedRun {
            inputs: &self.inputs,
            kind: RunKind::InPlace(handles),
            env: plan.env,
            start_ms: plan.start_ms,
            limit: plan.limit,
            server_code: self.server_code.clone(),
        };
        let report = run_seeds(run).await.map_err(|error| failed(&error))?;
        serde_json::to_value(report).map_err(|error| AuthError::storage(format!("the report does not serialize: {error}")))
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
    let code = SEED_CODES.iter().find(|code| text.starts_with(*code)).copied().unwrap_or("seed_failed");
    AuthError::new(code, 500, text)
}

/// What the op `package.list` answers from: the database for the rows of `_packages`, and the states that the start decided
/// (they change only at a restart, ruling 16).
pub struct PackageList {
    /// The open database.
    pub database: Arc<Database>,
    /// The state of each installed Rust package.
    pub states: Vec<PackageState>,
}

impl ServerOps {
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
        let (database, states) = (list.database.clone(), list.states.clone());
        let rows = blocking(move || database.package_rows().map_err(|error| AuthError::storage(error.to_string()))).await?;
        let packages =
            crate::package_command::rows_json(&rows, &states, "server").map_err(|error| AuthError::storage(format!("{error:#}")))?;
        Ok(json!({ "packages": packages }))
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
        &["backup.now", "backup.list", "package.list", "push.devices", "push.remove", "push.test", "push.captured", "seed.run"]
    }

    fn run<'a>(&'a self, actor: &'a Actor, op: &'a str, args: Value) -> ExtraFuture<'a> {
        Box::pin(async move {
            if op == "package.list" {
                return self.package_list(args).await;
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
    tokio::task::spawn_blocking(work).await.map_err(|_| AuthError::storage("the push work stopped before it ended"))?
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
