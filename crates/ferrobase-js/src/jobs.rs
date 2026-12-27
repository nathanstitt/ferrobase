//! The job runner (docs/specs/2026-12-06-js-runtime-3-design.md, sections 11.3 to 11.6; plan 2, Task 3).
//!
//! One runner task takes a job permit (a semaphore of `JobSettings::concurrency`), then a place of the class `Job` on a
//! shared thread, then claims the next due job on the writer. With a job it spawns the run and loops. With none it
//! gives the place and the permit back and waits for the first of: the wake of an enqueue (`Database::job_wake`), the
//! end of a run, and the `run_at` of the next waiting job on the writer's clock. A job name at the `concurrency` of its
//! `jobs.define` is full: the claim and that wait skip its rows. A run is one top-level call on its
//! place (`Place::run`); its end deletes the row, sets it back to `waiting` at its retry time, or sets it to `failed`.
//!
//! The lock order is the one of the pool: the place, then a write runtime (inside the call), then the writer.
//!
//! A second instance of the runner, of the kind `After` (plan g88, ruling 8), runs the `after` rows that the commits
//! store: it claims only rows of its own kind, takes places of the class `After`, wakes on `Database::after_wake`, and
//! runs the hook that the row names in the table of its place's generation (`after.rs`).
use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ferrobase_data::{
    ClaimedJob, Clock, Database, JobEnd, JobKind, Origin, PackageName, WriteError,
    yjs::{DocumentId, StoreError},
};
use serde_json::json;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinSet;
use tracing::Instrument;

use crate::after::AfterRun;
use crate::shared::PlaceWait;
use crate::trace::{Outcome, record_end};
use crate::{
    CallError, Class, NativeTrigger, NativeTriggerRun, Place, Pool, PoolKey, PoolSettings, RegistrationKind, Registrations, TopCall,
    TopTarget, TriggerRun,
};

/// The kind of the rows that a runner claims: jobs, or the runs of `after` hooks (plan g88, ruling 8).
pub type RunnerKind = JobKind;

/// The job permits of each shared thread by default (spec 11.3).
const PERMITS_PER_THREAD: usize = 4;

/// The shortest time between two `after_hook_backlog` warnings, in ms of the runner's clock (ruling 10 of g88).
const BACKLOG_WARN_PERIOD_MS: i64 = 60_000;

/// The most row ids that the line of the recovery of the after runner names (the count gives all of them).
const RECOVERED_IDS_SHOWN: usize = 100;

/// The wait of the runner after the first failed claim; each next failure doubles it, up to `CLAIM_BACKOFF_MAX`.
const CLAIM_BACKOFF_FIRST: Duration = Duration::from_secs(1);

/// The longest wait of the runner after a failed claim.
const CLAIM_BACKOFF_MAX: Duration = Duration::from_secs(60);

/// The JSON array of no full job name.
const NO_FULL_NAMES: &str = "[]";

/// The settings of the job runner.
#[derive(Debug, Clone, Copy)]
pub struct JobSettings {
    /// The kind of the rows that the runner claims: `Job` in `for_pool`, `After` in `for_after`.
    pub kind: RunnerKind,
    /// The most jobs that run at one time; at least 1.
    pub concurrency: usize,
    /// The runs of a job before it fails, when `jobs.define` gives no `attempts`.
    pub attempts: u32,
    /// The delay before the second run; each later delay is twice the one before it.
    pub retry_base: Duration,
    /// The largest delay before a run.
    pub retry_max: Duration,
    /// How long the trim keeps a `failed` job (`Options::failed_job_retention`).
    pub failed_retention: Duration,
    /// True for the job runner of a fresh seed run (plan 4d, ruling 7): before each claim it waits until the after
    /// runner of `Jobs::start_pair` has no `after` row that runs or is due, so a job starts only when no hook runs.
    /// `false` in `for_pool`; an after runner does not read it.
    pub wait_for_after: bool,
    /// The `waiting` after rows above which an after runner logs `after_hook_backlog` (ruling 10 of g88): the setting
    /// `--after-hook-backlog`. No run is dropped. A job runner does not read it.
    pub backlog_level: usize,
}

impl JobSettings {
    /// The defaults for a pool: `concurrency` is 4 for each shared thread of `pool`, at least 1; 5 attempts; 10 s; 1 h;
    /// 7 days.
    #[must_use]
    pub fn for_pool(pool: &PoolSettings) -> JobSettings {
        JobSettings {
            kind: RunnerKind::Job,
            concurrency: pool.shared_threads.saturating_mul(PERMITS_PER_THREAD).max(1),
            attempts: 5,
            retry_base: Duration::from_secs(10),
            retry_max: Duration::from_secs(3600),
            failed_retention: ferrobase_data::DEFAULT_FAILED_JOB_RETENTION,
            wait_for_after: false,
            backlog_level: pool.after_backlog,
        }
    }

    /// The defaults of an after runner for a pool (ruling 8 of g88): the kind `After`, `concurrency` is the `after`
    /// runs at one time of `pool` (`PoolSettings::after_calls`, at least 1), and the backlog level is its
    /// `after_backlog`; the attempts and the delays are those of `for_pool`.
    #[must_use]
    pub fn for_after(pool: &PoolSettings) -> JobSettings {
        JobSettings { kind: RunnerKind::After, concurrency: pool.after_calls.max(1), ..JobSettings::for_pool(pool) }
    }

    /// These settings for the after runner of `pool`: the kind `After`, the concurrency and the backlog level of
    /// `for_after`, and the attempts, the delays and the retention of `self` (the job settings of the server).
    #[must_use]
    pub fn for_after_of(self, pool: &PoolSettings) -> JobSettings {
        let after = JobSettings::for_after(pool);
        JobSettings { kind: after.kind, concurrency: after.concurrency, backlog_level: after.backlog_level, wait_for_after: false, ..self }
    }

    /// The delay after the failed attempt `attempts` (1 for the first run): `retry_base × 2^(attempts − 1)`, at most
    /// `retry_max`.
    fn retry_delay(&self, attempts: u32) -> Duration {
        let factor = 2_u32.saturating_pow(attempts.saturating_sub(1));
        self.retry_base.saturating_mul(factor).min(self.retry_max)
    }
}

impl Default for JobSettings {
    /// `JobSettings::for_pool(&PoolSettings::default())`.
    fn default() -> Self {
        JobSettings::for_pool(&PoolSettings::default())
    }
}

/// A run whose end the writer refused: its row stays `running` until the next start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnendedRun {
    /// The id of the job.
    pub id: String,
    /// The package of the job.
    pub package: String,
    /// The name of the job.
    pub name: String,
    /// Why the end was not stored.
    pub error: String,
}

/// The most runs that [`Jobs::unended`] keeps.
const UNENDED_KEPT: usize = 20;

/// The runs whose end was not stored, since the start of the runner: their count, and the last [`UNENDED_KEPT`].
#[derive(Default)]
struct UnendedRuns {
    total: u64,
    last: VecDeque<UnendedRun>,
}

/// The job runner of one database and one pool. Its drop stops the runner and each run (a run that the drop cuts stays
/// `running` on disk; the next start recovers it, spec 11.5).
pub struct Jobs {
    inner: Arc<Inner>,
    runner: tokio::task::AbortHandle,
}

/// The pool of the runner, as a function: a fixed pool, or the current pool of a `serve` whose operations replace it
/// (ruling 16 of plan 4c).
pub type JobsPoolSource = Arc<dyn Fn() -> Arc<Pool> + Send + Sync>;

