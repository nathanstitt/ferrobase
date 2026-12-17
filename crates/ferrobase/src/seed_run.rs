//! The seed run in the binary (plan 4d, Task 6): a fresh run (a new database, a serial pool, a drain that moves the seed
//! clock) and an in-place run (the database of a running backend, a seed pool that is not serial, the system clock), the
//! seed services of `ctx.users` and `ctx.assets`, and the clean-up of the rows that a run no longer seeds.
//!
//! The seed services are attached only to a seed pool: the pool of `serve` and `dev` has none, so a call of a normal
//! request gets `unavailable_here` for `ctx.users` and `ctx.assets`.
//!
//! A seed run binds no listener and starts no Rust package, so two paths that would deadlock the serial pool cannot
//! happen here: a job or an `after` run that fetches a route of its own server, and a Rust package that calls a registry
//! inside a call. A run that starts Rust packages (a later task) must refuse or time-box both.
#![cfg_attr(
    not(feature = "test-support"),
    expect(dead_code, reason = "the commands that run a seed outside the tests (`ferrobase seed`, `dev --seed`) come in tasks 7 and 9")
)]
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, anyhow, bail};
use bytes::Bytes;
use ferrobase_auth::{
    Actor, Auth, AuthError,
    ops::{self, SeedUserValues, UserCreate},
    secrets::{EnvValues, MasterKey},
    settings::AuthSettings,
};
use ferrobase_data::{
    Database, HookTimer, SystemClock, SystemTimer,
    files::Files,
    seed::{SeedClock, SeedSource, seed_user_id},
};
use ferrobase_js::{
    CallError, Jobs, Pool, PoolSettings, SeedTimers,
    seed::{SeedEnv, SeedFuture, SeedRunInfo, SeedServiceError, SeedServices, SeedUser, SeedUserArgs, SeedUserListed},
};
use zeroize::Zeroizing;

use crate::{
    Settings,
    app::App,
    backend::{self, AuthInputs, BackendInputs, STOP_LIMIT, Stop},
    file_settings::FileSettings,
    mail_service::MailService,
    mail_settings::MailSettings,
    package_secrets::AuthPackageSecrets,
    push_service::PushService,
    push_settings::PushSettings,
    routes_http::MasterTokenKey,
};

/// The handles of a running backend that an in-place run uses (ruling 39): owned, so that the run outlives the borrow of
/// the backend. The pool of the backend is not here: the seed pool of an in-place run is its own, and the `after` runs
/// of its commits stay on the pool of the backend (ruling 45).
#[derive(Clone)]
pub(crate) struct LiveHandles {
    pub database: Arc<Database>,
    pub auth: Arc<Auth>,
    pub files: Arc<Files>,
    pub mail: Arc<MailService>,
    pub push: Arc<PushService>,
    pub jobs: Arc<Jobs>,
}

/// Where a run writes (rulings 6, 39, 42).
pub(crate) enum RunKind<'a> {
    /// A new database in the scratch directory (boxed: the settings are large).
    Fresh(Box<FreshRun<'a>>),
    /// The database of a running backend (ruling 29).
    InPlace(LiveHandles),
}

/// A new database in the scratch directory `dir` (exists, 0700), with the key source `env_values` and the files, mail and
/// push settings of the caller. `secret_keys` are the secret keys of the registry, so that `secrets.get` of a seed reads the
/// values of the env.
pub(crate) struct FreshRun<'a> {
    pub dir: &'a Path,
    pub auth: AuthSettings,
    pub env_values: EnvValues,
    pub secret_keys: Vec<String>,
    pub files: FileSettings,
    pub mail: MailSettings,
    pub push: PushSettings,
}

/// One run of the seeds.
pub(crate) struct SeedRun<'a> {
    pub inputs: &'a BackendInputs,
    pub kind: RunKind<'a>,
    pub env: SeedEnv,
    pub start_ms: i64,
    pub limit: Duration,
}

/// What a run did.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SeedReport {
    pub env: String,
    pub run: i64,
    pub state: String,
    pub seeded: Vec<String>,
    pub deleted: usize,
    pub kept: usize,
    pub jobs_run: u64,
}

