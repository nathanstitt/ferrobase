//! The scheduler of `cron.schedule` (docs/plans/2026-12-12-js-runtime-3b.md, ruling 22).
//!
//! One task keeps the next run of each schedule of the current generation of the pool in the table `_cron`. It waits on
//! the clock of the database for the earliest `next_at` (and for a swap), then fires each schedule that is due: one
//! small write transaction enqueues the job with the key `cron:<name>:<due>` and moves `next_at`, so a due time never
//! makes two waiting jobs. At the start and after each swap the table `_cron` is made equal to the schedules of the
//! bundle. A run that was missed while the server was stopped is enqueued one time, and the next run is planned from
//! the time now.
use std::future::Future;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ferrobase_data::{Clock, CronRow, Database, DbError, Origin, PackageName, ShiftedClock, UlidMaker};
use tokio::sync::{mpsc, oneshot, watch};

use crate::{CronSpec, Pool};

/// The `next_at` of a schedule that never matches again (`0 0 30 2 *`): never due.
const NEVER: i64 = i64::MAX;

/// The wait of the scheduler after a failed write.
const RETRY_AFTER: Duration = Duration::from_secs(1);

/// What ends the wait of the scheduler for the next schedule.
#[derive(Debug, Clone)]
pub enum CronWaits {
    /// The clock of the database reaches the time of the schedule.
    Real,
    /// A move of this clock reaches it (`test.cron = held` of `test-server`): the time that passes fires nothing. It is
    /// the clock of the database of the scheduler.
    Held(ShiftedClock),
}

/// Why [`Cron::run_now`] fired nothing.
#[derive(Debug)]
pub enum CronRefusal {
    /// No schedule of this package has this name.
    UnknownSchedule,
    /// A waiting job already has the key `cron:<name>:<at>` of this run (a run of the same millisecond, or a job that app
    /// code enqueued with this key), so the run added no job.
    AlreadyQueued,
    /// The scheduler stopped.
    Stopped,
    /// The job of the run could not be enqueued.
    Failed(DbError),
}

/// The most calls of [`Cron::run_now`] that wait for the task; a later call waits for a place.
const RUNS_QUEUED: usize = 8;

/// One call of [`Cron::run_now`] for the task.
struct RunNow {
    package: String,
    name: String,
    reply: oneshot::Sender<Result<(), CronRefusal>>,
}

/// The scheduler: one task that waits on the clock for the earliest `next_at`, fires each due schedule, and syncs the
/// table at a swap. Its drop stops the task.
pub struct Cron {
    inner: Arc<Inner>,
    task: tokio::task::AbortHandle,
}

struct Inner {
    /// The pool whose schedules the table holds, as a function (ruling 16 of plan 4c): read at each sync and each fire.
    source: crate::JobsPoolSource,
    /// Goes up when the source gives another pool (`Cron::pool_replaced`): the task syncs again and follows the swaps of
    /// that pool.
    replaced: watch::Sender<u64>,
    /// The key of the pool of the last sync (`Pool::key`), with `synced`: a sync of another pool is another sync.
    synced_pool: Mutex<Option<crate::PoolKey>>,
    database: Arc<Database>,
    clock: Arc<dyn Clock>,
    waits: CronWaits,
    /// The sender of the calls of [`Cron::run_now`]: only the task fires a schedule.
    runs: mpsc::Sender<RunNow>,
    /// Goes up at each pass of the task, so that `idle` checks again.
    state: watch::Sender<u64>,
    /// The package, the name and the `next_at` of each schedule, as the table holds them.
    planned: Mutex<Vec<(String, String, i64)>>,
    /// The generation of the pool whose schedules the table holds; `u64::MAX` before the first sync.
    synced: AtomicU64,
    /// The fires in flight.
    firing: AtomicUsize,
    /// The writes of the task that failed (a fire, a read or a sync).
    failures: AtomicU64,
    /// The waits of the task for the end of the read-only mode.
    read_only_waits: AtomicU64,
    ids: Mutex<UlidMaker>,
    /// The subscriber and the span of the caller of `start` (in a shard, the `org` span of the app, plan 9-1): the task
    /// runs in them.
    trace: crate::TraceContext,
}