/// What the runner, its runs and `idle` share.
struct Inner {
    /// The pool of the next claim: read at each claim, never kept by the runner across a claim.
    source: JobsPoolSource,
    /// The runs that hold a claim, by the key of the pool that runs them (`Pool::key`): the drain of an old pool waits for
    /// its count. A key is not a hold: the runs keep no `Arc` of their pool.
    on_pools: std::sync::Mutex<Vec<(PoolKey, usize)>>,
    database: Arc<Database>,
    clock: Arc<dyn Clock>,
    settings: JobSettings,
    /// The claimed runs of each job name, by (package, name), from the claim to after the end of its row
    /// (`jobs.define` `concurrency`). A name with no run has no entry.
    per_name: std::sync::Mutex<HashMap<(String, String), u32>>,
    permits: Arc<Semaphore>,
    /// The claims of the runner: counted from before the claim to after the end of the row, so that a `running` row
    /// is always counted (`idle` reads it). A claim that finds no due job is counted too, while it is in flight.
    in_claim: AtomicUsize,
    /// The runs of claimed jobs: counted from the claim that got a job to after the end of its row (`Jobs::running`).
    runs: AtomicUsize,
    /// The runs that ended (their row was changed after the run).
    ended: AtomicU64,
    /// The claims that the runner sent to the writer.
    claims_made: AtomicU64,
    /// The times that the runner began to wait for an event, after a claim that found no free due job.
    rests: AtomicU64,
    /// The claims that failed.
    claims_failed: AtomicU64,
    /// The runs whose end the writer refused.
    unended: std::sync::Mutex<UnendedRuns>,
    /// The claims that waited for the `after` runs (`JobSettings::wait_for_after`).
    waits_for_after: AtomicU64,
    /// The waits of the runner for the end of the read-only mode, before a claim.
    read_only_waits: AtomicU64,
    /// The after runner that a job runner with `JobSettings::wait_for_after` waits for (`Jobs::start_pair`).
    after: Option<Arc<Inner>>,
    /// The rows of an after runner that ended `failed` (ruling 18 of g88).
    after_failed: AtomicU64,
    /// The failed attempts of the rows of an after runner, the last one of a `failed` row too (ruling 18 of g88).
    after_attempts_failed: AtomicU64,
    /// The clock time of the last `after_hook_backlog` warning (ruling 10 of g88).
    backlog_warned_at: std::sync::Mutex<Option<i64>>,
    /// Goes up at each change that `idle` checks again for: a claim and the end of a run.
    state: watch::Sender<u64>,
    /// Goes up at the end of each run: the runner checks the next due time again (a retry changes it).
    run_ends: watch::Sender<u64>,
    /// The subscriber and the span of the caller of `start` (in a shard, the `org` span of the app, plan 9-1): the
    /// runner and each run run in them, so that their lines go to the log of the app.
    trace: crate::TraceContext,
    /// The hold of the runner after a claim, before it takes the generation of the run (feature `test-support`).
    #[cfg(feature = "test-support")]
    claims: ClaimHold,
    /// The hold of a run after its call ended and its place was given back, before the end of its row (feature
    /// `test-support`).
    #[cfg(feature = "test-support")]
    ends: ClaimHold,
    /// The hold of the runner after it got a place, before the check for `after` runs (feature `test-support`).
    #[cfg(feature = "test-support")]
    places: ClaimHold,
    /// The hold of the runner with its place, after the check for `after` runs and before its claim (feature
    /// `test-support`).
    #[cfg(feature = "test-support")]
    before_claims: ClaimHold,
}

/// A hold of the runner at one step (after each claim, `Jobs::hold_claims_for_tests`; before the end of the row of each
/// run, `Jobs::hold_ends_for_tests`): the runs that stopped there, and the releases that the test gave.
#[cfg(feature = "test-support")]
#[derive(Default)]
struct ClaimHold {
    on: std::sync::atomic::AtomicBool,
    held: AtomicU64,
    released: watch::Sender<u64>,
}

impl Jobs {
    /// Recovers the `running` rows (spec 11.5), then starts the runner task on the current tokio runtime.
    ///
    /// # Errors
    ///
    /// The recovery failed; `server_error` when no tokio runtime runs.
    pub fn start(pool: Arc<Pool>, database: Arc<Database>, settings: JobSettings) -> Result<Arc<Jobs>, WriteError> {
        Jobs::start_with_source(Arc::new(move || pool.clone()), database, settings)
    }

    /// As [`Jobs::start`], with the pool `source()`, read at each claim (ruling 16 of plan 4c): a run of a job that a claim
    /// takes after the source changed runs on the new pool, and a run on the old pool ends there (its count is
    /// [`Jobs::running_on`]). The recovery of the `running` rows runs here, once: a later change of the pool recovers
    /// nothing, so a run that still runs on an old pool is never claimed a second time (fact B8).
    ///
    /// # Errors
    ///
    /// As [`Jobs::start`].
    pub fn start_with_source(source: JobsPoolSource, database: Arc<Database>, settings: JobSettings) -> Result<Arc<Jobs>, WriteError> {
        Jobs::start_waiting_for(source, database, settings, None)
    }

    /// The after runner and the job runner of one database (ruling 8 of g88): first the after runner, with `after`
    /// (`JobSettings::for_after_of`), then the job runner, with `jobs`. With `jobs.wait_for_after` the job runner waits
    /// for this after runner before each claim. Each recovers only the `running` rows of its own kind.
    ///
    /// # Errors
    ///
    /// As [`Jobs::start`], for either runner.
    pub fn start_pair(
        source: JobsPoolSource,
        database: Arc<Database>,
        jobs: JobSettings,
        after: JobSettings,
    ) -> Result<(Arc<Jobs>, Arc<Jobs>), WriteError> {
        let after = Jobs::start_waiting_for(source.clone(), database.clone(), JobSettings { kind: RunnerKind::After, ..after }, None)?;
        let waits = jobs.wait_for_after.then(|| after.inner.clone());
        let jobs = Jobs::start_waiting_for(source, database, JobSettings { kind: RunnerKind::Job, ..jobs }, waits)?;
        Ok((jobs, after))
    }