/// The seed pool (rulings 7, 32, 46): `serial` only for a fresh run.
pub(crate) fn seed_pool_settings(base: PoolSettings, seed: Arc<SeedSource>, serial: bool, limit: Duration) -> PoolSettings {
    PoolSettings { seed: Some(seed), serial, seed_turn_limit: Some(limit), ..base }
}

/// Runs the seeds; a fresh run stops its backend in order at the end.
///
/// # Errors
///
/// `seed_failed`, `seed_job_failed`, the errors of a start; the report of a failed in-place run is in the error text.
pub(crate) async fn run_seeds(run: SeedRun<'_>) -> anyhow::Result<SeedReport> {
    let SeedRun { inputs, kind, env, start_ms, limit } = run;
    match kind {
        RunKind::Fresh(fresh_run) => {
            let FreshRun { dir, auth, env_values, secret_keys, files, mail, push } = *fresh_run;
            let settings = Settings { files, mail, push, ..Settings::default() };
            let auth_inputs = auth_inputs_of(dir, auth, env_values, secret_keys)?;
            fresh(inputs, dir, &auth_inputs, settings, env, start_ms, limit).await
        }
        RunKind::InPlace(handles) => in_place(inputs, handles, env, start_ms, limit).await,
    }
}

/// The `AuthInputs` of a data directory: the master key as the directory and the env give it.
pub(crate) fn auth_inputs_of(dir: &Path, settings: AuthSettings, env: EnvValues, secret_keys: Vec<String>) -> anyhow::Result<AuthInputs> {
    let master = MasterKey::load(dir, &env).map_err(|error| anyhow!(error.message))?;
    Ok(AuthInputs::new(dir, settings, env, secret_keys, master, Arc::new(ferrobase_sync::time::SystemTimer)))
}

async fn fresh(
    inputs: &BackendInputs,
    dir: &Path,
    auth_inputs: &AuthInputs,
    settings: Settings,
    env: SeedEnv,
    start_ms: i64,
    limit: Duration,
) -> anyhow::Result<SeedReport> {
    let source = Arc::new(SeedSource::new(start_ms, env.as_str()));
    let settings = Settings { seed: Some(source.clone()), ..settings };
    let timer = crate::hook_timer(&settings);
    let pool_settings = inputs
        .app
        .pool_settings(seed_pool_settings(settings.server_code.pool(), source.clone(), true, limit), inputs.package_config.clone())?;
    let pool = backend::start_pool(inputs.bundle.clone(), inputs.app.schema.clone(), pool_settings, timer.clone())
        .await
        .with_context(|| format!("the server code of {} failed to load", inputs.app.dir.display()))?;
    let opened = backend::open_backend(inputs, dir, &settings, pool, timer).map_err(backend::StartFailure::into_error)?;
    let started = backend::finish_backend(opened, inputs, auth_inputs, &settings.files, &settings.mail, &settings.push, None)
        .map_err(backend::StartFailure::into_error)?;
    started.pool.attach_seed(Arc::new(AuthSeedServices::new(started.auth.clone(), started.database.clone(), &inputs.app)));
    let drive = Drive {
        app: &inputs.app,
        database: started.database.clone(),
        auth: started.auth.clone(),
        pool: started.pool.clone(),
        jobs: started.jobs.clone(),
        clock: Some(source.clock()),
        env,
        limit,
    };
    let report = drive.run().await;
    drop(drive);
    let stopped = started.stop_until(Stop::Final, tokio::time::sleep(STOP_LIMIT)).await;
    match (report, stopped) {
        (Ok(report), Ok(())) => Ok(report),
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(anyhow!("the seed backend did not stop: {error:?}")),
    }
}