impl Cron {
    /// Makes the table `_cron` equal to the schedules of the current generation of `pool` (a new schedule or one whose
    /// spec, job or payload changed is planned from now), then starts the task on the current tokio runtime. The task
    /// fires first each schedule that is already due.
    ///
    /// # Errors
    ///
    /// The sync failed (`storage`, `server_busy`); `server_error` when no tokio runtime runs.
    pub fn start(pool: Arc<Pool>, database: Arc<Database>) -> Result<Arc<Cron>, DbError> {
        Cron::start_with_source(Arc::new(move || pool.clone()), database, CronWaits::Real)
    }

    /// Fires the schedule `name` of `package` one time, as a run at the clock's time. Its next run stays.
    ///
    /// # Errors
    ///
    /// [`CronRefusal`].
    pub fn run_now(&self, package: &str, name: &str) -> impl Future<Output = Result<(), CronRefusal>> + Send + 'static {
        let runs = self.inner.runs.clone();
        let (reply, answer) = oneshot::channel();
        let run = RunNow { package: package.to_string(), name: name.to_string(), reply };
        async move {
            runs.send(run).await.map_err(|_| CronRefusal::Stopped)?;
            answer.await.unwrap_or(Err(CronRefusal::Stopped))
        }
    }

    /// As [`Cron::start`], with the pool `source()`, read at each sync and fire (ruling 16 of plan 4c). The caller calls
    /// [`Cron::pool_replaced`] when the source gives another pool: the table is synced with it.
    ///
    /// # Errors
    ///
    /// As [`Cron::start`].
    pub fn start_with_source(source: crate::JobsPoolSource, database: Arc<Database>, waits: CronWaits) -> Result<Arc<Cron>, DbError> {
        let handle = tokio::runtime::Handle::try_current().map_err(|error| DbError {
            code: "server_error",
            message: format!("the scheduler needs a tokio runtime: {error}"),
            field: None,
            reason: None,
        })?;
        let swaps = source().swapped();
        let (runs, asked) = mpsc::channel(RUNS_QUEUED);
        let inner = Arc::new(Inner {
            clock: database.clock(),
            waits,
            runs,
            source,
            replaced: watch::Sender::new(0),
            synced_pool: Mutex::new(None),
            database,
            state: watch::Sender::new(0),
            planned: Mutex::new(Vec::new()),
            synced: AtomicU64::new(u64::MAX),
            firing: AtomicUsize::new(0),
            failures: AtomicU64::new(0),
            read_only_waits: AtomicU64::new(0),
            ids: Mutex::new(UlidMaker::default()),
            trace: crate::TraceContext::capture(),
        });
        inner.sync()?;
        // The path form: `tracing::Instrument` is implemented for every type, so with it in scope (an import added later)
        // `inner.trace.instrument(..)` would be its by-value method, not the method of `TraceContext`.
        let task = ferrobase_log::spawn_on(&handle, crate::TraceContext::instrument(&inner.trace, run_loop(inner.clone(), swaps, asked)))
            .abort_handle();
        Ok(Arc::new(Cron { inner, task }))
    }

    /// The source gives another pool now: the task syncs the table with its schedules and follows its swaps. It only
    /// sends on a channel.
    pub fn pool_replaced(&self) {
        self.inner.replaced.send_modify(|count| *count += 1);
    }

    /// The name and the `next_at` of each schedule, for tests. Two packages can have a schedule of one name: it is then
    /// two entries.
    #[cfg(feature = "test-support")]
    pub fn planned_for_tests(&self) -> impl Future<Output = Vec<(String, i64)>> + Send + 'static {
        let inner = self.inner.clone();
        async move {
            let planned = inner.planned.lock().unwrap_or_else(PoisonError::into_inner);
            planned.iter().map(|(_, name, at)| (name.clone(), *at)).collect()
        }
    }

    /// Resolves when at least `count` writes of the scheduler failed (a fire or a sync).
    #[cfg(feature = "test-support")]
    pub fn failed_for_tests(&self, count: u64) -> impl Future<Output = ()> + Send + 'static {
        let inner = self.inner.clone();
        async move {
            let mut state = inner.state.subscribe();
            loop {
                state.borrow_and_update();
                if inner.failures.load(Ordering::SeqCst) >= count || state.changed().await.is_err() {
                    return;
                }
            }
        }
    }

    /// Resolves when the scheduler waited at least `count` times for the end of the read-only mode.
    #[cfg(feature = "test-support")]
    pub fn read_only_waits_for_tests(&self, count: u64) -> impl Future<Output = ()> + Send + 'static {
        let inner = self.inner.clone();
        async move {
            let mut state = inner.state.subscribe();
            loop {
                state.borrow_and_update();
                if inner.read_only_waits.load(Ordering::SeqCst) >= count || state.changed().await.is_err() {
                    return;
                }
            }
        }
    }

    /// The writes of the scheduler that failed so far.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn failures_for_tests(&self) -> u64 {
        self.inner.failures.load(Ordering::SeqCst)
    }

    /// Resolves after the scheduler handled each schedule due at the clock's time: no schedule has `next_at` at or
    /// before the time now, no fire is in flight, and the table holds the schedules of the current generation. It
    /// checks again after each pass of the scheduler.
    pub fn idle(&self) -> impl Future<Output = ()> + Send + 'static {
        let inner = self.inner.clone();
        async move {
            let mut state = inner.state.subscribe();
            loop {
                state.borrow_and_update();
                if inner.quiet() {
                    return;
                }
                if state.changed().await.is_err() {
                    return;
                }
            }
        }
    }
}

