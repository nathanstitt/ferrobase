//! The seed run in the binary (plan 4d, Task 6): a fresh run (a new database, a serial pool, a drain that moves the seed
//! clock) and an in-place run (the database of a running backend, a seed pool that is not serial, the system clock), the
//! seed services of `ctx.users` and `ctx.assets`, and the clean-up of the rows that a run no longer seeds.
//!
//! The seed services are attached only to a seed pool: the pool of `serve` and `dev` has none, so a call of a normal
//! request gets `unavailable_here` for `ctx.users` and `ctx.assets`.
//!
//! A seed run binds no listener and starts no Rust package, so two paths that would deadlock the serial pool cannot
//! happen here: a job or an `after` run that fetches a route of its own server, and a Rust package that calls a registry
//! inside a call. The seed of a Rust package (Task 11) keeps both out: its `SeedContext` holds no pool (a registry call is
//! not possible), it runs on the tasks of the run with no JS call (in a fresh run it holds the one place of the serial pool
//! but runs no call on it), and the run starts no service of the package. The call limit of a seed (`seed.limitMs`) also
//! ends a Rust seed that does not return.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Weak},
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
    Database, HookTimer, PackageName, SystemClock,
    files::Files,
    package_scope::{PackageDb, PackageScope},
    seed::{SeedClock, SeedSource, day_text, seed_user_id},
};
use ferrobase_js::{
    CallError, Class, Jobs, Pool, PoolSettings, SeedTimers,
    seed::{SeedClockInfo, SeedEnv, SeedFuture, SeedRunInfo, SeedServiceError, SeedServices, SeedUser, SeedUserArgs, SeedUserListed},
};
use ferrobase_packages::{
    package_data::PackageFiles,
    rust_package::{RustPackage, SeedContext, SeedEnd},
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
    server_code_settings::ServerCodeSettings,
    thumbs_bridge::AppThumbService,
    thumbs_http::ThumbWork,
};

/// The start of the text of a failed in-place run; the error of the cause follows it.
pub(crate) const PARTLY_DONE: &str = "partly re-seeded; run the seed again: ";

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
    /// The one convert service of the running server: a seed may convert, as a job may.
    pub convert: Arc<ferrobase_convert::service::Convert>,
    /// The one thumbnail work of the running server, for `files.get` with `thumb` of a seed.
    pub thumbs: Arc<ThumbWork>,
    pub jobs: Arc<Jobs>,
    /// The after runner of the backend: it runs the `after` rows of the commits of an in-place run (ruling 45).
    pub after: Arc<Jobs>,
    /// The timer of the limits of the backend: the seed pool shares it with the writer (a hook deadline of the writer is on
    /// this clock; with the timer of the system it would be a deadline of another clock in a held-limits test).
    pub timer: Arc<dyn HookTimer>,
}

impl LiveHandles {
    /// Weak handles: the control op of a backend keeps these, so that it does not hold the auth service (its owner), the
    /// job runner or the database open after the backend stopped.
    pub(crate) fn downgrade(&self) -> LiveWeak {
        LiveWeak {
            database: Arc::downgrade(&self.database),
            auth: Arc::downgrade(&self.auth),
            files: Arc::downgrade(&self.files),
            mail: Arc::downgrade(&self.mail),
            push: Arc::downgrade(&self.push),
            convert: Arc::downgrade(&self.convert),
            thumbs: self.thumbs.clone(),
            jobs: Arc::downgrade(&self.jobs),
            after: Arc::downgrade(&self.after),
            timer: self.timer.clone(),
        }
    }
}

/// [`LiveHandles`] that do not own what they name.
pub(crate) struct LiveWeak {
    database: Weak<Database>,
    auth: Weak<Auth>,
    files: Weak<Files>,
    mail: Weak<MailService>,
    push: Weak<PushService>,
    convert: Weak<ferrobase_convert::service::Convert>,
    thumbs: Arc<ThumbWork>,
    jobs: Weak<Jobs>,
    after: Weak<Jobs>,
    timer: Arc<dyn HookTimer>,
}

impl LiveWeak {
    /// The handles, or `None` when the backend stopped.
    pub(crate) fn upgrade(&self) -> Option<LiveHandles> {
        Some(LiveHandles {
            database: self.database.upgrade()?,
            auth: self.auth.upgrade()?,
            files: self.files.upgrade()?,
            mail: self.mail.upgrade()?,
            push: self.push.upgrade()?,
            convert: self.convert.upgrade()?,
            thumbs: self.thumbs.clone(),
            jobs: self.jobs.upgrade()?,
            after: self.after.upgrade()?,
            timer: self.timer.clone(),
        })
    }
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
    /// The timer of the hook limits of the caller's start (`crate::hook_timer` of its settings): the seed pool and the
    /// writer of the run share it, as an in-place run shares the timer of its backend. It is the real clock, except in a
    /// start of the tests with `serve --test-held-limits` or `seed --test-held-limits`, where a hook of the run ends by
    /// its work, never by the speed of the machine.
    pub timer: Arc<dyn HookTimer>,
}

/// The limit of each seed call of a run (`seed.limitMs`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct SeedLimit {
    /// The time of the limit.
    pub time: Duration,
    /// The test seam `--test-seed-limit-on-signal` (feature `test-support`): a Rust seed meets its limit when it calls
    /// `SeedContext::at_limit_for_tests`, and has no timer. A JS seed keeps the timer of `time`.
    #[cfg(feature = "test-support")]
    pub on_signal: bool,
}

impl SeedLimit {
    /// The limit of `time`, on its timer.
    pub(crate) fn timer(time: Duration) -> SeedLimit {
        SeedLimit {
            time,
            #[cfg(feature = "test-support")]
            on_signal: false,
        }
    }

    /// The signal that ends a Rust seed in place of the timer: the test seam of [`SeedLimit::on_signal`]. It holds no
    /// borrow of `end`, whose receiver is not `Sync`, so an await can hold it.
    #[cfg(feature = "test-support")]
    fn signal(self, end: &SeedEnd) -> Option<impl Future<Output = ()> + Send + 'static> {
        self.on_signal.then(|| end.at_limit_for_tests())
    }

    /// A build with no test seam has no signal: the timer ends each Rust seed.
    #[cfg(not(feature = "test-support"))]
    fn signal(self, _end: &SeedEnd) -> Option<std::future::Pending<()>> {
        None
    }

    /// Runs the seed of a Rust package under the limit: `None` when the seed meets the limit, at `signal` when there is
    /// one, else at the timer. The future of the seed is dropped when this returns.
    async fn bound<T>(self, signal: Option<impl Future<Output = ()>>, seed: impl Future<Output = T>) -> Option<T> {
        match signal {
            Some(signal) => tokio::select! {
                outcome = seed => Some(outcome),
                () = signal => None,
            },
            None => tokio::time::timeout(self.time, seed).await.ok(),
        }
    }
}