async fn in_place(
    inputs: &BackendInputs,
    handles: LiveHandles,
    env: SeedEnv,
    start_ms: i64,
    limit: Duration,
) -> anyhow::Result<SeedReport> {
    let source = Arc::new(SeedSource::new(start_ms, env.as_str()));
    let settings = Settings::default();
    let mut pool_settings =
        inputs.app.pool_settings(seed_pool_settings(settings.server_code.pool(), source, false, limit), inputs.package_config.clone())?;
    // The database keeps the clock of the system, so a timer of a seed call waits in system time (ruling 33).
    pool_settings.seed_timers = Some(SeedTimers(Arc::new(SystemClock)));
    let timer: Arc<dyn HookTimer> = Arc::new(SystemTimer);
    let pool = backend::start_pool(inputs.bundle.clone(), inputs.app.schema.clone(), pool_settings, timer)
        .await
        .with_context(|| format!("the server code of {} failed to load", inputs.app.dir.display()))?;
    pool.attach(handles.database.clone());
    pool.attach_seed(Arc::new(AuthSeedServices::new(handles.auth.clone(), handles.database.clone(), &inputs.app)));
    pool.attach_files(handles.files.clone());
    pool.attach_token_key(Arc::new(MasterTokenKey::of(&handles.auth)));
    pool.attach_mail(handles.mail.clone());
    pool.attach_push(handles.push.clone());
    pool.attach_package_secrets(Arc::new(AuthPackageSecrets::new(&handles.auth, &inputs.app)));
    let drive = Drive {
        app: &inputs.app,
        database: handles.database.clone(),
        auth: handles.auth.clone(),
        pool: pool.clone(),
        jobs: handles.jobs.clone(),
        clock: None,
        env,
        limit,
    };
    let report = drive.run().await;
    drop(drive);
    // The drop of a pool joins its threads: not on an async worker thread.
    tokio::task::spawn_blocking(move || drop(pool)).await.context("the seed pool did not end")?;
    report
}

/// The state of one run.
struct Drive<'a> {
    app: &'a App,
    database: Arc<Database>,
    auth: Arc<Auth>,
    pool: Arc<Pool>,
    jobs: Arc<Jobs>,
    /// The seed clock of a fresh run, which the drain moves; `None` in place.
    clock: Option<Arc<SeedClock>>,
    env: SeedEnv,
    limit: Duration,
}

/// Runs `work` on a blocking thread.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> anyhow::Result<T> {
    tokio::task::spawn_blocking(work).await.context("a blocking step of the seed run did not end")
}