impl Drop for Cron {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Inner {
    fn bump(&self) {
        self.state.send_modify(|value| *value += 1);
    }

    /// The pool of the source now.
    fn pool(&self) -> Arc<Pool> {
        (self.source)()
    }

    /// The time by which a schedule is due: the time of the clock, or, when the scheduler is held, the time that the
    /// last move of the clock reached. The plan, the fire and `idle` read the same one.
    fn now(&self) -> i64 {
        match &self.waits {
            CronWaits::Real => self.clock.now_ms(),
            CronWaits::Held(clock) => clock.advanced_to(),
        }
    }

    /// Resolves when a schedule of `at` is due.
    async fn sleep_until(&self, at: i64) {
        match &self.waits {
            CronWaits::Real => self.clock.sleep_until(at).await,
            CronWaits::Held(clock) => clock.sleep_until_advance(at).await,
        }
    }

    /// The fire of [`Cron::run_now`].
    async fn run(self: &Arc<Self>, package: String, name: String) -> Result<(), CronRefusal> {
        let registrations = self.pool().registrations();
        if PackageName::parse(&package).ok().and_then(|owner| registrations.cron_of(&owner, &name)).is_none() {
            return Err(CronRefusal::UnknownSchedule);
        }
        let at = self.clock.now_ms();
        let origin = self.origin(at);
        let database = self.database.clone();
        match blocking(move || database.cron_run(&package, &name, at, &origin)).await {
            Ok(Some(true)) => Ok(()),
            Ok(Some(false)) => Err(CronRefusal::AlreadyQueued),
            Ok(None) => Err(CronRefusal::UnknownSchedule),
            Err(error) => Err(CronRefusal::Failed(error)),
        }
    }

    fn quiet(&self) -> bool {
        let now = self.now();
        let pool = self.pool();
        self.firing.load(Ordering::SeqCst) == 0
            && self.synced.load(Ordering::SeqCst) == pool.generation().0
            && *self.synced_pool.lock().unwrap_or_else(PoisonError::into_inner) == Some(pool.key())
            && self.planned.lock().unwrap_or_else(PoisonError::into_inner).iter().all(|(_, _, at)| *at > now)
    }

    fn set_planned(&self, rows: &[CronRow]) {
        *self.planned.lock().unwrap_or_else(PoisonError::into_inner) =
            rows.iter().map(|row| (row.package.clone(), row.name.clone(), row.next_at)).collect();
    }

    /// Makes the table equal to the schedules of the current generation, for each installed package: a package with no
    /// schedule gets an empty list, which deletes its old rows. The generation number is read before the table: a swap in
    /// between leaves a number that is old, so the next sync (the swap woke the task) is not skipped.
    fn sync(&self) -> Result<(), DbError> {
        let pool = self.pool();
        let generation = pool.generation().0;
        let (registrations, access) = pool.schedules_snapshot();
        let key = pool.key();
        drop(pool);
        let now = self.now();
        let mut rows = Vec::new();
        for package in access.installed() {
            let schedules = registrations
                .cron
                .iter()
                .filter(|((owner, _), _)| owner == package)
                .map(|(_, entry)| {
                    let first = first_run(&entry.spec, now);
                    if first == NEVER {
                        tracing::warn!(package = package.as_str(), schedule = %entry.name, spec = %entry.spec_text, "cron_never_matches: the schedule has no run in the next 5 years");
                    }
                    let row = CronRow {
                        package: package.as_str().to_string(),
                        name: entry.name.clone(),
                        spec: entry.spec_text.clone(),
                        job: entry.job.clone(),
                        payload: entry.payload.clone(),
                        next_at: first,
                    };
                    (row, first)
                })
                .collect();
            rows.extend(self.database.cron_sync(package.as_str(), schedules)?);
        }
        self.set_planned(&rows);
        self.synced.store(generation, Ordering::SeqCst);
        *self.synced_pool.lock().unwrap_or_else(PoisonError::into_inner) = Some(key);
        self.bump();
        Ok(())
    }