    fn start_waiting_for(
        source: JobsPoolSource,
        database: Arc<Database>,
        settings: JobSettings,
        after: Option<Arc<Inner>>,
    ) -> Result<Arc<Jobs>, WriteError> {
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|error| WriteError::ServerError(format!("the job runner needs a tokio runtime: {error}")))?;
        let registrations = source().registrations();
        let (recovered, failed) =
            database.recover_jobs(settings.kind, &|package, name| attempts_limit(&registrations, &settings, package, name))?;
        if recovered > 0 {
            match settings.kind {
                RunnerKind::Job => tracing::info!(recovered, "the runs that a stop cut go back to waiting"),
                RunnerKind::After => {
                    // The line names the rows, at most `RECOVERED_IDS_SHOWN` of them; the count gives the rest.
                    let shown: Vec<&str> = failed.iter().take(RECOVERED_IDS_SHOWN).map(String::as_str).collect();
                    tracing::info!(
                        recovered,
                        failed = failed.len(),
                        failed_ids = %shown.join(","),
                        "after_hook_recovered: the after runs that a stop cut run again, or are failed at the attempts limit"
                    );
                    // A row that the recovery failed is a failed run, as a run that fails at its last attempt.
                    for id in &failed {
                        tracing::error!(
                            run_id = %id,
                            "after_hook_failed: a stop cut the last attempt of the after run; the run is failed"
                        );
                    }
                }
            }
        }
        // The cut last attempt is a failed attempt, and its run a failed run (`after_failures`).
        let failed_at_recovery = match settings.kind {
            RunnerKind::After => u64::try_from(failed.len()).unwrap_or(u64::MAX),
            RunnerKind::Job => 0,
        };
        let inner = Arc::new(Inner {
            clock: database.clock(),
            source,
            on_pools: std::sync::Mutex::new(Vec::new()),
            database,
            settings,
            per_name: std::sync::Mutex::new(HashMap::new()),
            permits: Arc::new(Semaphore::new(settings.concurrency.max(1))),
            in_claim: AtomicUsize::new(0),
            runs: AtomicUsize::new(0),
            ended: AtomicU64::new(0),
            claims_made: AtomicU64::new(0),
            rests: AtomicU64::new(0),
            claims_failed: AtomicU64::new(0),
            unended: std::sync::Mutex::new(UnendedRuns::default()),
            waits_for_after: AtomicU64::new(0),
            read_only_waits: AtomicU64::new(0),
            after,
            after_failed: AtomicU64::new(failed_at_recovery),
            after_attempts_failed: AtomicU64::new(failed_at_recovery),
            backlog_warned_at: std::sync::Mutex::new(None),
            state: watch::Sender::new(0),
            run_ends: watch::Sender::new(0),
            trace: crate::TraceContext::capture(),
            #[cfg(feature = "test-support")]
            claims: ClaimHold::default(),
            #[cfg(feature = "test-support")]
            ends: ClaimHold::default(),
            #[cfg(feature = "test-support")]
            places: ClaimHold::default(),
            #[cfg(feature = "test-support")]
            before_claims: ClaimHold::default(),
        });
        // The path form: `tracing::Instrument` is in scope and implemented for every type, so `inner.trace.instrument(..)`
        // would be its by-value method on the context, not the method of `TraceContext`.
        let runner =
            ferrobase_log::spawn_on(&handle, crate::TraceContext::instrument(&inner.trace, run_loop(inner.clone()))).abort_handle();
        Ok(Arc::new(Jobs { inner, runner }))
    }

    /// The runs of claimed jobs now. A claim in flight that finds no due job is no run.
    #[must_use]
    pub fn running(&self) -> usize {
        self.inner.runs.load(Ordering::SeqCst)
    }

    /// The runs that hold a claim and run on `pool` (the drain of an old pool waits until it is 0).
    #[must_use]
    pub fn running_on(&self, pool: &Arc<Pool>) -> usize {
        self.inner.count_on(pool.key())
    }

    /// Resolves when no run of a job runs on `pool`. It checks again at the end of each run.
    pub fn ended_on(&self, pool: &Arc<Pool>) -> impl Future<Output = ()> + Send + 'static {
        let (inner, key) = (self.inner.clone(), pool.key());
        async move {
            let mut state = inner.state.subscribe();
            loop {
                state.borrow_and_update();
                if inner.count_on(key) == 0 || state.changed().await.is_err() {
                    return;
                }
            }
        }
    }

    /// Resolves when no row of the runner's kind runs and no waiting row of it is due at the clock's time: for an after
    /// runner, `server.hooks.settled()` (ruling 11 of g88; a row that waits for a later retry, and a `failed` row, do
    /// not hold it). It checks again after each claim, each end of a run and each wake of the runner.
    pub fn idle(&self) -> impl Future<Output = ()> + Send + 'static {
        Inner::idle(self.inner.clone())
    }

    /// The rows of an after runner that ended `failed`, and the failed attempts of its rows (the last one of a `failed`
    /// row too), since the start of the runner (ruling 18 of g88). Both are 0 for a job runner. A run whose end the
    /// writer did not store counts as a failed run too (`after_hook_end_lost`, item m7 of the branch review).
    #[must_use]
    pub fn after_failures(&self) -> (u64, u64) {
        (self.inner.after_failed.load(Ordering::SeqCst), self.inner.after_attempts_failed.load(Ordering::SeqCst))
    }

    /// The count of the runs that ended since the runner started (a retry counts again).
    #[must_use]
    pub fn ended(&self) -> u64 {
        self.inner.ended.load(Ordering::SeqCst)
    }

    /// The last runs since the start whose end was not stored, the oldest first (at most 20).
    #[must_use]
    pub fn unended(&self) -> Vec<UnendedRun> {
        self.inner.unended().last.iter().cloned().collect()
    }

    /// The count of all runs since the start whose end was not stored.
    #[must_use]
    pub fn unended_total(&self) -> u64 {
        self.inner.unended().total
    }

    /// Resolves when at least `count` runs ended (their row was changed after the run).
    #[cfg(feature = "test-support")]
    pub fn ended_for_tests(&self, count: u64) -> impl Future<Output = ()> + Send + 'static {
        self.counted_for_tests(count, |inner| &inner.ended)
    }

    /// The claims that the runner sent to the writer since it started.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn claims_for_tests(&self) -> u64 {
        self.inner.claims_made.load(Ordering::SeqCst)
    }

    /// Resolves when the runner began at least `count` times to wait, after a claim that found no free due job.
    #[cfg(feature = "test-support")]
    pub fn rests_for_tests(&self, count: u64) -> impl Future<Output = ()> + Send + 'static {
        self.counted_for_tests(count, |inner| &inner.rests)
    }

    /// Resolves when at least `count` claims failed.
    #[cfg(feature = "test-support")]
    pub fn claims_failed_for_tests(&self, count: u64) -> impl Future<Output = ()> + Send + 'static {
        self.counted_for_tests(count, |inner| &inner.claims_failed)
    }

    /// Resolves when at least `count` claims waited for the `after` runs (`JobSettings::wait_for_after`).
    #[cfg(feature = "test-support")]
    pub fn waits_for_after_for_tests(&self, count: u64) -> impl Future<Output = ()> + Send + 'static {
        self.counted_for_tests(count, |inner| &inner.waits_for_after)
    }

    /// Resolves when the runner waited at least `count` times for the end of the read-only mode, before a claim.
    #[cfg(feature = "test-support")]
    pub fn read_only_waits_for_tests(&self, count: u64) -> impl Future<Output = ()> + Send + 'static {
        self.counted_for_tests(count, |inner| &inner.read_only_waits)
    }

    /// Makes the runner stop after each claim, before the run takes its place, until `release_claims_for_tests`.
    #[cfg(feature = "test-support")]
    pub fn hold_claims_for_tests(&self) {
        self.inner.claims.on.store(true, Ordering::SeqCst);
    }

    /// Resolves when at least `count` claims stopped at the hold of `hold_claims_for_tests`.
    #[cfg(feature = "test-support")]
    pub fn held_claims_for_tests(&self, count: u64) -> impl Future<Output = ()> + Send + 'static {
        self.counted_for_tests(count, |inner| &inner.claims.held)
    }

    /// Ends the hold of the claims: each held claim goes on, and so does each later one.
    #[cfg(feature = "test-support")]
    pub fn release_claims_for_tests(&self) {
        self.inner.claims.on.store(false, Ordering::SeqCst);
        self.inner.claims.released.send_modify(|count| *count += 1);
    }

    /// Makes the runner stop each time it got a place, before it checks for `after` runs, until `release_places_for_tests`.
    #[cfg(feature = "test-support")]
    pub fn hold_places_for_tests(&self) {
        self.inner.places.on.store(true, Ordering::SeqCst);
    }

    /// Resolves when at least `count` places stopped at the hold of `hold_places_for_tests`.
    #[cfg(feature = "test-support")]
    pub fn held_places_for_tests(&self, count: u64) -> impl Future<Output = ()> + Send + 'static {
        self.counted_for_tests(count, |inner| &inner.places.held)
    }

    /// Ends the hold of the places: each held runner goes on, and so does each later one.
    #[cfg(feature = "test-support")]
    pub fn release_places_for_tests(&self) {
        self.inner.places.on.store(false, Ordering::SeqCst);
        self.inner.places.released.send_modify(|count| *count += 1);
    }

    /// Makes the runner stop each time it has its place and passed the check for `after` runs, before its claim, until
    /// `release_before_claims_for_tests`.
    #[cfg(feature = "test-support")]
    pub fn hold_before_claims_for_tests(&self) {
        self.inner.before_claims.on.store(true, Ordering::SeqCst);
    }

    /// Resolves when at least `count` turns stopped at the hold of `hold_before_claims_for_tests`.
    #[cfg(feature = "test-support")]
    pub fn held_before_claims_for_tests(&self, count: u64) -> impl Future<Output = ()> + Send + 'static {
        self.counted_for_tests(count, |inner| &inner.before_claims.held)
    }

    /// Ends the hold before the claims: each held turn goes on, and so does each later one.
    #[cfg(feature = "test-support")]
    pub fn release_before_claims_for_tests(&self) {
        self.inner.before_claims.on.store(false, Ordering::SeqCst);
        self.inner.before_claims.released.send_modify(|count| *count += 1);
    }

    /// Makes each run stop after its call ended and its place was given back, before the end of its row, until
    /// `release_ends_for_tests`.
    #[cfg(feature = "test-support")]
    pub fn hold_ends_for_tests(&self) {
        self.inner.ends.on.store(true, Ordering::SeqCst);
    }

    /// Resolves when at least `count` runs stopped at the hold of `hold_ends_for_tests`.
    #[cfg(feature = "test-support")]
    pub fn held_ends_for_tests(&self, count: u64) -> impl Future<Output = ()> + Send + 'static {
        self.counted_for_tests(count, |inner| &inner.ends.held)
    }

    /// Ends the hold of the ends of the runs: each held run goes on, and so does each later one.
    #[cfg(feature = "test-support")]
    pub fn release_ends_for_tests(&self) {
        self.inner.ends.on.store(false, Ordering::SeqCst);
        self.inner.ends.released.send_modify(|count| *count += 1);
    }

    #[cfg(feature = "test-support")]
    fn counted_for_tests(&self, count: u64, counter: fn(&Inner) -> &AtomicU64) -> impl Future<Output = ()> + Send + 'static {
        let inner = self.inner.clone();
        async move {
            let mut state = inner.state.subscribe();
            loop {
                state.borrow_and_update();
                if counter(&inner).load(Ordering::SeqCst) >= count || state.changed().await.is_err() {
                    return;
                }
            }
        }
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        // The runner owns the runs (a `JoinSet`): its end aborts each of them.
        self.runner.abort();
    }
}

/// The runs of a job before it fails: the `attempts` of its `jobs.define` in its package, else the setting. A package that
/// is not a package name has no job.
fn attempts_limit(registrations: &Registrations, settings: &JobSettings, package: &str, name: &str) -> u32 {
    // An `after` hook has no `attempts` of its own: each run has the setting (ruling 8 of g88).
    if settings.kind == RunnerKind::After {
        return settings.attempts;
    }
    PackageName::parse(package)
        .ok()
        .and_then(|package| registrations.job_of(&package, name))
        .and_then(|index| registrations.all.get(index))
        .and_then(|registration| registration.attempts)
        .unwrap_or(settings.attempts)
}