impl Drive<'_> {
    async fn run(&self) -> anyhow::Result<SeedReport> {
        let (database, env) = (self.database.clone(), self.env.as_str().to_string());
        let run = blocking(move || database.begin_seed_run(&env)).await?.map_err(|error| anyhow!("the seed run did not start: {error}"))?;
        let ended_before = self.jobs.ended();
        match self.seed_all(run).await {
            Ok((seeded, deleted, kept)) => {
                self.end(run, None).await?;
                let report = SeedReport {
                    env: self.env.as_str().to_string(),
                    run,
                    state: "done".to_string(),
                    seeded,
                    deleted,
                    kept,
                    jobs_run: self.jobs.ended().saturating_sub(ended_before),
                };
                tracing::info!(
                    event = "seed_done",
                    env = %report.env,
                    run,
                    deleted,
                    kept,
                    jobs_run = report.jobs_run,
                    "seed_done: {}",
                    serde_json::to_string(&report).unwrap_or_default()
                );
                Ok(report)
            }
            Err(error) => {
                let mut text = format!("{error:#}");
                if self.clock.is_none() {
                    tracing::warn!(event = "seed_partly_done", env = %self.env.as_str(), run, "seed_partly_done: partly re-seeded; run the seed again");
                    text.push_str(" (partly re-seeded; run the seed again)");
                }
                if let Err(end_error) = self.end(run, Some(text.clone())).await {
                    tracing::error!("the failed seed run was not recorded: {end_error:#}");
                }
                Err(anyhow!(text))
            }
        }
    }

    async fn end(&self, run: i64, error: Option<String>) -> anyhow::Result<()> {
        let (database, env) = (self.database.clone(), self.env.as_str().to_string());
        blocking(move || database.end_seed_run(&env, run, error.as_deref()))
            .await?
            .map_err(|error| anyhow!("the end of the seed run was not recorded: {error}"))
    }

    /// The seeds in the order of the base set, each with its drain; then the clean-up. Gives the packages, the rows deleted
    /// and the rows kept.
    async fn seed_all(&self, run: i64) -> anyhow::Result<(Vec<String>, usize, usize)> {
        let with_seed = self.pool.registrations();
        let mut seeded = Vec::new();
        for package in &self.app.packages {
            if !with_seed.seeds.contains_key(&package.name) {
                continue;
            }
            let info = SeedRunInfo { env: self.env.clone(), run };
            self.pool.run_seed(&package.name, info, self.limit).await.map_err(|error| {
                anyhow!(
                    "seed_failed: the seed of the package {} (packages/{}/seed.ts) failed: {}",
                    package.name.as_str(),
                    package.name.as_str(),
                    call_text(&error)
                )
            })?;
            tracing::info!(event = "seed_ran", package = %package.name.as_str(), env = %self.env.as_str(), "seed_ran");
            seeded.push(package.name.as_str().to_string());
            self.drain().await?;
        }
        self.check_jobs().await?;
        let (deleted, kept) = self.clean(run).await?;
        Ok((seeded, deleted, kept))
    }

    /// Waits until no call and no `after` run is left. A fresh run also runs the jobs, and moves the seed clock to the next
    /// wait of a stalled call and to the next waiting job (rulings 9, 32, 33); an in-place run waits for its pool only
    /// (ruling 45).
    async fn drain(&self) -> anyhow::Result<()> {
        let Some(clock) = &self.clock else {
            self.pool.settled().await;
            return Ok(());
        };
        loop {
            let quiet = async {
                self.pool.settled().await;
                self.jobs.idle().await;
                self.pool.settled().await;
            };
            tokio::select! {
                () = quiet => {
                    let database = self.database.clone();
                    match blocking(move || database.next_job_at()).await?.map_err(|error| anyhow!("the next job was not read: {error}"))? {
                        Some(at) => clock.jump_to(at),
                        None => return Ok(()),
                    }
                }
                () = self.pool.stalled() => {
                    if let Some(at) = clock.earliest_sleep() {
                        clock.jump_to(at);
                    }
                    tokio::task::yield_now().await;
                }
            }
        }
    }

    /// A fresh run fails for a job that failed (ruling 9). An in-place run has no jobs of its own.
    async fn check_jobs(&self) -> anyhow::Result<()> {
        if self.clock.is_none() {
            return Ok(());
        }
        let database = self.database.clone();
        let failed = blocking(move || database.failed_jobs()).await?.map_err(|error| anyhow!("the failed jobs were not read: {error}"))?;
        match failed.first() {
            Some((package, name, attempts, error)) => {
                bail!("seed_job_failed: the job {package}/{name} failed after {attempts} attempts: {error}")
            }
            None => Ok(()),
        }
    }

    /// Deletes the rows that this run no longer seeds, the packages in reverse order (rulings 27, 44, 52). A user goes
    /// through the auth operation when no other (package, env) owns it; a row that cannot go keeps its mark and is logged.
    async fn clean(&self, run: i64) -> anyhow::Result<(usize, usize)> {
        let (mut deleted, mut kept) = (0, 0);
        let env = self.env.as_str().to_string();
        for package in self.app.packages.iter().rev() {
            let name = package.name.as_str().to_string();
            let database = self.database.clone();
            let (stale_name, stale_env) = (name.clone(), env.clone());
            let stale = blocking(move || database.stale_seeded(&stale_name, &stale_env, run))
                .await?
                .map_err(|error| anyhow!("the stale rows were not read: {error}"))?;
            let (users, rows): (Vec<_>, Vec<_>) = stale.into_iter().partition(|row| row.collection == "users");
            let (mut package_deleted, mut package_kept) = (0, 0);
            for user in users {
                if self.clean_user(&name, &env, &user.id).await? {
                    package_deleted += 1;
                } else {
                    package_kept += 1;
                }
            }
            if !rows.is_empty() {
                let database = self.database.clone();
                let clean_env = env.clone();
                let report = blocking(move || database.clean_seeded(&clean_env, rows))
                    .await?
                    .map_err(|error| anyhow!("the clean-up failed: {error}"))?;
                for (row, reason) in &report.kept {
                    tracing::warn!(event = "seed_clean_kept", package = %name, collection = %row.collection, id = %row.id, "seed_clean_kept: {reason}");
                }
                package_deleted += report.deleted;
                package_kept += report.kept.len();
            }
            if package_deleted + package_kept > 0 {
                tracing::info!(event = "seed_cleaned", package = %name, deleted = package_deleted, kept = package_kept, "seed_cleaned");
            }
            deleted += package_deleted;
            kept += package_kept;
        }
        Ok((deleted, kept))
    }

    /// Removes the seeded user `id` of (`package`, `env`): the user goes when no other pair owns it. `true` when the user
    /// went or was gone already; `false` when it stays.
    async fn clean_user(&self, package: &str, env: &str, id: &str) -> anyhow::Result<bool> {
        let (database, owner_id) = (self.database.clone(), id.to_string());
        let owners = blocking(move || database.seeded_owners("users", &owner_id))
            .await?
            .map_err(|error| anyhow!("the owners were not read: {error}"))?;
        let others = owners.iter().any(|(owner, owner_env)| owner != package || owner_env != env);
        if !others {
            match ops::user_delete(&self.auth, &Actor::System, id) {
                Ok(()) => {}
                Err(error) if error.code == "not_found" => {}
                Err(error) => {
                    tracing::warn!(event = "seed_clean_kept", package, collection = "users", id, "seed_clean_kept: {}", error.message);
                    return Ok(false);
                }
            }
        }
        let (database, package, env, id) = (self.database.clone(), package.to_string(), env.to_string(), id.to_string());
        blocking(move || database.unmark_seeded(&package, &env, "users", &id))
            .await?
            .map_err(|error| anyhow!("the mark was not removed: {error}"))?;
        Ok(true)
    }
}