/// One run of the seeds.
pub(crate) struct SeedRun<'a> {
    pub inputs: &'a BackendInputs,
    pub kind: RunKind<'a>,
    pub env: SeedEnv,
    pub start_ms: i64,
    /// The minutes that the seed's local midnight comes before UTC midnight (`seed.utcOffsetMinutes`).
    pub utc_offset_minutes: i16,
    pub limit: SeedLimit,
    /// The server-code settings of the operator (memory, call limits, allowed ranges): the seed pool takes them, with only
    /// the seed overrides of [`seed_pool_settings`] on top.
    pub server_code: ServerCodeSettings,
    /// The engine counts of the start that runs the seeds: the seed pool gets them (ruling 6 of plan 9-0). A command
    /// with no server gives a new value.
    pub counts: Arc<ferrobase_js::EngineCounts>,
}

/// What a run did.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SeedReport {
    pub env: String,
    pub run: i64,
    pub state: String,
    pub seeded: Vec<String>,
    /// The rows and the users that the run deleted.
    pub deleted: usize,
    /// The rows and the users that the run could not delete (a `restrict` relation, a refusal).
    pub kept: usize,
    /// The users that the run only let go: another (package, env) still owns them, so they stay.
    pub released: usize,
    /// The jobs that the run ran: those of a fresh run. An in-place run has none of its own: the jobs of the rows that it
    /// writes run on the backend of the server (ruling 45).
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
    let SeedRun { inputs, kind, env, start_ms, utc_offset_minutes, limit, server_code, counts } = run;
    let terms = Terms { env, start_ms, utc_offset_minutes, limit };
    match kind {
        RunKind::Fresh(fresh_run) => {
            let FreshRun { dir, auth, env_values, secret_keys, files, mail, push, timer } = *fresh_run;
            // A fresh run makes the database: a directory that has one already is a caller's mistake, and the seed clock
            // must not write into a live database.
            if dir.join("db").exists() {
                bail!("seed_dir_not_empty: {} holds a database already; a fresh seed run needs an empty directory", dir.display());
            }
            // The other fields are the defaults, not those of the caller: the `settings.test` seams of the caller
            // (`TestSeams`: held limits, holds and the like) do not reach a fresh seed run. The timer of the caller's
            // limits comes in as `timer` (FreshPool), not through these settings.
            let settings = Settings { files, mail, push, server_code, ..Settings::default() };
            let auth = FreshAuth { settings: auth, env_values, secret_keys };
            fresh(inputs, dir, auth, FreshPool { settings, counts: &counts, timer }, terms).await
        }
        RunKind::InPlace(handles) => in_place(inputs, handles, server_code, &counts, terms).await,
    }
}

/// What a fresh run and an in-place run take from the `SeedRun`: the environment, the seed clock and the call limit.
struct Terms {
    env: SeedEnv,
    start_ms: i64,
    utc_offset_minutes: i16,
    limit: SeedLimit,
}

/// Runs `work`, which blocks (a start of the backend: migrations, a stop that waits, a pool that joins its threads), so that
/// no other task waits behind it on this worker. `work` borrows the inputs, so it cannot go to `spawn_blocking`;
/// `block_in_place` hands the worker's queue to another worker. A current-thread runtime has no other worker: `work` runs
/// in place, as `serve` runs its own start.
pub(crate) fn off_the_workers<T>(work: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(work),
        _ => work(),
    }
}

/// The `AuthInputs` of a data directory: the master key as the directory and the env give it.
/// Auth reads the system time: the clock of auth in a process with no shifted clock (`serve`, `dev`, the commands).
pub(crate) fn auth_inputs_of(dir: &Path, settings: AuthSettings, env: EnvValues, secret_keys: Vec<String>) -> anyhow::Result<AuthInputs> {
    auth_inputs_on(dir, FreshAuth { settings, env_values: env, secret_keys }, Arc::new(ferrobase_sync::time::SystemTimer))
}

/// [`auth_inputs_of`] with auth on `timer`.
fn auth_inputs_on(dir: &Path, auth: FreshAuth, timer: Arc<dyn ferrobase_sync::time::Timer>) -> anyhow::Result<AuthInputs> {
    let FreshAuth { settings, env_values, secret_keys } = auth;
    let wrapped = crate::rust_packages::wrapped_tables()?;
    let master = MasterKey::load(dir, &env_values, &wrapped).map_err(|error| anyhow!(error.message))?;
    Ok(AuthInputs::new(dir, settings, env_values, secret_keys, master, wrapped, timer))
}

/// The auth parts of a fresh run, before its seed clock exists: the run makes its `AuthInputs` on that clock.
struct FreshAuth {
    settings: AuthSettings,
    env_values: EnvValues,
    secret_keys: Vec<String>,
}

/// The settings of the backend of a fresh run, the engine counts that its seed pool gets, and the timer of its hook limits
/// ([`FreshRun::timer`]).
struct FreshPool<'a> {
    settings: Settings,
    counts: &'a Arc<ferrobase_js::EngineCounts>,
    timer: Arc<dyn HookTimer>,
}