    fn origin(&self, now: i64) -> Origin {
        let mut ids = self.ids.lock().unwrap_or_else(PoisonError::into_inner);
        let request_id = ids.next(u64::try_from(now).unwrap_or(0), |bytes| {
            // An id that is not random only repeats a request id of the log: no row depends on it.
            if let Err(error) = getrandom::fill(bytes) {
                tracing::debug!(%error, "no random bytes for the request id of a scheduled run");
            }
        });
        // A scheduled run acts for no user: its writes are `job` in the audit log.
        Origin { kind: ferrobase_data::ActorKind::Job, ..Origin::new(request_id, None) }
    }

    /// Fires each schedule that is due. Gives true when a write failed.
    async fn fire_due(self: &Arc<Self>) -> bool {
        let now = self.now();
        let registrations = self.pool().registrations();
        let due: Vec<(String, String, i64)> =
            self.planned.lock().unwrap_or_else(PoisonError::into_inner).iter().filter(|(_, _, at)| *at <= now).cloned().collect();
        let mut failed = false;
        for (package, name, due_at) in due {
            // A schedule that the current table does not have is deleted by the sync that the swap wakes. A schedule is
            // found in its own package: two packages can have one name.
            let Some(entry) = PackageName::parse(&package).ok().and_then(|owner| registrations.cron_of(&owner, &name)) else { continue };
            let next = next_run(&entry.spec, due_at, now);
            self.firing.fetch_add(1, Ordering::SeqCst);
            let origin = self.origin(now);
            let answer = blocking({
                let database = self.database.clone();
                let (package, name) = (package.clone(), name.clone());
                move || database.cron_fire(&package, &name, due_at, next, &origin)
            })
            .await;
            match answer {
                Ok(true) => self.plan(&package, &name, next),
                // A swap changed the row between the plan and the fire: read the rows again.
                Ok(false) => failed |= self.reread().await,
                // The mode came on after the check at the top of the loop: no failure; the next pass waits for its end.
                Err(error) if error.code == "read_only" => {
                    failed = true;
                    tracing::debug!(schedule = %name, "cron_read_only: the app became read-only before the fire; the fire waits for the end of the mode");
                }
                Err(error) => {
                    failed = true;
                    self.failures.fetch_add(1, Ordering::SeqCst);
                    if error.code == "server_busy" {
                        tracing::debug!("cron_stopped: the writer has stopped; the scheduler waits for its own stop");
                    } else {
                        tracing::error!(schedule = %name, error = %error.message, "cron_fire_failed: a scheduled run could not be enqueued; the scheduler waits");
                    }
                }
            }
            self.firing.fetch_sub(1, Ordering::SeqCst);
        }
        failed
    }

    fn plan(&self, package: &str, name: &str, next: i64) {
        let mut planned = self.planned.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = planned.iter_mut().find(|(owner, of, _)| owner == package && of == name) {
            entry.2 = next;
        }
    }

    /// Reads the rows of the table again, for each installed package. Gives true when the read failed.
    async fn reread(self: &Arc<Self>) -> bool {
        let (_, access) = self.pool().schedules_snapshot();
        let rows = blocking({
            let database = self.database.clone();
            move || {
                let mut rows = Vec::new();
                for package in access.installed() {
                    rows.extend(database.cron_rows(package.as_str())?);
                }
                Ok(rows)
            }
        })
        .await;
        match rows {
            Ok(rows) => {
                self.set_planned(&rows);
                false
            }
            Err(error) => {
                self.failures.fetch_add(1, Ordering::SeqCst);
                tracing::error!(error = %error.message, "cron_read_failed: the schedules could not be read; the scheduler waits");
                true
            }
        }
    }