/// The text of a failed top-level call: the code and the message of a thrown value with its stack, never a payload.
fn call_text(error: &CallError) -> String {
    match error {
        CallError::Thrown { code, reason, message, stack, .. } => {
            let mut text = String::new();
            if let Some(code) = code {
                text.push_str(code);
                text.push_str(": ");
            }
            text.push_str(message);
            if let Some(reason) = reason {
                text.push_str(" (");
                text.push_str(reason);
                text.push(')');
            }
            if !stack.is_empty() {
                text.push('\n');
                text.push_str(stack);
            }
            text
        }
        other => format!("{other:?}"),
    }
}

/// `SeedServices` over the auth service, the database and the app (rulings 5, 11, 12, 35, 36).
pub(crate) struct AuthSeedServices {
    auth: Arc<Auth>,
    database: Arc<Database>,
    /// The `seed-assets` directory of each local package.
    assets: BTreeMap<String, PathBuf>,
}

/// The most bytes of an asset (ruling 11).
const MAX_ASSET_BYTES: u64 = 32 * 1024 * 1024;

impl AuthSeedServices {
    pub(crate) fn new(auth: Arc<Auth>, database: Arc<Database>, app: &App) -> AuthSeedServices {
        let assets = app
            .packages
            .iter()
            .filter_map(|package| package.local_dir().map(|dir| (package.name.as_str().to_string(), dir.join("seed-assets"))))
            .collect();
        AuthSeedServices { auth, database, assets }
    }
}

fn refusal(error: &AuthError) -> SeedServiceError {
    SeedServiceError::new(error.code, &error.message)
}

fn storage(error: &impl std::fmt::Display) -> SeedServiceError {
    SeedServiceError::new("storage", &error.to_string())
}

fn seed_user(view: ferrobase_auth::service::UserView) -> SeedUser {
    SeedUser {
        id: view.id,
        email: view.email.unwrap_or_default(),
        name: view.name,
        username: view.username,
        role: view.role,
        superuser: view.superuser,
    }
}

/// The user `id`, or `None` when there is none.
fn find_by_id(auth: &Auth, id: &str) -> Result<Option<ferrobase_auth::service::UserView>, SeedServiceError> {
    match auth.user_view(id) {
        Ok(view) => Ok(Some(view)),
        Err(error) if error.code == "not_found" => Ok(None),
        Err(error) => Err(refusal(&error)),
    }
}

/// The user with the email address `email`, or `None`.
fn find_by_email(auth: &Auth, email: &str) -> Result<Option<ferrobase_auth::service::UserView>, SeedServiceError> {
    match auth.resolve_user(email) {
        Ok(id) => find_by_id(auth, &id),
        Err(error) if error.code == "not_found" => Ok(None),
        Err(error) => Err(refusal(&error)),
    }
}

