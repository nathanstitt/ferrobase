//! The job runner (docs/specs/2026-12-06-js-runtime-3-design.md, sections 11.3 to 11.6; plan 2, Task 3).
//!
//! One runner task takes a job permit (a semaphore of `JobSettings::concurrency`), then a place of the class `Job` on a
//! shared thread, then claims the next due job on the writer. With a job it spawns the run and loops. With none it
//! gives the place and the permit back and waits for the first of: the wake of an enqueue (`Database::job_wake`), the
//! end of a run, and the `run_at` of the next waiting job on the writer's clock. A run is one top-level call on its
//! place (`Place::run`); its end deletes the row, sets it back to `waiting` at its retry time, or sets it to `failed`.
//!
//! The lock order is the one of the pool: the place, then a write runtime (inside the call), then the writer.
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ferrobase_data::{
    ClaimedJob, Clock, Database, JobEnd, Origin, PackageName, WriteError,
    yjs::{DocumentId, StoreError},
};
use serde_json::json;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinSet;
use tracing::Instrument;

use crate::trace::{Outcome, record_end};
use crate::{
    CallError, Class, NativeTrigger, NativeTriggerRun, Place, Pool, PoolKey, PoolSettings, RegistrationKind, Registrations, TopCall,
    TopTarget, TriggerRun,
};

/// The job permits of each shared thread by default (spec 11.3).
const PERMITS_PER_THREAD: usize = 4;

/// The wait of the runner after the first failed claim; each next failure doubles it, up to `CLAIM_BACKOFF_MAX`.
const CLAIM_BACKOFF_FIRST: Duration = Duration::from_secs(1);

/// The longest wait of the runner after a failed claim.
const CLAIM_BACKOFF_MAX: Duration = Duration::from_secs(60);

/// The settings of the job runner.
#[derive(Debug, Clone, Copy)]
pub struct JobSettings {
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
    /// True for the runner of a fresh seed run (plan 4d, ruling 7): before each claim it waits until no `after` run is
    /// queued or running, so a job starts only when no hook runs. `false` in `for_pool`.
    pub wait_for_after: bool,
}