/// The `concurrency` of the `jobs.define` of a job in its package; `None` is no cap.
fn concurrency_limit(registrations: &Registrations, package: &str, name: &str) -> Option<u32> {
    PackageName::parse(package)
        .ok()
        .and_then(|package| registrations.job_of(&package, name))
        .and_then(|index| registrations.all.get(index))
        .and_then(|registration| registration.concurrency)
}

/// Runs `work` on tokio's blocking pool; the error is its text. A panic of the work is an error too.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    // The work runs in the context of its caller (the span of a run, the subscriber of the runner).
    let context = crate::TraceContext::capture();
    match ferrobase_log::spawn_blocking(move || context.run(work)).await {
        Ok(result) => result,
        Err(error) => Err(format!("a database call of the job runner failed: {error}")),
    }
}

/// The loop of the runner (spec 11.3).
async fn run_loop(inner: Arc<Inner>) {
    let mut runs = JoinSet::new();
    let mut wake = match inner.settings.kind {
        RunnerKind::Job => inner.database.job_wake(),
        RunnerKind::After => inner.database.after_wake(),
    };
    let mut ends = inner.run_ends.subscribe();
    // The wait after the last failed claim; `None` after a claim that did not fail.
    let mut backoff: Option<Duration> = None;
    let read_only = inner.database.read_only();
    // True when a commit stored rows since the last check of the backlog level: once for each wake, not for each claim.
    let mut check_backlog = true;
    loop {
        while runs.try_join_next().is_some() {}
        if check_backlog || wake.has_changed().unwrap_or(false) {
            check_backlog = false;
            inner.check_backlog().await;
        }
        // No run starts in read-only mode (plan 9-1, ruling 14): the claim waits until the mode ends.
        if read_only.is_held() {
            inner.read_only_waits.fetch_add(1, Ordering::SeqCst);
            inner.bump_state();
            read_only.off().await;
        }
        let Ok(permit) = inner.permits.clone().acquire_owned().await else { return };
        // A wake or an end from here on ends the wait below: none is lost between the claim and the wait. A wake that came
        // while the runner waited for its permit still counts for the check of the backlog level.
        if wake.has_changed().unwrap_or(false) {
            check_backlog = true;
        }
        wake.borrow_and_update();
        ends.borrow_and_update();
        // Before the place: a runner that holds the only place of a serial pool would keep the `after` runs from theirs.
        inner.wait_for_after().await;
        // An after runner takes a place only when a row is due. Its places are on the shared threads of the jobs: a turn
        // that holds a place while its claim waits for the writer would keep a waiting job from the place.
        if inner.settings.kind == RunnerKind::After && !inner.due_now().await {
            drop(permit);
            // An after run has no cap for a name, so no name is full.
            match wait_for_next(&inner, &mut wake, &mut ends, NO_FULL_NAMES.to_string()).await {
                Some(woken) => check_backlog |= woken,
                None => return,
            }
            continue;
        }
        // The number of the server code, read before the place: the run of a trigger then never records what it tried
        // for code that came after its place (ruling 72).
        let mut epoch = trigger_epoch_of(&inner);
        let Some((place, key)) = place_of(&inner, None).await else { return };
        #[cfg(feature = "test-support")]
        inner.hold_at(&inner.places).await;
        // A commit can store an `after` row between the check above and this place: the run goes first (ruling 32), so the
        // place goes back, and the next turn of the loop waits for the runs.
        if inner.after_open().await {
            continue;
        }
        #[cfg(feature = "test-support")]
        inner.hold_at(&inner.before_claims).await;
        let mut claim = Claim::new(&inner);
        // The claim and the wait after it skip the same names. A run of one of them that ends after this read sends to
        // `ends`, which is read above, so the wait sees it.
        let full = inner.full_names();
        inner.claims_made.fetch_add(1, Ordering::SeqCst);
        let claimed = blocking({
            let (database, kind, full) = (inner.database.clone(), inner.settings.kind, full.clone());
            move || Ok(database.claim_job(kind, &full))
        })
        .await;
        // A claim that the writer refuses as busy met a writer that has stopped (the stop of the server): it is no fault
        // of the claim, and no `error` of the log (final review of 3a, item 9).
        let (claimed, stopped) = match claimed {
            Ok(Ok(job)) => (Ok(job), false),
            Ok(Err(WriteError::ReadOnly)) => {
                // The mode came on after the wait above: the loop waits for its end at the top.
                drop((place, permit, claim));
                continue;
            }
            Ok(Err(WriteError::Busy)) => (Err(WriteError::Busy.to_string()), true),
            Ok(Err(error)) => (Err(error.to_string()), false),
            Err(error) => (Err(error), false),
        };
        match claimed {
            Ok(Some(job)) => {
                backoff = None;
                claim.got_job(&job.package, &job.name);
                inner.bump_state();
                #[cfg(feature = "test-support")]
                inner.hold_claim().await;
                // The job takes its generation after its claim (review 7 of 3a, item 2): a place that a swap made old
                // while the claim ran is given back for a place of the current generation. A place held through the
                // claim keeps the job within the job concurrency. A place of a pool that the source no longer gives goes
                // back too: the run takes a place of the current pool (ruling 16 of plan 4c). An `after` run whose row
                // values are large gives its place back for one with more memory.
                let (mut place, mut key) = (place, key);
                loop {
                    let pool = inner.pool();
                    let memory = memory_of(&pool, &job);
                    if pool.key() == key && place.generation().number == pool.current_generation() && place.memory() == memory {
                        break;
                    }
                    drop((place, pool));
                    epoch = trigger_epoch_of(&inner);
                    let Some((next, next_key)) = place_of(&inner, Some(&job)).await else { return };
                    (place, key) = (next, next_key);
                }
                claim.on_pool(key);
                // The path form, as in `start_with_source`: `tracing::Instrument` is in scope.
                ferrobase_log::spawn_in(
                    &mut runs,
                    crate::TraceContext::instrument(&inner.trace, run_job(inner.clone(), job, place, permit, claim, epoch)),
                );
                continue;
            }
            Ok(None) => backoff = None,
            Err(error) => {
                drop((place, permit, claim));
                // A claim that fails can fail again at once: the runner waits on the clock, longer at each failure, and
                // logs one line for each step (never a loop of claims).
                let wait = backoff.map_or(CLAIM_BACKOFF_FIRST, |last: Duration| last.saturating_mul(2).min(CLAIM_BACKOFF_MAX));
                backoff = Some(wait);
                let wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
                // The end of the wait is read before the failure is counted: a test that sees the count and then moves
                // the clock moves it past this end, never before it is read.
                let at = inner.clock.now_ms().saturating_add(i64::try_from(wait_ms).unwrap_or(i64::MAX));
                if stopped {
                    tracing::debug!(backoff_ms = wait_ms, "job_claim_stopped: the writer has stopped; the runner waits for its own stop");
                } else {
                    tracing::error!(error = %error, backoff_ms = wait_ms, "job_claim_failed: the claim of a job failed; the runner waits");
                }
                inner.claims_failed.fetch_add(1, Ordering::SeqCst);
                inner.bump_state();
                inner.clock.sleep_until(at).await;
                continue;
            }
        }
        drop((place, permit, claim));
        match wait_for_next(&inner, &mut wake, &mut ends, full).await {
            Some(woken) => check_backlog |= woken,
            None => return,
        }
    }
}

/// Waits for the first of: a wake (true), the end of a run, or the due time of the next row of the runner's kind
/// (false). `None` when the database is gone: no row can come. A job runner does not read the due time of a job whose
/// name is in `full` (the claim skips it too).
async fn wait_for_next(
    inner: &Inner,
    wake: &mut tokio::sync::watch::Receiver<u64>,
    ends: &mut tokio::sync::watch::Receiver<u64>,
    full: String,
) -> Option<bool> {
    let next = blocking({
        let (database, kind) = (inner.database.clone(), inner.settings.kind);
        move || {
            let next = match kind {
                RunnerKind::Job => database.next_job_at_free(&full),
                RunnerKind::After => database.next_job_at(kind),
            };
            next.map_err(|error| error.to_string())
        }
    })
    .await
    .unwrap_or_else(|error| {
        tracing::error!(error = %error, "the next due job could not be read; the runner waits for the next event");
        None
    });
    let due = async {
        match next {
            Some(at) => inner.clock.sleep_until(at).await,
            None => std::future::pending().await,
        }
    };
    inner.rests.fetch_add(1, Ordering::SeqCst);
    inner.bump_state();
    tokio::select! {
        woken = wake.changed() => woken.is_ok().then_some(true),
        _ = ends.changed() => Some(false),
        () = due => Some(false),
    }
}