async fn create_user_of(
    auth: &Auth,
    database: &Arc<Database>,
    package: ferrobase_data::PackageName,
    run: SeedRunInfo,
    args: SeedUserArgs,
) -> Result<SeedUser, SeedServiceError> {
    let id = args.id.clone().unwrap_or_else(|| seed_user_id(&args.email));
    let found = match find_by_id(auth, &id)? {
        Some(view) => Some(view),
        None => find_by_email(auth, &args.email)?,
    };
    let view = match found {
        None => {
            let create = UserCreate {
                id: Some(id.clone()),
                email: args.email.clone(),
                name: args.name.clone(),
                username: args.username.clone(),
                role: args.role.clone(),
                superuser: args.superuser,
                password: Some(args.password.as_str().to_string()),
                password_hash: None,
                invite: None,
            };
            ops::user_create(auth, &Actor::System, create).await.map_err(|error| refusal(&error))?.user
        }
        Some(found) => {
            let owner_id = found.id.clone();
            let owners = {
                let database = database.clone();
                tokio::task::spawn_blocking(move || database.seeded_owners("users", &owner_id))
                    .await
                    .map_err(|error| storage(&error))?
                    .map_err(|error| storage(&error))?
            };
            // A person's account is never taken, also with equal values (ruling 35).
            if owners.is_empty() {
                return Err(SeedServiceError::new(
                    "seed_user_not_seeded",
                    "a user with this email or id exists and no seed owns it; a seed never changes a person's account",
                ));
            }
            if found.id != id {
                return Err(SeedServiceError::new("conflict", "a seeded user with this email has another id"));
            }
            let values = SeedUserValues {
                email: args.email.clone(),
                name: args.name.clone(),
                username: args.username.clone(),
                role: args.role.clone(),
                superuser: args.superuser,
                password: Zeroizing::new(args.password.as_str().to_string()),
            };
            let reset = ops::seed_user_reset(auth, &found.id, values).await.map_err(|error| refusal(&error))?;
            tracing::debug!(event = "seed_user_reset", package = %package.as_str(), password_set = reset.password_set, "seed_user_reset");
            reset.user
        }
    };
    let (database, package_name, env, user_id) =
        (database.clone(), package.as_str().to_string(), run.env.as_str().to_string(), view.id.clone());
    tokio::task::spawn_blocking(move || database.mark_seeded(&package_name, &env, "users", &user_id, run.run))
        .await
        .map_err(|error| storage(&error))?
        .map_err(|error| storage(&error))?;
    Ok(seed_user(view))
}

async fn users_of(
    auth: &Auth,
    database: &Arc<Database>,
    seeded: Option<bool>,
    after: Option<String>,
    limit: u16,
) -> Result<Vec<SeedUserListed>, SeedServiceError> {
    let wanted = usize::from(limit);
    let mut cursor = after;
    let mut out: Vec<SeedUserListed> = Vec::new();
    loop {
        let page = auth.admin_users(cursor.clone(), u32::from(limit)).map_err(|error| refusal(&error))?;
        for user in page.users {
            let id = user.id.clone();
            let database = database.clone();
            let owners = tokio::task::spawn_blocking(move || database.seeded_owners("users", &id))
                .await
                .map_err(|error| storage(&error))?
                .map_err(|error| storage(&error))?;
            let is_seeded = !owners.is_empty();
            if seeded.is_some_and(|want| want != is_seeded) {
                continue;
            }
            out.push(SeedUserListed {
                user: SeedUser {
                    id: user.id,
                    email: user.email.unwrap_or_default(),
                    name: user.name,
                    username: user.username,
                    role: user.role,
                    superuser: user.superuser,
                },
                seeded: is_seeded,
            });
            if out.len() >= wanted {
                return Ok(out);
            }
        }
        match page.next {
            Some(next) => cursor = Some(next),
            None => return Ok(out),
        }
    }
}

async fn delete_user_of(
    auth: &Auth,
    database: &Arc<Database>,
    package: ferrobase_data::PackageName,
    run: SeedRunInfo,
    email: String,
) -> Result<bool, SeedServiceError> {
    let id = match auth.resolve_user(&email) {
        Ok(id) => id,
        Err(error) if error.code == "not_found" => return Ok(false),
        Err(error) => return Err(refusal(&error)),
    };
    let (db, owner_id) = (database.clone(), id.clone());
    let owners = tokio::task::spawn_blocking(move || db.seeded_owners("users", &owner_id))
        .await
        .map_err(|error| storage(&error))?
        .map_err(|error| storage(&error))?;
    let (own_package, own_env) = (package.as_str(), run.env.as_str());
    if owners.iter().any(|(owner, env)| owner != own_package || env != own_env) {
        return Err(SeedServiceError::new("seed_user_seeded_by_other", "another package or environment seeded this user"));
    }
    ops::user_delete(auth, &Actor::System, &id).map_err(|error| refusal(&error))?;
    let (db, package_name, env) = (database.clone(), own_package.to_string(), own_env.to_string());
    tokio::task::spawn_blocking(move || db.unmark_seeded(&package_name, &env, "users", &id))
        .await
        .map_err(|error| storage(&error))?
        .map_err(|error| storage(&error))?;
    Ok(true)
}