async fn fresh(inputs: &BackendInputs, dir: &Path, auth: FreshAuth, pool: FreshPool<'_>, terms: Terms) -> anyhow::Result<SeedReport> {
    let FreshPool { settings, counts, timer } = pool;
    let Terms { env, start_ms, utc_offset_minutes, limit } = terms;
    let anchor = SeedClockInfo { day: day_text(start_ms), utc_offset_minutes };
    let source = Arc::new(SeedSource::new(start_ms, env.as_str()));
    // One rule (Task 5b fix round 1): the auth writes of a seed use the clock that auth reads in that process. A fresh run's
    // database is on the seed clock, so its auth is too: users, keys and tokens of the snapshot carry seed-clock times.
    let auth_inputs = &auth_inputs_on(dir, auth, source.clock())?;
    let mut settings = Settings { seed: Some(source.clone()), ..settings };
    settings.server_code.public_url = Some(auth_inputs.settings.public_url.clone());
    let base = seed_pool_settings(settings.server_code.pool(), source.clone(), true, limit.time);
    let pool_settings = inputs.app.pool_settings(base, inputs.package_config.clone(), counts)?;
    let pool = backend::start_pool(inputs.bundle.clone(), inputs.app.schema.clone(), pool_settings, timer.clone())
        .await
        .with_context(|| format!("the server code of {} failed to load", inputs.app.dir.display()))?;
    // A seed run is one start of its own: it has its own convert service, and none of a running server.
    let convert = Arc::new(crate::convert_settings::service_of(settings.convert)?);
    let started = off_the_workers(|| {
        let opened = backend::open_backend(inputs, dir, &settings, pool, timer)?;
        let with = backend::ServiceSettings {
            files: &settings.files,
            mail: &settings.mail,
            push: &settings.push,
            convert: &convert,
            thumbs: &Arc::new(ThumbWork::new()),
            keep_mail: None,
        };
        backend::finish_backend(opened, inputs, auth_inputs, &with, None)
    })
    .map_err(backend::StartFailure::into_error)?;
    let services = Arc::new(AuthSeedServices::new(started.auth.clone(), started.database.clone(), &inputs.app));
    started.pool.attach_seed(services.clone());
    let drive = Drive {
        app: &inputs.app,
        source: source.clone(),
        services,
        database: started.database.clone(),
        auth: started.auth.clone(),
        files: started.files.clone(),
        pool: started.pool.clone(),
        jobs: started.jobs.clone(),
        after: started.after.clone(),
        clock: Some(source.clock()),
        env,
        anchor,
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
    mut server_code: ServerCodeSettings,
    counts: &Arc<ferrobase_js::EngineCounts>,
    terms: Terms,
) -> anyhow::Result<SeedReport> {
    server_code.public_url = Some(handles.auth.settings().public_url.clone());
    let Terms { env, start_ms, utc_offset_minutes, limit } = terms;
    let anchor = SeedClockInfo { day: day_text(start_ms), utc_offset_minutes };
    let source = Arc::new(SeedSource::new(start_ms, env.as_str()));
    let base = seed_pool_settings(server_code.pool(), source.clone(), false, limit.time);
    let mut pool_settings = inputs.app.pool_settings(base, inputs.package_config.clone(), counts)?;
    // The database keeps the clock of the system, so a timer of a seed call waits in system time (ruling 33).
    pool_settings.seed_timers = Some(SeedTimers(Arc::new(SystemClock)));
    let timer = handles.timer.clone();
    let pool = backend::start_pool(inputs.bundle.clone(), inputs.app.schema.clone(), pool_settings, timer)
        .await
        .with_context(|| format!("the server code of {} failed to load", inputs.app.dir.display()))?;
    // The `after` runs of the commits of this run are those of the pool of the backend (ruling 45): the seed pool does not
    // replace the set of `after` hooks of the database.
    pool.defer_after_hooks();
    pool.attach(handles.database.clone());
    let services = Arc::new(AuthSeedServices::new(handles.auth.clone(), handles.database.clone(), &inputs.app));
    pool.attach_seed(services.clone());
    pool.attach_files(handles.files.clone());
    pool.attach_thumbs(Arc::new(AppThumbService { work: handles.thumbs.clone(), clock: Arc::new(SystemClock) }));
    pool.attach_token_key(Arc::new(MasterTokenKey::of(&handles.auth)));
    pool.attach_mail(handles.mail.clone());
    // No read of the audit log (`attach_auth_events`): a seed has no caller, so `ctx.auth.events` has no place in it.
    pool.attach_push(handles.push.clone());
    // The same one convert service as the server: an in-place seed shares its places, as the fresh run has its own.
    pool.attach_convert(Arc::new(crate::convert_bridge::AppConvertService(handles.convert.clone())));
    pool.attach_package_secrets(Arc::new(AuthPackageSecrets::new(&handles.auth, &inputs.app)));
    let drive = Drive {
        app: &inputs.app,
        source,
        services,
        database: handles.database.clone(),
        auth: handles.auth.clone(),
        files: handles.files.clone(),
        pool: pool.clone(),
        jobs: handles.jobs.clone(),
        after: handles.after.clone(),
        clock: None,
        env,
        anchor,
        limit,
    };
    let report = drive.run().await;
    drop(drive);
    // The drop of a pool joins its threads: not on an async worker thread.
    ferrobase_log::spawn_blocking(move || drop(pool)).await.context("the seed pool did not end")?;
    report
}

/// The state of one run.
struct Drive<'a> {
    app: &'a App,
    /// The seed source and the seed services of the run: the seed of a Rust package gets them in its `SeedContext`.
    source: Arc<SeedSource>,
    services: Arc<AuthSeedServices>,
    database: Arc<Database>,
    auth: Arc<Auth>,
    /// The files service of the backend: the seed of a Rust package gets it in its `SeedContext` (plan mail-2, B12).
    files: Arc<Files>,
    pool: Arc<Pool>,
    jobs: Arc<Jobs>,
    /// The after runner of the backend (ruling 8 of g88): the drain waits for it.
    after: Arc<Jobs>,
    /// The seed clock of a fresh run, which the drain moves; `None` in place.
    clock: Option<Arc<SeedClock>>,
    env: SeedEnv,
    /// The anchor of `ctx.clock`: the UTC day of the start of the seed clock and `seed.utcOffsetMinutes`. It is the same for
    /// each package of the run.
    anchor: SeedClockInfo,
    limit: SeedLimit,
}

/// Runs `work` on a blocking thread.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> anyhow::Result<T> {
    ferrobase_log::spawn_blocking(work).await.context("a blocking step of the seed run did not end")
}