/// A place of the class of the runner's kind (`Job`, or `After` for an after runner) of the pool that the source gives,
/// and the key of that pool. When the pool ends before it gives a place (an old pool that a drain retired), the source
/// is read again; `None` when the pool of the source itself ended (the stop of the server). With the claimed row `job`,
/// the place has the memory of its run (`memory_of`).
async fn place_of(inner: &Inner, job: Option<&ClaimedJob>) -> Option<(Place, PoolKey)> {
    let class = match inner.settings.kind {
        RunnerKind::Job => Class::Job,
        RunnerKind::After => Class::After,
    };
    loop {
        let pool = inner.pool();
        let key = pool.key();
        match job.and_then(|job| memory_of(&pool, job)) {
            None => {
                if let Some(place) = pool.place(class).await {
                    return Some((place, key));
                }
            }
            Some(memory) => match pool.place_wait_with_memory(class, pool.current_generation(), Some(memory)).await {
                PlaceWait::Place(place) => return Some((place, key)),
                // A swap ended the threads of the generation that the wait named: the next wait names the current one.
                PlaceWait::Gone => continue,
                // Only a `stream` route call is refused.
                PlaceWait::Closed | PlaceWait::Refused => {}
            },
        }
        if Arc::ptr_eq(&inner.pool(), &pool) {
            return None;
        }
    }
}

/// The memory limit of the run of the claimed row `job` on `pool`; `None` for the memory of a place (each job, and an
/// `after` run with small row values).
fn memory_of(pool: &Pool, job: &ClaimedJob) -> Option<usize> {
    match job.kind {
        JobKind::Job => None,
        JobKind::After => pool.after_memory_of(job.payload.len()),
    }
}

/// A claim of the runner: counted in `Inner::in_claim` from before the claim; its drop counts the end. After `got_job`, it
/// is counted in `Inner::runs` and for its job name in `Inner::per_name` too; after `on_pool`, in `Inner::on_pools` too,
/// from before the run to after the end of its row.
struct Claim {
    inner: Arc<Inner>,
    pool: Option<PoolKey>,
    /// The (package, name) of the job, after `got_job`.
    run: Option<(String, String)>,
}

impl Claim {
    fn new(inner: &Arc<Inner>) -> Claim {
        inner.in_claim.fetch_add(1, Ordering::SeqCst);
        Claim { inner: inner.clone(), pool: None, run: None }
    }

    /// Counts the claim as a run: the claim got a job.
    fn got_job(&mut self, package: &str, name: &str) {
        if self.run.is_none() {
            self.inner.runs.fetch_add(1, Ordering::SeqCst);
            let job = (package.to_string(), name.to_string());
            *self.inner.per_name().entry(job.clone()).or_insert(0) += 1;
            self.run = Some(job);
        }
    }

    /// Counts the run on the pool of the key `key`.
    fn on_pool(&mut self, key: PoolKey) {
        let mut on_pools = self.inner.on_pools.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match on_pools.iter_mut().find(|(address, _)| *address == key) {
            Some((_, count)) => *count += 1,
            None => on_pools.push((key, 1)),
        }
        drop(on_pools);
        self.pool = Some(key);
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        // The count of the pool and the run go first: `idle` sees `in_claim` at 0 only after the count of each pool and the
        // runs are 0 too.
        if let Some(key) = self.pool {
            let mut on_pools = self.inner.on_pools.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(index) = on_pools.iter().position(|(address, _)| *address == key) {
                on_pools[index].1 = on_pools[index].1.saturating_sub(1);
                if on_pools[index].1 == 0 {
                    on_pools.swap_remove(index);
                }
            }
        }
        if let Some(job) = self.run.take() {
            self.inner.runs.fetch_sub(1, Ordering::SeqCst);
            if let Entry::Occupied(mut count) = self.inner.per_name().entry(job) {
                *count.get_mut() -= 1;
                if *count.get() == 0 {
                    count.remove();
                }
            }
            // After the count of the name: the runner that wakes sees the free name. In the drop, so a run that panics
            // wakes it too.
            self.inner.run_ends.send_modify(|value| *value += 1);
        }
        self.inner.in_claim.fetch_sub(1, Ordering::SeqCst);
        self.inner.bump_state();
    }
}

impl Inner {
    fn bump_state(&self) {
        self.state.send_modify(|value| *value += 1);
    }

    fn unended(&self) -> std::sync::MutexGuard<'_, UnendedRuns> {
        self.unended.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn keep_unended(&self, run: UnendedRun) {
        let mut unended = self.unended();
        unended.total += 1;
        if unended.last.len() == UNENDED_KEPT {
            unended.last.pop_front();
        }
        unended.last.push_back(run);
    }

    fn per_name(&self) -> std::sync::MutexGuard<'_, HashMap<(String, String), u32>> {
        self.per_name.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The job names at their `concurrency` in the current pool, as the JSON array of `package NUL name` texts that the
    /// claim skips. An after runner has none: the name of an `after` row is no name of `jobs.define`.
    fn full_names(&self) -> String {
        if self.settings.kind == RunnerKind::After {
            return NO_FULL_NAMES.to_string();
        }
        let registrations = self.pool().registrations();
        let full: Vec<String> = self
            .per_name()
            .iter()
            .filter(|((package, name), runs)| concurrency_limit(&registrations, package, name).is_some_and(|limit| **runs >= limit))
            .map(|((package, name), _)| format!("{package}\0{name}"))
            .collect();
        serde_json::Value::from(full).to_string()
    }

    /// The pool of the source now.
    fn pool(&self) -> Arc<Pool> {
        (self.source)()
    }

    /// The runs on the pool of the key `key`.
    fn count_on(&self, key: PoolKey) -> usize {
        let on_pools = self.on_pools.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        on_pools.iter().find(|(address, _)| *address == key).map_or(0, |(_, count)| *count)
    }

    /// True when no row of this runner's kind runs and no waiting row of it is due at the clock's time. The due time is
    /// read first, then the count: a row is `running` only while the count holds it, so a claim between the two reads
    /// is seen in the count.
    async fn quiet_now(&self) -> Result<bool, String> {
        let next = blocking({
            let (database, kind) = (self.database.clone(), self.settings.kind);
            move || database.next_job_at(kind).map_err(|error| error.to_string())
        })
        .await?;
        let quiet = self.in_claim.load(Ordering::SeqCst) == 0;
        Ok(quiet && next.is_none_or(|at| at > self.clock.now_ms()))
    }

    /// True when a row of the runner's kind is due now. A failed read counts as due: the claim then reads again, and its
    /// failure takes the backoff of a failed claim.
    async fn due_now(&self) -> bool {
        let next = blocking({
            let (database, kind) = (self.database.clone(), self.settings.kind);
            move || database.next_job_at(kind).map_err(|error| error.to_string())
        })
        .await;
        match next {
            Ok(next) => next.is_some_and(|at| at <= self.clock.now_ms()),
            Err(_) => true,
        }
    }

    /// Resolves when `quiet_now` is true; it checks again after each change of the state of the runner.
    async fn idle(inner: Arc<Inner>) {
        let mut state = inner.state.subscribe();
        loop {
            state.borrow_and_update();
            match inner.quiet_now().await {
                Ok(true) => return,
                Ok(false) => {}
                Err(error) => {
                    tracing::error!(error = %error, "the next due job could not be read; idle ends");
                    return;
                }
            }
            if state.changed().await.is_err() {
                return;
            }
        }
    }

    /// True when the runner waits for an after runner (`JobSettings::wait_for_after`, `Jobs::start_pair`) and that
    /// runner has a row that runs or is due. A failed read counts as open: the job waits (fail closed).
    async fn after_open(&self) -> bool {
        match &self.after {
            Some(after) if self.settings.wait_for_after => !after.quiet_now().await.unwrap_or(false),
            _ => false,
        }
    }

    /// With `JobSettings::wait_for_after`: waits until the after runner has no row that runs or is due, and logs one
    /// `debug` event for a wait that has to wait (plan 4d, ruling 7).
    async fn wait_for_after(&self) {
        let Some(after) = &self.after else { return };
        if !self.after_open().await {
            return;
        }
        tracing::debug!("job_claim_waits_for_after: an after run is open; the runner waits before it takes a place");
        self.waits_for_after.fetch_add(1, Ordering::SeqCst);
        self.bump_state();
        Inner::idle(after.clone()).await;
    }