/// The path of an asset (ruling 11): 1 to 8 segments of `[A-Za-z0-9._-]{1,64}`, none of them `.` or `..`, at most 255
/// bytes. A leading or a double slash gives an empty segment, so an absolute path is refused here.
fn check_asset_path(path: &str) -> Result<(), SeedServiceError> {
    let bad = |message: &str| Err(SeedServiceError::new("seed_asset_path", message));
    if path.is_empty() || path.len() > 255 {
        return bad("the path of an asset is 1 to 255 bytes");
    }
    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() > 8 {
        return bad("the path of an asset has at most 8 segments");
    }
    for segment in segments {
        let ok = (1..=64).contains(&segment.len())
            && segment != "."
            && segment != ".."
            && segment.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
        if !ok {
            return bad("each segment of the path of an asset is 1 to 64 of letters, digits, '.', '_' and '-', and not '.' or '..'");
        }
    }
    Ok(())
}

/// The bytes of `<root>/<path>` (`root` is the `seed-assets` directory of the package, or `None` for a Rust package).
fn read_asset(root: Option<&Path>, path: &str) -> Result<Bytes, SeedServiceError> {
    use std::io::Read as _;
    check_asset_path(path)?;
    let not_found = || SeedServiceError::new("not_found", "there is no such asset");
    let Some(root) = root else { return Err(not_found()) };
    let canonical = |path: &Path| match std::fs::canonicalize(path) {
        Ok(found) => Ok(found),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(not_found()),
        Err(error) => Err(storage(&error)),
    };
    let root = canonical(root)?;
    let file = canonical(&root.join(path))?;
    // A link that leads out of the directory (and a link to the asset of another package) is refused.
    if !file.starts_with(&root) {
        return Err(SeedServiceError::new("seed_asset_path", "the asset is not inside the seed-assets directory of the package"));
    }
    let opened = std::fs::File::open(&file).map_err(|error| storage(&error))?;
    let metadata = opened.metadata().map_err(|error| storage(&error))?;
    if !metadata.is_file() {
        return Err(not_found());
    }
    if metadata.len() > MAX_ASSET_BYTES {
        return Err(SeedServiceError::new("seed_asset_too_large", "an asset is at most 32 MiB"));
    }
    let mut bytes = Vec::new();
    opened.take(MAX_ASSET_BYTES + 1).read_to_end(&mut bytes).map_err(|error| storage(&error))?;
    if u64::try_from(bytes.len()).is_ok_and(|len| len > MAX_ASSET_BYTES) {
        return Err(SeedServiceError::new("seed_asset_too_large", "an asset is at most 32 MiB"));
    }
    Ok(Bytes::from(bytes))
}

impl SeedServices for AuthSeedServices {
    fn create_user(
        &self,
        package: ferrobase_data::PackageName,
        run: SeedRunInfo,
        args: SeedUserArgs,
    ) -> SeedFuture<Result<SeedUser, SeedServiceError>> {
        let (auth, database) = (self.auth.clone(), self.database.clone());
        Box::pin(async move { create_user_of(&auth, &database, package, run, args).await })
    }

    fn user(&self, email: String) -> SeedFuture<Result<Option<SeedUser>, SeedServiceError>> {
        let auth = self.auth.clone();
        Box::pin(async move { Ok(find_by_email(&auth, &email)?.map(seed_user)) })
    }

    fn users(&self, seeded: Option<bool>, after: Option<String>, limit: u16) -> SeedFuture<Result<Vec<SeedUserListed>, SeedServiceError>> {
        let (auth, database) = (self.auth.clone(), self.database.clone());
        Box::pin(async move { users_of(&auth, &database, seeded, after, limit).await })
    }

    fn delete_user(
        &self,
        package: ferrobase_data::PackageName,
        run: SeedRunInfo,
        email: String,
    ) -> SeedFuture<Result<bool, SeedServiceError>> {
        let (auth, database) = (self.auth.clone(), self.database.clone());
        Box::pin(async move { delete_user_of(&auth, &database, package, run, email).await })
    }