    fn earliest(&self) -> Option<i64> {
        self.planned.lock().unwrap_or_else(PoisonError::into_inner).iter().map(|(_, _, at)| *at).filter(|at| *at != NEVER).min()
    }
}

/// The first run of a schedule that is new or changed: the first match after `now`.
fn first_run(spec: &CronSpec, now: i64) -> i64 {
    spec.next_after(now).unwrap_or(NEVER)
}

/// The run after the one that was due at `due`: the next match; when that is not after `now` (the server was stopped or
/// slow), the next match after `now`, so that one catch-up run is enough.
fn next_run(spec: &CronSpec, due: i64, now: i64) -> i64 {
    match spec.next_after(due) {
        Some(next) if next > now => next,
        _ => spec.next_after(now).unwrap_or(NEVER),
    }
}

/// Runs `work` on tokio's blocking pool, in the context of its caller. A panic of the work is an error.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, DbError> + Send + 'static) -> Result<T, DbError> {
    let context = crate::TraceContext::capture();
    match ferrobase_log::spawn_blocking(move || context.run(work)).await {
        Ok(result) => result,
        Err(error) => Err(DbError {
            code: "server_error",
            message: format!("a database call of the scheduler failed: {error}"),
            field: None,
            reason: None,
        }),
    }
}

/// The loop of the task.
async fn run_loop(inner: Arc<Inner>, mut swaps: watch::Receiver<u64>, mut runs: mpsc::Receiver<RunNow>) {
    let mut failed = false;
    // The call of `run_now` that ended the last wait.
    let mut asked: Option<RunNow> = None;
    // True from a swap until a sync of the table succeeds. A swap that happens while a pass runs is seen by the check at
    // the top (`has_changed`); one that ends a wait is seen by the arm of `changed`.
    let mut needs_sync = false;
    let mut replaced = inner.replaced.subscribe();
    let read_only = inner.database.read_only();
    loop {
        // No run starts in read-only mode (plan 9-1, ruling 14): the pass waits until the mode ends, and then fires each
        // schedule that came due meanwhile, as after a stop.
        if read_only.is_held() {
            inner.read_only_waits.fetch_add(1, Ordering::SeqCst);
            inner.bump();
            read_only.off().await;
        }
        if replaced.has_changed().unwrap_or(false) {
            replaced.borrow_and_update();
            swaps = inner.pool().swapped();
            needs_sync = true;
        }
        if swaps.has_changed().unwrap_or(false) {
            swaps.borrow_and_update();
            needs_sync = true;
        }
        if needs_sync {
            let synced = blocking({
                let inner = inner.clone();
                move || inner.sync()
            })
            .await;
            match synced {
                Ok(()) => needs_sync = false,
                Err(error) => {
                    tracing::error!(error = %error.message, "cron_sync_failed: the schedules of the new generation could not be stored; the scheduler waits");
                    failed = true;
                    inner.failures.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
        failed |= inner.fire_due().await;
        if let Some(RunNow { package, name, reply }) = asked.take() {
            // A caller that went away gets no answer; the run is enqueued anyway.
            let _ = reply.send(inner.run(package, name).await);
        }
        let retry = failed || needs_sync;
        failed = false;
        // The target of the wait is read before the pass is announced: a test that sees a failure and then moves the clock
        // moves it past this target, never before it is read.
        // A retry is not a fire of a schedule: it waits by real time also for a held scheduler, so that the scheduler
        // becomes quiet without a move of the clock.
        let at = if retry {
            Some(inner.clock.now_ms().saturating_add(i64::try_from(RETRY_AFTER.as_millis()).unwrap_or(i64::MAX)))
        } else {
            inner.earliest()
        };
        inner.bump();
        let wait = async {
            match at {
                Some(at) if retry => inner.clock.sleep_until(at).await,
                Some(at) => inner.sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            changed = swaps.changed() => {
                if changed.is_err() {
                    // The pool is gone. When the source gives another pool, the task follows it; else no schedule can run.
                    let pool = inner.pool();
                    let fresh = pool.swapped();
                    if fresh.has_changed().is_err() {
                        return;
                    }
                    swaps = fresh;
                }
                needs_sync = true;
            }
            _ = replaced.changed() => {
                swaps = inner.pool().swapped();
                needs_sync = true;
            }
            // `inner` holds a sender, so the channel does not close.
            Some(run) = runs.recv() => asked = Some(run),
            () = wait => {}
        }
    }
}