    /// For an after runner: when the `waiting` rows are above `JobSettings::backlog_level`, logs `after_hook_backlog`
    /// (`warn`, with the count), at most once in `BACKLOG_WARN_PERIOD_MS` of the clock (ruling 10 of g88). No run is
    /// dropped. The read of the level stops at the level, so that a long queue costs no more than the level.
    async fn check_backlog(&self) {
        if self.settings.kind != RunnerKind::After {
            return;
        }
        let now = self.clock.now_ms();
        let last = *self.backlog_warned_at.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if last.is_some_and(|last| now.saturating_sub(last) < BACKLOG_WARN_PERIOD_MS) {
            return;
        }
        let level = self.settings.backlog_level;
        let counted = blocking({
            let database = self.database.clone();
            move || database.waiting_after_rows(level.saturating_add(1)).map_err(|error| error.to_string())
        })
        .await;
        match counted {
            Ok(count) if count > level => {}
            Ok(_) => return,
            Err(error) => {
                tracing::error!(error = %error, "the waiting after runs could not be counted");
                return;
            }
        }
        // Above the level: one read of the whole count, at most once in the period.
        let waiting = blocking({
            let database = self.database.clone();
            move || database.waiting_after_rows(usize::MAX).map_err(|error| error.to_string())
        })
        .await
        .unwrap_or(level.saturating_add(1));
        *self.backlog_warned_at.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(now);
        tracing::warn!(
            waiting,
            level,
            "after_hook_backlog: more after runs wait than the level of --after-hook-backlog; each one still runs"
        );
    }

    /// The hold of `Jobs::hold_claims_for_tests` after a claim.
    #[cfg(feature = "test-support")]
    async fn hold_claim(&self) {
        self.hold_at(&self.claims).await;
    }

    /// The hold of `Jobs::hold_ends_for_tests` before the end of the row of a run.
    #[cfg(feature = "test-support")]
    async fn hold_end(&self) {
        self.hold_at(&self.ends).await;
    }

    #[cfg(feature = "test-support")]
    async fn hold_at(&self, hold: &ClaimHold) {
        let mut released = hold.released.subscribe();
        released.borrow_and_update();
        if !hold.on.load(Ordering::SeqCst) {
            return;
        }
        hold.held.fetch_add(1, Ordering::SeqCst);
        self.bump_state();
        // An error is a sender that has gone: the runner ends anyway.
        let _ = released.changed().await;
    }
}

/// The number of the server code of the `yjs` triggers now; 0 with no `yjs` service.
fn trigger_epoch_of(inner: &Inner) -> u64 {
    inner.pool().yjs().map_or(0, |service| service.trigger_epoch())
}

/// One run of a claimed row on `place`, then the end of its row. The permit and the claim (with the count of its pool) go
/// at the end. `epoch` is [`trigger_epoch_of`] from before the place.
async fn run_job(inner: Arc<Inner>, job: ClaimedJob, place: Place, permit: OwnedSemaphorePermit, claim: Claim, epoch: u64) {
    let started = Instant::now();
    let mut trigger = None;
    let (end, span) = if job.kind == inner.settings.kind {
        match inner.settings.kind {
            RunnerKind::Job => {
                let request_id = request_id(inner.clock.now_ms());
                // The generation of the place runs the job (spec 11.5): its build id, and its table below.
                let span = span_of(&job, &request_id, place.build_id(), claim.pool);
                let (end, run) = run_claimed_job(&inner, &job, place, (request_id, &span, started), epoch).await;
                trigger = run;
                (end, span)
            }
            RunnerKind::After => run_after(&inner, &job, place, claim.pool, started).await,
        }
    } else {
        // The claim reads rows of the runner's kind only; a row of another kind never runs here (C4 of g88).
        drop(place);
        let span = tracing::Span::current();
        tracing::error!(job_id = %job.id, kind = job.kind.as_str(), "job_kind_wrong: a claim gave a row of another kind; it fails");
        (JobEnd::Failed { error: format!("a runner of the kind {} claimed it", inner.settings.kind.as_str()) }, span)
    };
    if inner.settings.kind == RunnerKind::After {
        match &end {
            JobEnd::Retry { .. } => {
                inner.after_attempts_failed.fetch_add(1, Ordering::SeqCst);
            }
            JobEnd::Failed { .. } => {
                inner.after_attempts_failed.fetch_add(1, Ordering::SeqCst);
                inner.after_failed.fetch_add(1, Ordering::SeqCst);
            }
            JobEnd::Done | JobEnd::Again { .. } => {}
        }
    }
    #[cfg(feature = "test-support")]
    inner.hold_end().await;
    // An end in read-only mode is refused (plan 9-1, ruling 14): the row stays `running`, and holds its claim, until the
    // mode ends; then the end is stored.
    let ended = loop {
        let (database, id, end) = (inner.database.clone(), job.id.clone(), end.clone());
        match blocking(move || Ok(database.end_job(&id, end))).instrument(span.clone()).await {
            Ok(Err(WriteError::ReadOnly)) => inner.database.read_only().off().await,
            Ok(result) => break result.map_err(|error| error.to_string()),
            Err(error) => break Err(error),
        }
    };
    span.in_scope(|| match ended {
        Ok(None) => {}
        Ok(Some(twin)) => tracing::warn!(
            job_id = %job.id, by = %twin, package = %job.package, name = %job.name,
            "job_replaced: a waiting job of the package {} with the same name and key runs in the place of this job", job.package
        ),
        Err(error) if inner.settings.kind == RunnerKind::After => {
            // Item m7 of the branch review: the row stays `running` until the next start, and the end of the claim lets
            // `settled` resolve. So the run counts as a failed run, and `settled` reports it. A `Failed` end is counted
            // already; a `Retry` end counted its failed attempt, and the run counts as failed now.
            match &end {
                JobEnd::Failed { .. } => {}
                JobEnd::Retry { .. } => {
                    inner.after_failed.fetch_add(1, Ordering::SeqCst);
                }
                JobEnd::Done | JobEnd::Again { .. } => {
                    inner.after_attempts_failed.fetch_add(1, Ordering::SeqCst);
                    inner.after_failed.fetch_add(1, Ordering::SeqCst);
                }
            }
            tracing::error!(
                run_id = %job.id, package = %job.package, name = %job.name, error = %error,
                "after_hook_end_lost: the end of an after run was not stored; the row stays running until the next start, and the run counts as failed"
            );
        }
        Err(error) => {
            tracing::error!(
                job_id = %job.id, package = %job.package, name = %job.name, error = %error,
                "job_end_failed: the end of a job run was not stored; the row stays running until the next start"
            );
            // Before the count of the run goes: a wait that sees the runner quiet sees this too.
            inner.keep_unended(UnendedRun { id: job.id.clone(), package: job.package.clone(), name: job.name.clone(), error });
        }
    });
    // The row has its end: appends that came during the run can make one more job.
    if trigger.is_some()
        && let (Some(key), Some(service)) = (&job.key, inner.pool().yjs())
    {
        service.trigger_ran(DocumentId::from(key.as_str()));
    }
    inner.ended.fetch_add(1, Ordering::SeqCst);
    drop(permit);
    drop(claim);
}

/// The run of a claimed row of the job runner: a job of server code, or the job of a `yjs.onAppend` trigger (of server
/// code or of a Rust package), in `span`. It records the end of the span, and gives the end of the row and the record of
/// the run of a trigger. `epoch` is [`trigger_epoch_of`] from before the place.
async fn run_claimed_job(
    inner: &Inner,
    job: &ClaimedJob,
    place: Place,
    (request_id, span, started): (String, &tracing::Span, Instant),
    epoch: u64,
) -> (JobEnd, Option<Arc<TriggerRun>>) {
    // A trigger that the host registered (a Rust package) has no registration in the bundle.
    let native = inner.pool().yjs().and_then(|service| service.native_trigger(&job.package, &job.name));
    let trigger = match &native {
        Some(_) => TriggerRun::of_payload(&job.payload).map(Arc::new),
        None => trigger_of(&place.registrations(), job),
    };
    // An earlier attempt of the job covered its own appends: this one goes on from there.
    let tried_of = job.key.as_deref().filter(|_| trigger.is_some()).map(DocumentId::from);
    if let Some(run) = &trigger
        && let (Some(document), Some(service)) = (&tried_of, inner.pool().yjs())
    {
        run.cover(service.trigger_tried(document));
    }
    let (end, outcome) = match native {
        Some(handler) => run_native(inner, job, place, handler, trigger.clone()).instrument(span.clone()).await,
        None => run_on_place(inner, job, place, request_id, trigger.clone()).instrument(span.clone()).await,
    };
    record_end(span, started, outcome);
    // Before the end of the row, for each end: a run that failed for good does not enqueue its own appends again.
    if let Some(run) = &trigger
        && let (Some(document), Some(service)) = (&tried_of, inner.pool().yjs())
    {
        service.set_trigger_tried(document, run.covered(), epoch);
    }
    // The mark comes before the end of the row, so a stop between them runs the job again (at least once, spec 15.3).
    if let Some(run) = &trigger
        && matches!(end, JobEnd::Done)
    {
        mark_notified(inner, job, run.covered()).instrument(span.clone()).await;
    }
    (end, trigger)
}