    fn asset(&self, package: ferrobase_data::PackageName, path: String) -> SeedFuture<Result<Bytes, SeedServiceError>> {
        let root = self.assets.get(package.as_str()).cloned();
        Box::pin(
            async move { tokio::task::spawn_blocking(move || read_asset(root.as_deref(), &path)).await.map_err(|error| storage(&error))? },
        )
    }
}

/// What the hidden command `ferrobase-test seed-run` takes (feature `test-support`).
#[cfg(feature = "test-support")]
pub struct SeedForTests {
    /// The app directory.
    pub app: PathBuf,
    /// The data directory: the scratch directory of a fresh run, or the directory of the backend of an in-place run.
    pub dir: PathBuf,
    /// `--env`.
    pub env: Option<String>,
    /// True for an in-place run on the database of `dir`.
    pub in_place: bool,
    /// The time of the system, in ms, for `seed.clock = today` (`--test-system-now-ms`).
    pub system_now_ms: Option<i64>,
    /// `--seed-limit-ms`.
    pub limit_ms: Option<u64>,
}

/// Runs the seeds as the hidden command does, and gives the report as JSON text (feature `test-support`).
///
/// # Errors
///
/// The errors of `run_seeds`, and of the settings and of the load of the app.
#[cfg(feature = "test-support")]
pub async fn seed_for_tests(args: SeedForTests) -> anyhow::Result<String> {
    use std::os::unix::fs::PermissionsExt as _;
    let SeedForTests { app, dir, env, in_place, system_now_ms, limit_ms } = args;
    if !in_place {
        std::fs::create_dir_all(&dir).with_context(|| format!("cannot make {}", dir.display()))?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).context("cannot protect the scratch directory")?;
    }
    let mut registry = crate::serve_settings::registry()?;
    let start = crate::AuthStart { flags: vec![("http.publicUrl".to_string(), "http://127.0.0.1:1".to_string())], ..Default::default() };
    let layers = crate::serve_settings::layers(&dir, Some(&app), None, &start)?;
    let settings = Settings::default();
    let rust = crate::rust_packages_of(&settings)?;
    let (auth_settings, env_values) = crate::load_auth_settings(layers.clone(), &registry)?;
    let loaded = App::load(&app, &auth_settings.manager_roles, rust.clone()).await?;
    let package_settings = crate::package_settings::resolve_package_settings(&loaded, &layers, &mut registry)?;
    let secret_keys: Vec<String> = registry.secret_keys().map(String::from).collect();
    let inputs = BackendInputs::load(&app, &auth_settings.manager_roles, rust, package_settings.config).await?;
    let env = crate::seed_settings::seed_env_of(env.as_deref(), &layers, &registry, "test")?;
    let limit = crate::seed_settings::seed_limit_of(limit_ms, &layers, &registry)?;
    let system_now = system_now_ms.unwrap_or_else(|| {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(0))
    });
    let start_ms = crate::seed_settings::seed_start_of(&layers, &registry)?.start_ms(system_now);
    let report = if in_place {
        let defaults = Settings::default();
        let auth_inputs = auth_inputs_of(&dir, auth_settings, env_values, secret_keys)?;
        let started = tokio::task::block_in_place(|| backend::start_backend_with(&inputs, &dir, &auth_inputs, &defaults, |_| {}))
            .map_err(backend::StartFailure::into_error)?;
        let handles = started.live_handles();
        let run = SeedRun { inputs: &inputs, kind: RunKind::InPlace(handles), env, start_ms, limit };
        let report = run_seeds(run).await;
        let stopped = started.stop_until(Stop::Final, tokio::time::sleep(STOP_LIMIT)).await;
        let report = report?;
        stopped.map_err(|error| anyhow!("the backend did not stop: {error:?}"))?;
        report
    } else {
        let defaults = Settings::default();
        let kind = RunKind::Fresh(Box::new(FreshRun {
            dir: &dir,
            auth: auth_settings,
            env_values,
            secret_keys,
            files: defaults.files,
            mail: defaults.mail,
            push: defaults.push,
        }));
        run_seeds(SeedRun { inputs: &inputs, kind, env, start_ms, limit }).await?
    };
    Ok(serde_json::to_string(&report)?)
}