impl Drive<'_> {
    async fn run(&self) -> anyhow::Result<SeedReport> {
        let (database, env) = (self.database.clone(), self.env.as_str().to_string());
        let run = blocking(move || database.begin_seed_run(&env)).await?.map_err(|error| anyhow!("the seed run did not start: {error}"))?;
        match self.seed_all(run).await {
            Ok((seeded, cleaned)) => {
                self.end(run, None).await?;
                // The jobs of a fresh run are its own (its runner is the only one on the database); the runner of the server
                // runs the jobs of an in-place run, and it counts its jobs for others too.
                let jobs_run = if self.clock.is_some() { self.jobs.ended() } else { 0 };
                let report = SeedReport {
                    env: self.env.as_str().to_string(),
                    run,
                    state: "done".to_string(),
                    seeded,
                    deleted: cleaned.deleted,
                    kept: cleaned.kept,
                    released: cleaned.released,
                    jobs_run,
                };
                tracing::info!(
                    event = "seed_done",
                    env = %report.env,
                    run,
                    utc_offset_minutes = self.anchor.utc_offset_minutes,
                    deleted = report.deleted,
                    kept = report.kept,
                    released = report.released,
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
                    text = format!("{PARTLY_DONE}{text}");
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
    async fn seed_all(&self, run: i64) -> anyhow::Result<(Vec<String>, Cleaned)> {
        let with_seed = self.pool.registrations();
        let mut seeded = Vec::new();
        for package in &self.app.packages {
            let info = SeedRunInfo { env: self.env.clone(), run, clock: self.anchor.clone() };
            if let Some(rust) = package.rust() {
                if !rust.decl().has_seed {
                    continue;
                }
                self.seed_rust(&package.name, rust, info).await?;
            } else if with_seed.seeds.contains_key(&package.name) {
                self.pool.run_seed(&package.name, info, self.limit.time).await.map_err(|error| {
                    anyhow!(
                        "seed_failed: the seed of the package {} (packages/{}/seed.ts) failed: {}",
                        package.name.as_str(),
                        package.name.as_str(),
                        call_text(&error)
                    )
                })?;
            } else {
                continue;
            }
            tracing::info!(event = "seed_ran", package = %package.name.as_str(), env = %self.env.as_str(), "seed_ran");
            seeded.push(package.name.as_str().to_string());
            self.drain().await?;
            // In the drain (ruling 9): a failed job stops the run before the seed of the next package.
            self.check_jobs().await?;
        }
        let cleaned = self.clean(run).await?;
        Ok((seeded, cleaned))
    }

    /// The seed of a Rust package (ruling 37), whether the package is active or not: no service of it starts. The seed gets
    /// the scope of its package on the database, and it holds no pool, so it cannot wait for the serial seed pool. The call
    /// limit ends a seed that does not return.
    ///
    /// In a fresh run the seed holds the one place of the serial pool for its whole run (ruling 32): the `after` runs that
    /// its writes start and the claims of the job runner wait until it ends, so they draw no id and no time between its
    /// draws. When the seed ends (in each way), its context ends: each later put fails with `seed_ended`. The run then waits
    /// until the blocking work of the seed has dropped each clone of the context, before it frees the place and before the
    /// caller records the run; so no write of the seed comes after a failed run is recorded.
    async fn seed_rust(&self, name: &PackageName, rust: &Arc<dyn RustPackage>, info: SeedRunInfo) -> anyhow::Result<()> {
        let place = match self.clock {
            Some(_) => Some(self.pool.place(Class::Job).await.context("the seed pool ended before the Rust seed got its place")?),
            None => None,
        };
        let outcome = self.seed_rust_held(name, rust, info).await;
        drop(place);
        outcome
    }

    /// [`Drive::seed_rust`] after its place.
    async fn seed_rust_held(&self, name: &PackageName, rust: &Arc<dyn RustPackage>, info: SeedRunInfo) -> anyhow::Result<()> {
        let decl = rust.decl();
        let access = self.app.access().context("the packages of the app have no access table")?;
        let scope = PackageScope {
            package: name.clone(),
            private_tables: decl.private_tables.iter().map(|table| table.to_ascii_lowercase()).collect::<BTreeSet<_>>(),
            access: Arc::new(access),
        };
        let services: Arc<dyn SeedServices> = self.services.clone();
        let (cx, end) = SeedContext::new(
            name.clone(),
            PackageDb::new(self.database.clone(), scope),
            self.database.clone(),
            info,
            self.source.clone(),
            services,
        );
        let cx = cx.with_files(PackageFiles::new(self.files.clone()));
        let Some(seed) = rust.seed(cx) else {
            bail!("seed_failed: the Rust package {name} says that it has a seed (has_seed) and gives none (seed_missing)");
        };
        // The future of the seed drops at the end of this statement, with its clone of the context.
        let outcome = self.limit.bound(self.limit.signal(&end), seed).await;
        end.end();
        if outcome.is_none() {
            tracing::warn!(package = %name, "seed_rust_stopping: the Rust seed met seed.limitMs; the run waits until its blocking work stops");
        }
        blocking(move || end.wait_stopped()).await?;
        match outcome {
            Some(Ok(())) => Ok(()),
            Some(Err(error)) => bail!("seed_failed: the seed of the Rust package {name} failed: {error}"),
            None => {
                bail!(
                    "seed_failed: the seed of the Rust package {name} did not end within {} ms (seed.limitMs)",
                    self.limit.time.as_millis()
                )
            }
        }
    }

    /// Waits until no `after` run runs or is due. A fresh run also runs the jobs, and moves the seed clock to the next
    /// wait of a stalled call and to the next waiting job or `after` run (rulings 9, 32, 33); an in-place run waits for
    /// the after runner of the backend only (ruling 45), and an `after` run that waits for a later retry does not hold it.
    async fn drain(&self) -> anyhow::Result<()> {
        let Some(clock) = &self.clock else {
            self.after.idle().await;
            return Ok(());
        };
        loop {
            let quiet = async {
                self.after.idle().await;
                self.jobs.idle().await;
                self.after.idle().await;
            };
            tokio::select! {
                () = quiet => {
                    let database = self.database.clone();
                    let next = blocking(move || -> Result<Option<i64>, ferrobase_data::QueryError> {
                        let job = database.next_job_at(ferrobase_data::JobKind::Job)?;
                        let after = database.next_job_at(ferrobase_data::JobKind::After)?;
                        Ok(job.into_iter().chain(after).min())
                    })
                    .await?;
                    match next.map_err(|error| anyhow!("the next job was not read: {error}"))? {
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
        // A run whose end the writer refused left its row `running`, so it is in no failed row.
        let unended = self.jobs.unended();
        let total = failed.len() + usize::try_from(self.jobs.unended_total()).unwrap_or(usize::MAX - failed.len());
        if total == 0 {
            return Ok(());
        }
        let named: Vec<String> = failed
            .iter()
            .map(|(package, name, attempts, error)| format!("{package}/{name} (after {attempts} attempts: {error})"))
            .chain(unended.iter().map(|run| format!("{}/{} (the end of its run was not stored: {})", run.package, run.name, run.error)))
            .take(MAX_JOBS_NAMED)
            .collect();
        let more = total.saturating_sub(named.len());
        let rest = if more > 0 { format!("; and {more} more") } else { String::new() };
        bail!("seed_job_failed: {total} job(s) failed: {}{rest}", named.join("; "))
    }

    /// Deletes the rows that this run no longer seeds, the packages in reverse order (rulings 27, 44, 52). A user goes
    /// through the auth operation when no other (package, env) owns it; a row that cannot go keeps its mark and is logged.
    async fn clean(&self, run: i64) -> anyhow::Result<Cleaned> {
        let mut total = Cleaned::default();
        let env = self.env.as_str().to_string();
        for package in self.app.packages.iter().rev() {
            let name = package.name.as_str().to_string();
            let database = self.database.clone();
            let (stale_name, stale_env) = (name.clone(), env.clone());
            let stale = blocking(move || database.stale_seeded(&stale_name, &stale_env, run))
                .await?
                .map_err(|error| anyhow!("the stale rows were not read: {error}"))?;
            let (users, rows): (Vec<_>, Vec<_>) = stale.into_iter().partition(|row| row.collection == "users");
            let mut package = Cleaned::default();
            for user in users {
                match self.clean_user(&name, &env, &user.id).await? {
                    UserFate::Deleted => package.deleted += 1,
                    UserFate::Released => package.released += 1,
                    UserFate::Kept => package.kept += 1,
                    UserFate::Gone => {}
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
                package.deleted += report.deleted;
                package.kept += report.kept.len();
            }
            if package != Cleaned::default() {
                tracing::info!(
                    event = "seed_cleaned",
                    package = %name,
                    deleted = package.deleted,
                    kept = package.kept,
                    released = package.released,
                    "seed_cleaned"
                );
            }
            total.deleted += package.deleted;
            total.kept += package.kept;
            total.released += package.released;
        }
        Ok(total)
    }

    /// Removes the seeded user `id` of (`package`, `env`): the user goes when no other pair owns it; else only the mark of
    /// this pair goes.
    async fn clean_user(&self, package: &str, env: &str, id: &str) -> anyhow::Result<UserFate> {
        let (database, owner_id) = (self.database.clone(), id.to_string());
        let owners = blocking(move || database.seeded_owners("users", &owner_id))
            .await?
            .map_err(|error| anyhow!("the owners were not read: {error}"))?;
        let others = owners.iter().any(|(owner, owner_env)| owner != package || owner_env != env);
        let mut fate = if others { UserFate::Released } else { UserFate::Deleted };
        if !others {
            // A true removal (core spec 6a): the state "deleted" first, then the purge of the row, in a second
            // transaction, so a rerun can make the user again with the same id.
            let (auth, user) = (self.auth.clone(), id.to_string());
            let removed = blocking(move || delete_and_purge(&auth, &user));
            match removed.await? {
                Ok(()) => {}
                Err(error) if error.code == "not_found" => fate = UserFate::Gone,
                Err(error) => {
                    tracing::warn!(event = "seed_clean_kept", package, collection = "users", id, "seed_clean_kept: {}", error.message);
                    return Ok(UserFate::Kept);
                }
            }
        }
        let (database, package, env, id) = (self.database.clone(), package.to_string(), env.to_string(), id.to_string());
        blocking(move || database.unmark_seeded(&package, &env, "users", &id))
            .await?
            .map_err(|error| anyhow!("the mark was not removed: {error}"))?;
        Ok(fate)
    }
}

/// What a clean-up did.
#[derive(Debug, Default, PartialEq, Eq)]
struct Cleaned {
    deleted: usize,
    kept: usize,
    released: usize,
}

/// What became of one seeded user that the run no longer seeds.
enum UserFate {
    /// The user is deleted.
    Deleted,
    /// Another (package, env) owns the user: only the mark of this pair went.
    Released,
    /// The delete was refused: the user and its mark stay.
    Kept,
    /// The user was not there any more.
    Gone,
}

/// The most failed jobs that `seed_job_failed` names (ruling 9).
const MAX_JOBS_NAMED: usize = 20;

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

/// Runs a read of the auth service on a blocking thread.
async fn auth_blocking<T: Send + 'static>(
    auth: &Arc<Auth>,
    work: impl FnOnce(&Auth) -> Result<T, SeedServiceError> + Send + 'static,
) -> Result<T, SeedServiceError> {
    let auth = auth.clone();
    ferrobase_log::spawn_blocking(move || work(&auth)).await.map_err(|error| storage(&error))?
}

/// The user `id`, or `None` when there is none.
async fn find_by_id(auth: &Arc<Auth>, id: &str) -> Result<Option<ferrobase_auth::service::UserView>, SeedServiceError> {
    let id = id.to_string();
    auth_blocking(auth, move |auth| match auth.user_view(&id) {
        Ok(view) => Ok(Some(view)),
        Err(error) if error.code == "not_found" => Ok(None),
        Err(error) => Err(refusal(&error)),
    })
    .await
}

/// The user with the email address `email`, or `None`.
async fn find_by_email(auth: &Arc<Auth>, email: &str) -> Result<Option<ferrobase_auth::service::UserView>, SeedServiceError> {
    let email = email.to_string();
    let found = auth_blocking(auth, move |auth| match auth.resolve_user(&email) {
        Ok(id) => Ok(Some(id)),
        Err(error) if error.code == "not_found" => Ok(None),
        Err(error) => Err(refusal(&error)),
    })
    .await?;
    match found {
        Some(id) => find_by_id(auth, &id).await,
        None => Ok(None),
    }
}

/// Marks the user `id` for (`package`, the environment of `run`) in the run `run.run`.
async fn mark_user(
    database: &Arc<Database>,
    package: &ferrobase_data::PackageName,
    run: &SeedRunInfo,
    id: &str,
) -> Result<(), SeedServiceError> {
    let (database, package, env, id, number) =
        (database.clone(), package.as_str().to_string(), run.env.as_str().to_string(), id.to_string(), run.run);
    ferrobase_log::spawn_blocking(move || database.mark_seeded(&package, &env, "users", &id, number))
        .await
        .map_err(|error| storage(&error))?
        .map_err(|error| storage(&error))
}

async fn create_user_of(
    auth: &Arc<Auth>,
    database: &Arc<Database>,
    package: ferrobase_data::PackageName,
    run: SeedRunInfo,
    args: SeedUserArgs,
) -> Result<SeedUser, SeedServiceError> {
    let id = args.id.clone().unwrap_or_else(|| seed_user_id(&args.email));
    if args.password.is_none() && !args.demo {
        return Err(SeedServiceError::new("invalid_request", "password is a text of 1 to 1024 bytes"));
    }
    // A demo user of a role that cannot hold the marker is refused before any write (the package-sessions design, R10).
    if args.demo {
        let (role, superuser) = (args.role.clone(), args.superuser);
        auth_blocking(auth, move |auth| auth.check_demo_target(&role, superuser).map_err(|error| refusal(&error))).await?;
    }
    let held = id.clone();
    if auth_blocking(auth, move |auth| auth.user_is_deleted(&held).map_err(|error| refusal(&error))).await? {
        purge_deleted_before_create(auth, database, &package, &run, &id).await?;
    }
    let found = match find_by_id(auth, &id).await? {
        Some(view) => Some(view),
        None => find_by_email(auth, &args.email).await?,
    };
    let view = match found {
        None => {
            // The mark first: a stop between the two writes then leaves a mark of a user that is not there, which does no
            // harm, and never a user that no seed owns (the next run would refuse it with `seed_user_not_seeded`).
            mark_user(database, &package, &run, &id).await?;
            match &args.password {
                Some(password) => {
                    // `UserCreate` zeroes this copy of the password when it drops.
                    let create = UserCreate {
                        id: Some(id.clone()),
                        email: args.email.clone(),
                        name: args.name.clone(),
                        username: args.username.clone(),
                        role: args.role.clone(),
                        superuser: args.superuser,
                        password: Some(password.as_str().to_string()),
                        password_hash: None,
                        invite: None,
                    };
                    // The seat check of the app sees the kind `seed`; a refusal keeps its code (`seat_refused`,
                    // `seat_check_failed`).
                    ops::user_create_as(auth, &Actor::System, create, ferrobase_data::SeatKind::Seed)
                        .await
                        .map_err(|error| refusal(&error))?
                        .user
                }
                // A demo user with no password (controller ruling): one write with the marker, the seeding package as
                // the actor of the seat check.
                None => {
                    let demo = ops::SeedDemoUser {
                        id: id.clone(),
                        email: args.email.clone(),
                        name: args.name.clone(),
                        username: args.username.clone(),
                        role: args.role.clone(),
                    };
                    ops::seed_demo_user_create(auth, &package, demo).await.map_err(|error| refusal(&error))?
                }
            }
        }
        Some(found) => {
            let owner_id = found.id.clone();
            let owners = {
                let database = database.clone();
                ferrobase_log::spawn_blocking(move || database.seeded_owners("users", &owner_id))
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
            // A seed with no `demo` clears the marker of its own package (R10) before the reset of the values, so the
            // same run can give the user a manager role, the first role or the superuser flag. The marker of another
            // package stays.
            if !args.demo {
                let (target, marker) = (found.id.clone(), package.clone());
                auth_blocking(auth, move |auth| {
                    auth.clear_own_demo_package(&Actor::System, &target, &marker).map_err(|error| refusal(&error))
                })
                .await?;
            }
            let values = SeedUserValues {
                email: args.email.clone(),
                name: args.name.clone(),
                username: args.username.clone(),
                role: args.role.clone(),
                superuser: args.superuser,
                password: args.password.as_ref().map(|password| Zeroizing::new(password.as_str().to_string())),
            };
            let reset = ops::seed_user_reset(auth, &found.id, values).await.map_err(|error| refusal(&error))?;
            tracing::debug!(event = "seed_user_reset", package = %package.as_str(), password_set = reset.password_set, "seed_user_reset");
            reset.user
        }
    };
    // The demo marker of the seed's own package (R10): a user that has it already writes nothing more.
    if args.demo {
        let (target, marker) = (view.id.clone(), package.clone());
        auth_blocking(auth, move |auth| auth.set_demo_package(&Actor::System, &target, Some(&marker)).map_err(|error| refusal(&error)))
            .await?;
    }
    // Again: the mark of a user that existed gets the number of this run.
    mark_user(database, &package, &run, &view.id).await?;
    Ok(seed_user(view))
}

/// `ctx.users.create` when a deleted row holds its id `id` (core spec 6a): a seed rerun after an admin delete makes the
/// user again with the same id, so the row is purged first, and the mark of this pair goes, when this package and
/// environment is one of the seeds that own it. The marks of the other owners stay: they point to the user that is made
/// again, and their next create sets it back (all owners share the id, which has no env part). A row that only other
/// pairs seeded is `seed_user_seeded_by_other`; a row that no seed made is `seed_user_deleted`. Both stay.
///
/// The purge comes before the email lookup of the create: when a person took the freed address, the create then fails
/// with `seed_user_not_seeded`, and the seed's own deleted row and mark are gone, which is intended.
async fn purge_deleted_before_create(
    auth: &Arc<Auth>,
    database: &Arc<Database>,
    package: &ferrobase_data::PackageName,
    run: &SeedRunInfo,
    id: &str,
) -> Result<(), SeedServiceError> {
    let (db, owner_id) = (database.clone(), id.to_string());
    let owners = ferrobase_log::spawn_blocking(move || db.seeded_owners("users", &owner_id))
        .await
        .map_err(|error| storage(&error))?
        .map_err(|error| storage(&error))?;
    if owners.is_empty() {
        return Err(SeedServiceError::new("seed_user_deleted", "a deleted user that no seed made holds this id; a seed never purges it"));
    }
    let (own_package, own_env) = (package.as_str(), run.env.as_str());
    if !owners.iter().any(|(owner, env)| owner == own_package && env == own_env) {
        return Err(SeedServiceError::new("seed_user_seeded_by_other", "another package or environment seeded this user"));
    }
    let to_purge = id.to_string();
    // A purge that another writer did first is `not_found`: the id is free all the same.
    auth_blocking(auth, move |auth| match ops::user_purge(auth, &to_purge) {
        Ok(()) => Ok(()),
        Err(error) if error.code == "not_found" => Ok(()),
        Err(error) => Err(refusal(&error)),
    })
    .await?;
    let (db, package_name, env, id) = (database.clone(), own_package.to_string(), own_env.to_string(), id.to_string());
    ferrobase_log::spawn_blocking(move || db.unmark_seeded(&package_name, &env, "users", &id))
        .await
        .map_err(|error| storage(&error))?
        .map_err(|error| storage(&error))?;
    Ok(())
}

async fn users_of(
    auth: &Arc<Auth>,
    database: &Arc<Database>,
    seeded: Option<bool>,
    after: Option<String>,
    limit: u16,
) -> Result<Vec<SeedUserListed>, SeedServiceError> {
    let wanted = usize::from(limit);
    let mut cursor = after;
    let mut out: Vec<SeedUserListed> = Vec::new();
    loop {
        let at = cursor.clone();
        let page = auth_blocking(auth, move |auth| auth.admin_users(at, u32::from(limit), false).map_err(|error| refusal(&error))).await?;
        for user in page.users {
            let id = user.id.clone();
            let database = database.clone();
            let owners = ferrobase_log::spawn_blocking(move || database.seeded_owners("users", &id))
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

/// A true removal of the user `id` (core spec 6a): the state "deleted", then the purge of the row in a second
/// transaction. The delete of a row that an admin deleted already is `not_found` (ruling 5): the purge then takes that
/// row. A row that is not there is `not_found` from the purge.
fn delete_and_purge(auth: &Auth, id: &str) -> Result<(), AuthError> {
    match ops::user_delete(auth, &Actor::System, id) {
        Ok(()) => {}
        Err(error) if error.code == "not_found" => {}
        Err(error) => return Err(error),
    }
    ops::user_purge(auth, id)
}

/// `ctx.users.delete(email)` when no live user has `email` (core spec 6a): an admin delete freed the address of a seeded
/// user, so the row is found by the id that the seed derives from the address, as `ctx.users.create` makes it. A row of
/// that id that only this package and environment seeded is purged when it is deleted, and its mark goes: true. Another
/// owner of a deleted row is `seed_user_seeded_by_other`. No row, a live row (its address changed), whoever marked it,
/// or a deleted row that no seed made is false, and nothing changes.
async fn purge_deleted_seed_user(
    auth: &Arc<Auth>,
    database: &Arc<Database>,
    package: &ferrobase_data::PackageName,
    run: &SeedRunInfo,
    email: &str,
) -> Result<bool, SeedServiceError> {
    let id = seed_user_id(email);
    let held = id.clone();
    // Only a deleted row is a seeded user whose address the delete freed: else there is no user of `email` (README).
    if !auth_blocking(auth, move |auth| auth.user_is_deleted(&held).map_err(|error| refusal(&error))).await? {
        return Ok(false);
    }
    let (db, owner_id) = (database.clone(), id.clone());
    let owners = ferrobase_log::spawn_blocking(move || db.seeded_owners("users", &owner_id))
        .await
        .map_err(|error| storage(&error))?
        .map_err(|error| storage(&error))?;
    let (own_package, own_env) = (package.as_str(), run.env.as_str());
    if owners.is_empty() {
        return Ok(false);
    }
    if owners.iter().any(|(owner, env)| owner != own_package || env != own_env) {
        return Err(SeedServiceError::new("seed_user_seeded_by_other", "another package or environment seeded this user"));
    }
    let to_purge = id.clone();
    // `user_purge` takes only a deleted row: a live row is `not_deleted` and stays.
    let purged = auth_blocking(auth, move |auth| match ops::user_purge(auth, &to_purge) {
        Ok(()) => Ok(true),
        Err(error) if error.code == "not_found" || error.code == "not_deleted" => Ok(false),
        Err(error) => Err(refusal(&error)),
    })
    .await?;
    if !purged {
        return Ok(false);
    }
    let (db, package_name, env) = (database.clone(), own_package.to_string(), own_env.to_string());
    ferrobase_log::spawn_blocking(move || db.unmark_seeded(&package_name, &env, "users", &id))
        .await
        .map_err(|error| storage(&error))?
        .map_err(|error| storage(&error))?;
    Ok(true)
}

// A seed never deletes the account of a person with power over the app (`POWER_ROLES`) that no seed owns.
use ferrobase_auth::package_sessions::POWER_ROLES;

async fn delete_user_of(
    auth: &Arc<Auth>,
    database: &Arc<Database>,
    package: ferrobase_data::PackageName,
    run: SeedRunInfo,
    email: String,
) -> Result<bool, SeedServiceError> {
    let Some(view) = find_by_email(auth, &email).await? else {
        return purge_deleted_seed_user(auth, database, &package, &run, &email).await;
    };
    let id = view.id.clone();
    let (db, owner_id) = (database.clone(), id.clone());
    let owners = ferrobase_log::spawn_blocking(move || db.seeded_owners("users", &owner_id))
        .await
        .map_err(|error| storage(&error))?
        .map_err(|error| storage(&error))?;
    let (own_package, own_env) = (package.as_str(), run.env.as_str());
    if owners.iter().any(|(owner, env)| owner != own_package || env != own_env) {
        return Err(SeedServiceError::new("seed_user_seeded_by_other", "another package or environment seeded this user"));
    }
    // A visitor's account may go (ruling 36), the account of a person with power may not: a seed of the wrong environment
    // would take the access of the operator. A seeded account is the seed's own.
    let powerful = view.superuser || POWER_ROLES.contains(&view.role.as_str()) || auth.settings().manager_roles.contains(&view.role);
    if owners.is_empty() && powerful {
        return Err(SeedServiceError::new(
            "seed_user_protected",
            "a seed does not delete a superuser, an owner, an admin or a user of a role in auth.managerRoles that no seed made",
        ));
    }
    let to_delete = id.clone();
    // A true removal (core spec 6a): the state "deleted", then the purge of the row in a second transaction.
    auth_blocking(auth, move |auth| delete_and_purge(auth, &to_delete).map_err(|error| refusal(&error))).await?;
    let (db, package_name, env) = (database.clone(), own_package.to_string(), own_env.to_string());
    ferrobase_log::spawn_blocking(move || db.unmark_seeded(&package_name, &env, "users", &id))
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
    // Before the open: the open of a FIFO blocks until a writer comes, and a device read has no end.
    let on_disk = std::fs::metadata(&file).map_err(|error| storage(&error))?;
    if !on_disk.is_file() {
        return Err(SeedServiceError::new("seed_asset_path", "the asset is not a regular file"));
    }
    let opened = std::fs::File::open(&file).map_err(|error| storage(&error))?;
    let metadata = opened.metadata().map_err(|error| storage(&error))?;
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
        Box::pin(async move { Ok(find_by_email(&auth, &email).await?.map(seed_user)) })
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
        Box::pin(async move {
            ferrobase_log::spawn_blocking(move || read_asset(root.as_deref(), &path)).await.map_err(|error| storage(&error))?
        })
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
    /// `--test-seed-limit-on-signal`: a Rust seed meets its limit when it calls `SeedContext::at_limit_for_tests`, not on
    /// a timer.
    pub limit_on_signal: bool,
    /// `--test-runtime-memory-mb`: the operator's runtime memory limit of the server code.
    pub runtime_memory_mb: Option<usize>,
}

/// Runs the seeds as the hidden command does, and gives the report as JSON text (feature `test-support`).
///
/// # Errors
///
/// The errors of `run_seeds`, and of the settings and of the load of the app.
#[cfg(feature = "test-support")]
pub async fn seed_for_tests(args: SeedForTests) -> anyhow::Result<String> {
    use std::os::unix::fs::PermissionsExt as _;
    let SeedForTests { app, dir, env, in_place, system_now_ms, limit_ms, limit_on_signal, runtime_memory_mb } = args;
    if !in_place {
        std::fs::create_dir_all(&dir).with_context(|| format!("cannot make {}", dir.display()))?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).context("cannot protect the scratch directory")?;
    }
    let mut registry = crate::serve_settings::registry()?;
    let start = crate::AuthStart { flags: vec![("http.publicUrl".to_string(), "http://127.0.0.1:1".to_string())], ..Default::default() };
    let layers = crate::serve_settings::layers(&dir, Some(&app), None, &start)?;
    let mut settings = Settings::default();
    if let Some(memory) = runtime_memory_mb {
        settings.server_code.runtime_memory_mb = memory;
    }
    let rust = crate::rust_packages_of(&settings)?;
    let (auth_settings, env_values) = crate::load_auth_settings(layers.clone(), &registry)?;
    // The operator packages of the data directory are in the set (ruling 36 of plan 4c). No repair of the npm tree here
    // (`tree_of_the_lock`): this test command takes no lock of the directory, and a repair deletes files that a server
    // or another command on the same directory can use. Its directory is a new one, or one that its test owns.
    let operator = crate::operation::record::operator_rows(&dir)?;
    let roles = crate::core_package::ManagerRoles::of(&auth_settings);
    let loaded = App::load_in(&app, &dir, &roles, rust.clone(), &operator).await?;
    let package_settings = crate::package_settings::resolve_package_settings(&loaded.packages, &layers, &mut registry)?;
    let secret_keys: Vec<String> = registry.secret_keys().map(String::from).collect();
    settings.server_code.loaded_memory_max_mb = crate::serve_settings::loaded_memory_max_mb_of(&layers, &registry)?;
    let loaded_memory_max = settings.server_code.pool().runtime.loaded_memory_max_bytes;
    let inputs = BackendInputs::load(&app, &roles, rust, package_settings.config, &operator, Some(&dir), loaded_memory_max).await?;
    let env = crate::seed_settings::seed_env_of(env.as_deref(), &layers, &registry, "test")?;
    let limit =
        SeedLimit { on_signal: limit_on_signal, ..SeedLimit::timer(crate::seed_settings::seed_limit_of(limit_ms, &layers, &registry)?) };
    let system_now = system_now_ms.unwrap_or_else(|| {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(0))
    });
    let start_ms = crate::seed_settings::seed_start_of(&layers, &registry)?.start_ms(system_now);
    let utc_offset_minutes = crate::seed_settings::seed_utc_offset_of(&layers, &registry)?;
    // This command is one start: its backend pool and its seed pool share one value.
    let counts = ferrobase_js::EngineCounts::new();
    let report = if in_place {
        let defaults = Settings::default();
        let auth_inputs = auth_inputs_of(&dir, auth_settings, env_values, secret_keys)?;
        let convert = Arc::new(crate::convert_settings::service_of(defaults.convert)?);
        let shared = backend::SharedWork { convert, thumbs: Arc::new(ThumbWork::new()) };
        let started =
            tokio::task::block_in_place(|| backend::start_backend_with(&inputs, &dir, &auth_inputs, &defaults, &counts, &shared, |_| {}))
                .map_err(backend::StartFailure::into_error)?;
        let handles = started.live_handles();
        let server_code = settings.server_code.clone();
        let run =
            SeedRun { inputs: &inputs, kind: RunKind::InPlace(handles), env, start_ms, utc_offset_minutes, limit, server_code, counts };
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
            timer: crate::hook_timer(&settings),
        }));
        let server_code = settings.server_code.clone();
        run_seeds(SeedRun { inputs: &inputs, kind, env, start_ms, utc_offset_minutes, limit, server_code, counts }).await?
    };
    Ok(serde_json::to_string(&report)?)
}

#[cfg(all(test, feature = "test-support"))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use ferrobase_packages::rust_package::RustPackages;

    use super::*;

    const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/seed");

    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    /// A record limit of 1 ns: it ends any hook whose limit counts time on the real clock.
    fn record_limit_of_1_ns() -> ServerCodeSettings {
        ServerCodeSettings { hook_limit: Duration::from_nanos(1), ..ServerCodeSettings::default() }
    }

    /// A fresh run of the fixture `tests/fixtures/seed` (its `before` hook of `demo/notes` runs at each put) with the hook
    /// timer `timer` and the server code settings `server_code`.
    async fn fresh_run_with(timer: Arc<dyn HookTimer>, server_code: ServerCodeSettings) -> anyhow::Result<SeedReport> {
        let app = ferrobase_testlog::private_tempdir();
        copy_dir(Path::new(FIXTURE), app.path());
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
        std::os::unix::fs::symlink(modules, app.path().join("node_modules")).unwrap();
        let dir = ferrobase_testlog::private_tempdir();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let registry = crate::serve_settings::registry().unwrap();
        let start =
            crate::AuthStart { flags: vec![("http.publicUrl".to_string(), "http://127.0.0.1:1".to_string())], ..Default::default() };
        let layers = crate::serve_settings::layers(dir.path(), Some(app.path()), None, &start).unwrap();
        let (auth, env_values) = crate::load_auth_settings(layers, &registry).unwrap();
        let roles = crate::core_package::ManagerRoles::of(&auth);
        let loaded = crate::server_code_settings::DEFAULT_LOADED_MEMORY_MAX_MB << 20;
        let inputs =
            BackendInputs::load(app.path(), &roles, RustPackages::default(), Arc::default(), &[], Some(dir.path()), loaded).await.unwrap();
        let defaults = Settings::default();
        let kind = RunKind::Fresh(Box::new(FreshRun {
            dir: dir.path(),
            auth,
            env_values,
            secret_keys: registry.secret_keys().map(String::from).collect(),
            files: defaults.files,
            mail: defaults.mail,
            push: defaults.push,
            timer,
        }));
        let run = SeedRun {
            inputs: &inputs,
            kind,
            env: SeedEnv::parse("test").unwrap(),
            start_ms: 1_799_000_000_000,
            utc_offset_minutes: 0,
            limit: SeedLimit::timer(Duration::from_secs(600)),
            server_code,
            counts: ferrobase_js::EngineCounts::new(),
        };
        run_seeds(run).await
    }

    /// The hooks of a fresh run are on the timer of its caller: with a held timer (`serve --test-held-limits`) a hook ends
    /// by its work, never by the speed of the machine, so a record limit of 1 ns does not end it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_fresh_run_keeps_the_held_timer_of_its_caller() {
        let report = fresh_run_with(Arc::new(ferrobase_data::FrozenTimer::new()), record_limit_of_1_ns()).await;
        let report = report.map_err(|error| format!("{error:#}"));
        assert_eq!(report.map(|report| report.seeded), Ok(vec!["demo".to_string(), "extra".to_string()]));
    }

    /// The twin of [`a_fresh_run_keeps_the_held_timer_of_its_caller`]: on the real clock the record limit of 1 ns ends the
    /// hook, so the held timer of the twin is what lets its run pass.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_fresh_run_on_the_real_clock_ends_at_the_record_limit() {
        let report = fresh_run_with(Arc::new(ferrobase_data::SystemTimer), record_limit_of_1_ns()).await;
        let error = report.map(|report| report.seeded).map_err(|error| format!("{error:#}"));
        assert!(error.as_ref().is_err_and(|text| text.contains("hook_timeout")), "{error:?}");
    }

    /// The clock of a machine so loaded that each thread only waits for the OS scheduler: the wall clock is the real
    /// one, and the CPU clock of each thread never moves. Its limits are not held, so the call limits, the turn limits
    /// and the wall limit for hooks run on the real clock.
    struct Starved;

    impl HookTimer for Starved {
        fn now(&self) -> std::time::Instant {
            std::time::Instant::now()
        }

        fn thread_cpu(&self) -> Option<Duration> {
            Some(Duration::ZERO)
        }
    }

    /// A seed on a loaded machine passes without held limits: the record limit counts the CPU time of the hook, not the
    /// time in which its threads wait for the scheduler (spec 8.7 of js-runtime-3). On `Starved` all the wall time of a
    /// hook is such a wait, so a record limit of 1 ns, which each hook passes on the real wall clock, does not end it.
    /// The wall limit for hooks (the backstop) is far, so that the load of the machine cannot change the result; the
    /// backstop has its own tests. Mutation: the record limit on wall time, or a fresh run on a timer of its own, gives
    /// `hook_timeout`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_fresh_run_whose_hooks_wait_for_the_scheduler_past_the_record_limit_passes() {
        let server_code = ServerCodeSettings { hook_wall_limit: Duration::from_secs(24 * 3600), ..record_limit_of_1_ns() };
        let report = fresh_run_with(Arc::new(Starved), server_code).await;
        let report = report.map_err(|error| format!("{error:#}"));
        assert_eq!(report.map(|report| report.seeded), Ok(vec!["demo".to_string(), "extra".to_string()]));
    }
}