/// The record of the run when the job is one of `yjs.onAppend`. The job of a trigger has a reserved name, so only the
/// trigger enqueues it, with its payload.
fn trigger_of(registrations: &Registrations, job: &ClaimedJob) -> Option<Arc<TriggerRun>> {
    let package = PackageName::parse(&job.package).ok()?;
    let registration = registrations.all.get(registrations.job_of(&package, &job.name)?)?;
    if registration.kind != RegistrationKind::YjsTrigger {
        return None;
    }
    TriggerRun::of_payload(&job.payload).map(Arc::new)
}

/// Sets the mark of the document of `job` to `seq` after a run that ended with no error. In read-only mode it waits, as
/// the end of the row does.
async fn mark_notified(inner: &Inner, job: &ClaimedJob, seq: u64) {
    let Some(key) = &job.key else { return };
    loop {
        let (database, document) = (inner.database.clone(), DocumentId::from(key.as_str()));
        match blocking(move || Ok(database.yjs_mark_notified(&document, seq))).await {
            Ok(Err(StoreError::ReadOnly)) => inner.database.read_only().off().await,
            // A document that is gone has no mark.
            Ok(Ok(()) | Err(StoreError::UnknownDocument(_))) => return,
            Ok(Err(error)) => {
                tracing::error!(job_id = %job.id, error = %error, "the mark of a trigger was not stored; the next start runs it again");
                return;
            }
            Err(error) => {
                tracing::error!(job_id = %job.id, error = %error, "the mark of a trigger was not stored; the next start runs it again");
                return;
            }
        }
    }
}

/// The span of a job run (spec 12.2, item 2): `info`, with the request id of the run and `enqueued_by`, the request id
/// of the enqueue; `pool`, the key of the pool of the run (its start id and its index, `PoolId`'s form); `duration_us`,
/// `outcome` and `reason` are recorded at its end.
fn span_of(job: &ClaimedJob, request_id: &str, build_id: &str, pool: Option<PoolKey>) -> tracing::Span {
    tracing::info_span!(
        "ferrobase.job",
        package = job.package.as_str(),
        kind = "job",
        job = job.name.as_str(),
        job.id = job.id.as_str(),
        attempt = job.attempts,
        request_id,
        enqueued_by = job.origin.as_deref(),
        depth = 0_u8,
        build_id,
        pool = pool.map(tracing::field::display),
        duration_us = tracing::field::Empty,
        outcome = tracing::field::Empty,
        reason = tracing::field::Empty,
    )
}

/// The call of the job on its place, with the request id of the run: how its row ends, and the outcome of its span.
async fn run_on_place(
    inner: &Inner,
    job: &ClaimedJob,
    place: Place,
    request_id: String,
    trigger: Option<Arc<TriggerRun>>,
) -> (JobEnd, Outcome) {
    let registrations = place.registrations();
    let payload: serde_json::Value = match ferrobase_json::from_str(&job.payload) {
        Ok(payload) => payload,
        Err(error) => {
            drop(place);
            tracing::error!(job_id = %job.id, name = %job.name, "job_payload_invalid: the stored payload is not JSON; the job fails");
            return (JobEnd::Failed { error: format!("the stored payload is not JSON: {error}") }, Outcome::ERROR);
        }
    };
    let input = json!({ "payload": payload, "job": { "id": job.id, "name": job.name, "attempt": job.attempts } }).to_string();
    // A package that is not a package name has no job: the row fails as a job that the bundle does not define.
    let Ok(package) = PackageName::parse(&job.package) else {
        drop(place);
        tracing::error!(job_id = %job.id, name = %job.name, "job_unknown: the package of the job is not a package name; the job fails");
        return (JobEnd::Failed { error: "unknown_job".to_string() }, Outcome::ERROR);
    };
    let call = TopCall {
        // By its package and its name: each attempt finds the function in the table of its own place's generation (a
        // thread end can move the call to a new generation).
        target: match trigger {
            Some(run) => TopTarget::Trigger { package, name: job.name.clone(), run },
            None => TopTarget::Job { package, name: job.name.clone() },
        },
        input,
        // The run's writes carry the impersonation mark of the write that enqueued the job; a job that the system
        // enqueued has none (ruling 3 of the merge of 3a into 1c).
        // A job run acts for no user: its writes are `job` in the audit log.
        origin: Origin { mark: job.mark.clone(), kind: ferrobase_data::ActorKind::Job, ..Origin::new(request_id, None) },
        limit: inner.pool().call_limit(),
        wall_limit: inner.pool().call_wall_limit(),
        job: Some(job.id.clone()),
        route: None,
        seq: None,
        listener: None,
    };
    // The count of the enters of the read-only mode before the run: the end compares it (`failed_attempt`).
    let entries = inner.database.read_only().entries();
    let result = place.run(call).await;
    let outcome = Outcome::of_result(&result);
    match result {
        Ok(_) => (JobEnd::Done, outcome),
        Err(CallError::UnknownJob(_)) => {
            // Spec 11.4: a claimed job that the bundle does not define fails at once, with no retry.
            tracing::error!(job_id = %job.id, name = %job.name, "job_unknown: the bundle defines no job of this name; the job fails");
            (JobEnd::Failed { error: "unknown_job".to_string() }, outcome)
        }
        Err(failure) => {
            let limit = attempts_limit(&registrations, &inner.settings, &job.package, &job.name);
            (failed_attempt(inner, limit, (job, entries), &failure, None), outcome)
        }
    }
}

/// One run of a claimed `after` row on `place` (rulings 2, 7 and 8 of g88): its end, and its span, whose end is recorded.
/// A row that the runner cannot read back fails at once, with the `error` event `after_hook_invalid` (C8 of g88).
async fn run_after(inner: &Inner, job: &ClaimedJob, place: Place, pool: Option<PoolKey>, started: Instant) -> (JobEnd, tracing::Span) {
    let run = match AfterRun::of_row(job) {
        Ok(run) => run,
        Err(error) => {
            drop(place);
            let span = tracing::debug_span!(
                "ferrobase.after",
                package = job.package.as_str(),
                kind = "after",
                run.id = job.id.as_str(),
                attempt = job.attempts,
                duration_us = tracing::field::Empty,
                outcome = tracing::field::Empty,
                reason = tracing::field::Empty,
            );
            span.in_scope(|| {
                tracing::error!(
                    run_id = %job.id, package = %job.package, name = %job.name, error = %error,
                    "after_hook_invalid: the stored after run is not one that the runner knows; it fails"
                );
            });
            record_end(&span, started, Outcome::ERROR);
            return (JobEnd::Failed { error }, span);
        }
    };
    let span = crate::after::span_of(&run, job, place.build_id(), pool);
    let (end, outcome) = after_on_place(inner, job, &run, place).instrument(span.clone()).await;
    record_end(&span, started, outcome);
    (end, span)
}

/// The call of the hook of the `after` run `run` on its place: how its row ends, and the outcome of its span. A hook
/// that the table of the place's generation does not have ends the row `Done`, with the `warn` event `after_hook_gone`
/// (ruling 2 of g88): another hook never runs in its place. A run that ends `out_of_memory` with less than the most
/// memory of an `after` run runs again at once with that memory, one time in its attempt: the size of a context does not
/// tell the memory that its values take. Its writes have the same keys, so a write that committed is not repeated.
async fn after_on_place(inner: &Inner, job: &ClaimedJob, run: &AfterRun, place: Place) -> (JobEnd, Outcome) {
    let call = || TopCall {
        target: TopTarget::After { hook: run.hook.clone(), collection: run.collection.clone(), operation: run.operation },
        input: run.input_text(&job.id, job.attempts, job.created_at_ms),
        origin: run.origin.clone(),
        limit: inner.pool().call_limit(),
        wall_limit: inner.pool().call_wall_limit(),
        // The writes of the run have keys, as those of a job (ruling 7 of g88): a run again does not repeat a write that
        // committed.
        job: Some(job.id.clone()),
        route: None,
        seq: None,
        listener: None,
    };
    let entries = inner.database.read_only().entries();
    let (pool, memory) = (place.pool(), place.memory());
    let mut result = place.run(call()).await;
    if matches!(result, Err(CallError::OutOfMemory))
        && let Some(pool) = pool
        && let Some(memory) = pool.after_memory_above(memory)
        && let Some(place) = larger_after_place(&pool, memory).await
    {
        tracing::debug!(run_id = %job.id, memory_bytes = memory, "after_hook_memory_raised: the run runs again with the most memory");
        result = place.run(call()).await;
    }
    let outcome = Outcome::of_result(&result);
    match result {
        Ok(_) => (JobEnd::Done, outcome),
        Err(CallError::UnknownJob(_)) => {
            // `warn` (a controller ruling of g88): a write whose after run never ran is a change that an operator must see.
            tracing::warn!(
                package = %run.hook.package, collection = %run.collection, operation = run.operation.as_str(),
                ordinal = run.hook.ordinal, run_id = %job.id,
                "after_hook_gone: the server code has no after hook of this reference; the run ends and does not run again"
            );
            (JobEnd::Done, outcome)
        }
        Err(failure) => (failed_attempt(inner, inner.settings.attempts, (job, entries), &failure, Some(run)), outcome),
    }
}