impl JobSettings {
    /// The defaults for a pool: `concurrency` is 4 for each shared thread of `pool`, at least 1; 5 attempts; 10 s; 1 h;
    /// 7 days.
    #[must_use]
    pub fn for_pool(pool: &PoolSettings) -> JobSettings {
        JobSettings {
            concurrency: pool.shared_threads.saturating_mul(PERMITS_PER_THREAD).max(1),
            attempts: 5,
            retry_base: Duration::from_secs(10),
            retry_max: Duration::from_secs(3600),
            failed_retention: ferrobase_data::DEFAULT_FAILED_JOB_RETENTION,
            wait_for_after: false,
        }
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
    permits: Arc<Semaphore>,
    /// The runs that hold a claim: counted from before the claim to after the end of the row, so that a `running` row
    /// is always counted.
    running: AtomicUsize,
    /// The runs that ended (their row was changed after the run).
    ended: AtomicU64,
    /// The claims that failed.
    claims_failed: AtomicU64,
    /// The claims that waited for the `after` runs (`JobSettings::wait_for_after`).
    waits_for_after: AtomicU64,
    /// The waits of the runner for the end of the read-only mode, before a claim.
    read_only_waits: AtomicU64,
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
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|error| WriteError::ServerError(format!("the job runner needs a tokio runtime: {error}")))?;
        let registrations = source().registrations();
        let recovered = database.recover_jobs(&|package, name| attempts_limit(&registrations, &settings, package, name))?;
        if recovered > 0 {
            tracing::info!(recovered, "the runs that a stop cut go back to waiting");
        }
        let inner = Arc::new(Inner {
            clock: database.clock(),
            source,
            on_pools: std::sync::Mutex::new(Vec::new()),
            database,
            settings,
            permits: Arc::new(Semaphore::new(settings.concurrency.max(1))),
            running: AtomicUsize::new(0),
            ended: AtomicU64::new(0),
            claims_failed: AtomicU64::new(0),
            waits_for_after: AtomicU64::new(0),
            read_only_waits: AtomicU64::new(0),
            state: watch::Sender::new(0),
            run_ends: watch::Sender::new(0),
            trace: crate::TraceContext::capture(),
            #[cfg(feature = "test-support")]
            claims: ClaimHold::default(),
            #[cfg(feature = "test-support")]
            ends: ClaimHold::default(),
            #[cfg(feature = "test-support")]
            places: ClaimHold::default(),
        });
        // The path form: `tracing::Instrument` is in scope and implemented for every type, so `inner.trace.instrument(..)`
        // would be its by-value method on the context, not the method of `TraceContext`.
        let runner =
            ferrobase_log::spawn_on(&handle, crate::TraceContext::instrument(&inner.trace, run_loop(inner.clone()))).abort_handle();
        Ok(Arc::new(Jobs { inner, runner }))
    }

    /// The runs that hold a claim now.
    #[must_use]
    pub fn running(&self) -> usize {
        self.inner.running.load(Ordering::SeqCst)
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

    /// Resolves when no job runs and no waiting job is due at the clock's time. It checks again after each claim, each
    /// end of a run and each wake of the runner.
    pub fn idle(&self) -> impl Future<Output = ()> + Send + 'static {
        let inner = self.inner.clone();
        async move {
            let mut state = inner.state.subscribe();
            loop {
                state.borrow_and_update();
                // The due time first, then the count: a row is `running` only while the count holds it, so a claim
                // between the two reads is seen in the count.
                let next = blocking({
                    let database = inner.database.clone();
                    move || database.next_job_at().map_err(|error| error.to_string())
                })
                .await;
                let quiet = inner.running.load(Ordering::SeqCst) == 0;
                match next {
                    Ok(next) if quiet && next.is_none_or(|at| at > inner.clock.now_ms()) => return,
                    Ok(_) => {}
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
    }

    /// The count of the runs that ended since the runner started (a retry counts again).
    #[must_use]
    pub fn ended(&self) -> u64 {
        self.inner.ended.load(Ordering::SeqCst)
    }

    /// Resolves when at least `count` runs ended (their row was changed after the run).
    #[cfg(feature = "test-support")]
    pub fn ended_for_tests(&self, count: u64) -> impl Future<Output = ()> + Send + 'static {
        self.counted_for_tests(count, |inner| &inner.ended)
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
    PackageName::parse(package)
        .ok()
        .and_then(|package| registrations.job_of(&package, name))
        .and_then(|index| registrations.all.get(index))
        .and_then(|registration| registration.attempts)
        .unwrap_or(settings.attempts)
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
    let mut wake = inner.database.job_wake();
    let mut ends = inner.run_ends.subscribe();
    // The wait after the last failed claim; `None` after a claim that did not fail.
    let mut backoff: Option<Duration> = None;
    let read_only = inner.database.read_only();
    loop {
        while runs.try_join_next().is_some() {}
        // No run starts in read-only mode (plan 9-1, ruling 14): the claim waits until the mode ends.
        if read_only.is_held() {
            inner.read_only_waits.fetch_add(1, Ordering::SeqCst);
            inner.bump_state();
            read_only.off().await;
        }
        let Ok(permit) = inner.permits.clone().acquire_owned().await else { return };
        // A wake or an end from here on ends the wait below: none is lost between the claim and the wait.
        wake.borrow_and_update();
        ends.borrow_and_update();
        // Before the place: a runner that holds the only place of a serial pool would keep the `after` runs from theirs.
        inner.wait_for_after().await;
        // The number of the server code, read before the place: the run of a trigger then never records what it tried
        // for code that came after its place (ruling 72).
        let mut epoch = trigger_epoch_of(&inner);
        let Some((place, key)) = place_of(&inner).await else { return };
        #[cfg(feature = "test-support")]
        inner.hold_at(&inner.places).await;
        // A commit can queue an `after` run between the check above and this place: the run goes first (ruling 32), so the
        // place goes back, and the next turn of the loop waits for the runs.
        if inner.settings.wait_for_after && inner.pool().after_open() {
            continue;
        }
        let mut claim = Claim::new(&inner);
        let claimed = blocking({
            let database = inner.database.clone();
            move || Ok(database.claim_job())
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
                inner.bump_state();
                #[cfg(feature = "test-support")]
                inner.hold_claim().await;
                // The job takes its generation after its claim (review 7 of 3a, item 2): a place that a swap made old
                // while the claim ran is given back for a place of the current generation. A place held through the
                // claim keeps the job within the job concurrency. A place of a pool that the source no longer gives goes
                // back too: the run takes a place of the current pool (ruling 16 of plan 4c).
                let (mut place, mut key) = (place, key);
                loop {
                    let pool = inner.pool();
                    if pool.key() == key && place.generation().number == pool.current_generation() {
                        break;
                    }
                    drop((place, pool));
                    epoch = trigger_epoch_of(&inner);
                    let Some((next, next_key)) = place_of(&inner).await else { return };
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
        let next = blocking({
            let database = inner.database.clone();
            move || database.next_job_at().map_err(|error| error.to_string())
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
        tokio::select! {
            woken = wake.changed() => {
                if woken.is_err() {
                    // The database is gone: no job can come.
                    return;
                }
            }
            _ = ends.changed() => {}
            () = due => {}
        }
    }
}

/// A place of a job of the pool that the source gives, and the key of that pool. When the pool ends before it gives a
/// place (an old pool that a drain retired), the source is read again; `None` when the pool of the source itself ended
/// (the stop of the server).
async fn place_of(inner: &Inner) -> Option<(Place, PoolKey)> {
    loop {
        let pool = inner.pool();
        let key = pool.key();
        if let Some(place) = pool.place(Class::Job).await {
            return Some((place, key));
        }
        if Arc::ptr_eq(&inner.pool(), &pool) {
            return None;
        }
    }
}

/// A claim of the runner: counted as running from before the claim; its drop counts the end. After `on_pool`, the run is
/// counted in `Inner::on_pools` too, from before the run to after the end of its row.
struct Claim {
    inner: Arc<Inner>,
    pool: Option<PoolKey>,
}

impl Claim {
    fn new(inner: &Arc<Inner>) -> Claim {
        inner.running.fetch_add(1, Ordering::SeqCst);
        Claim { inner: inner.clone(), pool: None }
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
        // The count of the pool goes first: `idle` sees `running` at 0 only after the count of each pool is 0 too.
        if let Some(key) = self.pool {
            let mut on_pools = self.inner.on_pools.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(index) = on_pools.iter().position(|(address, _)| *address == key) {
                on_pools[index].1 = on_pools[index].1.saturating_sub(1);
                if on_pools[index].1 == 0 {
                    on_pools.swap_remove(index);
                }
            }
        }
        self.inner.running.fetch_sub(1, Ordering::SeqCst);
        self.inner.bump_state();
    }
}

impl Inner {
    fn bump_state(&self) {
        self.state.send_modify(|value| *value += 1);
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

    /// With `JobSettings::wait_for_after`: waits until no `after` run is queued or running, and logs one `debug` event
    /// for a wait that has to wait (plan 4d, ruling 7).
    async fn wait_for_after(&self) {
        let pool = self.pool();
        if !self.settings.wait_for_after || !pool.after_open() {
            return;
        }
        tracing::debug!("job_claim_waits_for_after: an after run is open; the runner waits before it takes a place");
        self.waits_for_after.fetch_add(1, Ordering::SeqCst);
        self.bump_state();
        let settled = pool.settled();
        drop(pool);
        settled.await;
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

/// One run of a claimed job on `place`, then the end of its row. The permit and the claim (with the count of its pool) go
/// at the end. `epoch` is [`trigger_epoch_of`] from before the place.
async fn run_job(inner: Arc<Inner>, job: ClaimedJob, place: Place, permit: OwnedSemaphorePermit, claim: Claim, epoch: u64) {
    let request_id = request_id(inner.clock.now_ms());
    // The generation of the place runs the job (spec 11.5): its build id, and its table below.
    let span = span_of(&job, &request_id, place.build_id(), claim.pool);
    let started = Instant::now();
    // A trigger that the host registered (a Rust package) has no registration in the bundle.
    let native = inner.pool().yjs().and_then(|service| service.native_trigger(&job.package, &job.name));
    let trigger = match &native {
        Some(_) => TriggerRun::of_payload(&job.payload).map(Arc::new),
        None => trigger_of(&place.registrations(), &job),
    };
    // An earlier attempt of the job covered its own appends: this one goes on from there.
    let tried_of = job.key.as_deref().filter(|_| trigger.is_some()).map(DocumentId::from);
    if let Some(run) = &trigger
        && let (Some(document), Some(service)) = (&tried_of, inner.pool().yjs())
    {
        run.cover(service.trigger_tried(document));
    }
    let (end, outcome) = match native {
        Some(handler) => run_native(&inner, &job, place, handler, trigger.clone()).instrument(span.clone()).await,
        None => run_on_place(&inner, &job, place, request_id, trigger.clone()).instrument(span.clone()).await,
    };
    record_end(&span, started, outcome);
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
        mark_notified(&inner, &job, run.covered()).instrument(span.clone()).await;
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
        Err(error) => tracing::error!(
            job_id = %job.id, name = %job.name, error = %error,
            "the end of a job run was not stored; the row stays running until the next start"
        ),
    });
    // The row has its end: appends that came during the run can make one more job.
    if trigger.is_some()
        && let (Some(key), Some(service)) = (&job.key, inner.pool().yjs())
    {
        service.trigger_ran(DocumentId::from(key.as_str()));
    }
    inner.ended.fetch_add(1, Ordering::SeqCst);
    inner.run_ends.send_modify(|value| *value += 1);
    drop(permit);
    drop(claim);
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
    let payload: serde_json::Value = match serde_json::from_str(&job.payload) {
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
        Err(failure) => (failed_attempt(inner, &registrations, (job, entries), &failure), outcome),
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
    let payload: serde_json::Value = serde_json::from_str(&job.payload).unwrap_or_default();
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
    (failed_attempt(inner, &registrations, (job, entries), &thrown), outcome)
}

/// The end of a failed attempt (spec 11.4): the `warn` event `job_attempt_failed`, then a retry or, at the limit,
/// `failed` and the `error` event `job_failed`. `entries` is the count of the enters of the read-only mode at the start
/// of the run.
fn failed_attempt(inner: &Inner, registrations: &Registrations, (job, entries): (&ClaimedJob, u64), failure: &CallError) -> JobEnd {
    // The events have the stack (mapped, spec 12.3) in the field `stack`; the stored error has it after the message.
    let (text, stack) = (error_text(failure), stack_of(failure));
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
    match failure.reason() {
        Some(reason) => tracing::warn!(
            name = %job.name, job_id = %job.id, attempt, outcome, reason, error = %text, stack,
            "job_attempt_failed: a run of a job failed"
        ),
        None => {
            tracing::warn!(name = %job.name, job_id = %job.id, attempt, outcome, error = %text, stack, "job_attempt_failed: a run of a job failed");
        }
    }
    let limit = attempts_limit(registrations, &inner.settings, &job.package, &job.name);
    if attempt < limit {
        let delay = i64::try_from(inner.settings.retry_delay(attempt).as_millis()).unwrap_or(i64::MAX);
        return JobEnd::Retry { run_at_ms: inner.clock.now_ms().saturating_add(delay), error };
    }
    tracing::error!(name = %job.name, job_id = %job.id, attempts = attempt, error = %text, stack, "job_failed: a job failed at each of its attempts");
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
fn error_text(failure: &CallError) -> String {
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