/// A place of the class `After` of `pool` with the memory `memory`, on its current generation; `None` when the pool
/// ended.
async fn larger_after_place(pool: &Arc<Pool>, memory: usize) -> Option<Place> {
    loop {
        match pool.place_wait_with_memory(Class::After, pool.current_generation(), Some(memory)).await {
            PlaceWait::Place(place) => return Some(place),
            // A swap ended the threads of the generation that the wait named: the next wait names the current one.
            PlaceWait::Gone => {}
            // Only a `stream` route call is refused.
            PlaceWait::Closed | PlaceWait::Refused => return None,
        }
    }
}

/// The run of a trigger that the host registered: its function, not a call of server code. The place goes first, so the
/// function holds no runtime while the writes it makes run hooks. It ends as a run of server code does.
async fn run_native(
    inner: &Inner,
    job: &ClaimedJob,
    place: Place,
    handler: NativeTrigger,
    run: Option<Arc<TriggerRun>>,
) -> (JobEnd, Outcome) {
    let registrations = place.registrations();
    drop(place);
    let payload: serde_json::Value = ferrobase_json::from_str(&job.payload).unwrap_or_default();
    let number = |key: &str| payload.get(key).and_then(serde_json::Value::as_u64);
    let (Some(run), Some(seq), Some(from_seq)) = (run, number("seq"), number("fromSeq")) else {
        tracing::error!(job_id = %job.id, name = %job.name, "job_payload_invalid: the stored payload is not that of a trigger; the job fails");
        return (JobEnd::Failed { error: "the stored payload is not that of a trigger".to_string() }, Outcome::ERROR);
    };
    let entries = inner.database.read_only().entries();
    let call = NativeTriggerRun { target: run.target().clone(), seq, from_seq, run, limit: inner.pool().call_limit() };
    let Err(failure) = handler(call).await else { return (JobEnd::Done, Outcome::OK) };
    let thrown = CallError::Thrown {
        code: Some(failure.code.to_string()),
        reason: None,
        field: None,
        message: failure.message,
        stack: String::new(),
    };
    let outcome = Outcome::of_result(&Err(thrown.clone()));
    if failure.permanent {
        tracing::error!(name = %job.name, job_id = %job.id, error = %error_text(&thrown), "job_failed: a job can not run");
        return (JobEnd::Failed { error: error_text(&thrown) }, outcome);
    }
    if failure.uncounted {
        let delay = i64::try_from(inner.settings.retry_delay(1).as_millis()).unwrap_or(i64::MAX);
        tracing::info!(name = %job.name, job_id = %job.id, error = %error_text(&thrown), "job_not_run: this process cannot run the job; it waits again");
        return (JobEnd::Again { run_at_ms: inner.clock.now_ms().saturating_add(delay), error: error_text(&thrown) }, outcome);
    }
    let limit = attempts_limit(&registrations, &inner.settings, &job.package, &job.name);
    (failed_attempt(inner, limit, (job, entries), &thrown, None), outcome)
}

/// The end of a failed attempt (spec 11.4): the `warn` event `job_attempt_failed`, then a retry or, at the attempts
/// `limit`, `failed` and the `error` event `job_failed`; for the `after` run `after`, the events `after_hook_attempt_failed`
/// and `after_hook_failed` (ruling 8 of g88). `entries` is the count of the enters of the read-only mode at the start of
/// the run.
fn failed_attempt(inner: &Inner, limit: u32, (job, entries): (&ClaimedJob, u64), failure: &CallError, after: Option<&AfterRun>) -> JobEnd {
    // The events have the stack (mapped, spec 12.3) in the field `stack`; the stored error has it after the message.
    let out_of_memory = after.is_some() && matches!(failure, CallError::OutOfMemory);
    // An `after` run that has no more memory to get: its reason names what an operator can change.
    let text = if out_of_memory {
        let bytes = job.payload.len();
        format!("out_of_memory: the context of the run has {bytes} bytes; --call-memory-max-mb sets the most memory of a run")
    } else {
        error_text(failure)
    };
    let stack = stack_of(failure);
    let read_only = inner.database.read_only();
    // The code alone is not enough: server code can throw `read_only` itself. The run met the mode only when the mode is
    // on now or an enter came during the run (server state).
    let met_the_mode = read_only.is_on() || read_only.entries() != entries;
    if met_the_mode && matches!(failure, CallError::Thrown { code: Some(code), .. } if code == "read_only") {
        // A write of the run met the read-only mode (plan 9-1, ruling 14): no fault of the job, so the run does not count.
        tracing::info!(name = %job.name, job_id = %job.id, attempt = job.attempts, "job_read_only: a run of a job met the read-only mode; it runs again after the mode");
        return JobEnd::Again { run_at_ms: inner.clock.now_ms(), error: text };
    }
    let error = if stack.is_empty() { text.clone() } else { format!("{text}\n{stack}") };
    let (outcome, attempt) = (failure.outcome(), job.attempts);
    let last = attempt >= limit;
    if let Some(run) = after {
        let reason = failure.reason().unwrap_or_default();
        let detail = if out_of_memory { text.clone() } else { crate::after::detail(failure) };
        let (collection, operation, seq) = (run.collection.to_string(), run.operation.as_str(), run.seq);
        if last {
            tracing::error!(
                package = %run.hook.package, collection, operation, seq, run_id = %job.id, attempts = attempt, outcome, reason,
                detail = %detail, stack, "after_hook_failed: an after hook failed at each of its attempts; the row stays failed and the write stays"
            );
        } else {
            tracing::warn!(
                package = %run.hook.package, collection, operation, seq, run_id = %job.id, attempt, outcome, reason,
                detail = %detail, stack, "after_hook_attempt_failed: a run of an after hook failed; it runs again"
            );
        }
    } else {
        match failure.reason() {
            Some(reason) => tracing::warn!(
                name = %job.name, job_id = %job.id, attempt, outcome, reason, error = %text, stack,
                "job_attempt_failed: a run of a job failed"
            ),
            None => {
                tracing::warn!(name = %job.name, job_id = %job.id, attempt, outcome, error = %text, stack, "job_attempt_failed: a run of a job failed");
            }
        }
    }
    if !last {
        let delay = i64::try_from(inner.settings.retry_delay(attempt).as_millis()).unwrap_or(i64::MAX);
        return JobEnd::Retry { run_at_ms: inner.clock.now_ms().saturating_add(delay), error };
    }
    if after.is_none() {
        tracing::error!(name = %job.name, job_id = %job.id, attempts = attempt, error = %text, stack, "job_failed: a job failed at each of its attempts");
    }
    JobEnd::Failed { error }
}

/// The mapped stack of a throw; empty for each other failure.
fn stack_of(failure: &CallError) -> &str {
    match failure {
        CallError::Thrown { stack, .. } => stack,
        _ => "",
    }
}

/// The stored error of a failed attempt (spec 11.4) without the stack: the message of a throw; `out_of_memory`;
/// `runtime_recreated: <reason>`; `runtime_thread_abandoned`; else the outcome and the reason.
pub(crate) fn error_text(failure: &CallError) -> String {
    match failure {
        CallError::Thrown { message, .. } => message.clone(),
        CallError::OutOfMemory => "out_of_memory".to_string(),
        CallError::Recreated(reason) => format!("runtime_recreated: {reason}"),
        CallError::Abandoned => "runtime_thread_abandoned".to_string(),
        CallError::NeverEnds => "error: never_ends".to_string(),
        CallError::LoadFailed(reason) => format!("error: load_failed: {reason}"),
        CallError::UnknownJob(_) => "unknown_job".to_string(),
        CallError::UnknownRegistryEntry { .. } => "unknown_registry_entry".to_string(),
        CallError::Floating => "error: floating".to_string(),
        CallError::Timeout(_) => format!("{}: {}", failure.outcome(), failure.reason().unwrap_or_default()),
    }
}

/// The request id of a run: a new ULID.
fn request_id(now_ms: i64) -> String {
    let mut random = [0_u8; 10];
    // With no random source the id still differs by its time; a request id is for the log only.
    let _ = getrandom::fill(&mut random);
    ferrobase_data::new_ulid(u64::try_from(now_ms).unwrap_or(0), random)
}
