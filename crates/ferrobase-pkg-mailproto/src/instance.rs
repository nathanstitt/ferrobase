//! The state of one start of the package (spec 7.4): the context, the settings, the DNS resolver, the extraction queue
//! and the tasks of the instance. No `static` holds a state: each start (each org of a shard) has its own instance.
//!
//! The tasks of this part: the follower and the two tasks of the follow ([`crate::follower`]: the start reconcile, the
//! start passes when they are due, then the thread summaries and the reconciler from the changes), the hourly
//! reconcile, the after-commit runner and the drain of the push batch ([`crate::after_commit`], [`crate::push_batch`]).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ferrobase_packages::package_handles::ChangeBatch;
use ferrobase_packages::rust_package::{PackageContext, PackageError};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;

use crate::after_commit::{AfterCommitHook, AfterCommitRunner, check_hooks};
use crate::dns::{Dns, dns_of};
use crate::dnsbl::{Dnsbl, DnsblLookup, DnsblResult};
use crate::extract::job::ExtractCounts;
use crate::follower::{EVENTS, FollowCounts, FollowEvent, FollowTask, run_follower, run_task};
use crate::push_batch::PushBatch;
use crate::reconcile::{ReconcileGate, ReconcileReason, reconcile};
use crate::settings::MailSettings;

/// The most message ids that wait on the extraction queue. A sender that finds it full drops the id: the extraction
/// finds each message with no text at its next start (ruling 6).
pub const EXTRACT_QUEUE: usize = 1024;

/// The state of one start of the package (spec 7.4). Later parts add their fields here.
pub struct MailInstance {
    /// The context of the start.
    pub cx: Arc<PackageContext>,
    /// The settings of the start.
    pub settings: Arc<MailSettings>,
    /// The DNS resolver (spec 12.6).
    pub dns: Arc<dyn Dns>,
    /// The DNSBL client of `dnsbl.zones` on [`MailInstance::dns`] (spec 12.3).
    pub dnsbl: Dnsbl,
    /// The clients of clamd and rspamd of the filter chain (spec 14.1), made one time from the settings.
    pub(crate) external: crate::filters::External,
    /// A test seam (feature `test-support`): the bound of the DNSBL wait of the sessions, in place of
    /// [`crate::dnsbl::WAIT`].
    #[cfg(feature = "test-support")]
    dnsbl_wait: Mutex<Option<Duration>>,
    /// The number of DNSBL waits of `RCPT` that started in the SMTP sessions of this instance (feature `test-support`).
    #[cfg(feature = "test-support")]
    dnsbl_waits: watch::Sender<u64>,
    /// The ids of new messages whose attachment text is to be extracted (ruling 6). Each `store_copy` caller sends the id.
    pub extract_queue: mpsc::Sender<String>,
    /// The receiver of [`MailInstance::extract_queue`], until the extraction task takes it (Task 12).
    extract_jobs: Mutex<Option<mpsc::Receiver<String>>>,
    /// `true` stops each task of the instance.
    stop: watch::Sender<bool>,
    /// The number of starts of the follow that ended (the start reconcile and the start passes that were due, with or
    /// without an error, not stopped).
    passes: watch::Sender<u64>,
    /// The events of the follower for the tasks of the follow, in order.
    events: broadcast::Sender<FollowEvent>,
    /// Each slim batch of the follower ([`MailInstance::changes`]).
    changes: broadcast::Sender<Arc<ChangeBatch>>,
    /// What the follow did.
    follow_counts: watch::Sender<FollowCounts>,
    /// A test seam (feature `test-support`): it runs before each batch of a task of the follow.
    #[cfg(feature = "test-support")]
    batch_hook: Mutex<Option<BatchHook>>,
    /// A test seam (feature `test-support`): it runs in the follower before it sends each slim batch.
    #[cfg(feature = "test-support")]
    send_hook: Mutex<Option<SendHook>>,
    /// A test seam (feature `test-support`): the summaries of the thread task fail for each mailbox for which it gives
    /// `true` (see [`ThreadsFault`]).
    #[cfg(feature = "test-support")]
    threads_fault: Mutex<Option<ThreadsFault>>,
    /// A test seam (feature `test-support`): the quota read of `RCPT` fails for each mailbox for which it gives `true`
    /// (see [`QuotaFault`]).
    #[cfg(feature = "test-support")]
    quota_fault: Mutex<Option<QuotaFault>>,
    /// A test seam (feature `test-support`): the delivery write fails for each mailbox for which it gives `true` (see
    /// [`StoreFault`]).
    #[cfg(feature = "test-support")]
    store_fault: Mutex<Option<StoreFault>>,
    /// A test seam (feature `test-support`): it changes the result of the filter chain of a delivery (see
    /// [`FilterOverride`]).
    #[cfg(feature = "test-support")]
    filter_override: Mutex<Option<FilterOverride>>,
    /// What the extraction task did (Task 12).
    extract_counts: watch::Sender<ExtractCounts>,
    /// The number of runs of the hourly task that ended: the extraction task tries again after a busy part at each.
    hourly_runs: watch::Sender<u64>,
    /// The run state of the reconciler: one run at a time (security T9).
    pub(crate) reconcile: ReconcileGate,
    /// Wakes the hourly task, which then reads the database clock at once (a test moves the test clock, then wakes it).
    hourly_wake: tokio::sync::Notify,
    /// The gate of the HTML cache build of each message that a read builds now: one build at a time for each message
    /// (spec 10.5; security T10). An entry goes when its last holder ends.
    html_gates: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// What the routes did with the files service (feature `test-support`).
    #[cfg(feature = "test-support")]
    http_probe: Arc<crate::http::HttpProbe>,
    /// The most bytes of one write of the replies of an SMTP session of this instance (feature `test-support`).
    #[cfg(feature = "test-support")]
    smtp_write_peak: std::sync::atomic::AtomicUsize,
    /// The end reason of each SMTP session of this instance that ended, in order (feature `test-support`).
    #[cfg(feature = "test-support")]
    smtp_ends: watch::Sender<Vec<&'static str>>,
    /// The envelope of each SMTP transaction of this instance whose data ended, in order (feature `test-support`).
    #[cfg(feature = "test-support")]
    smtp_envelopes: watch::Sender<Vec<crate::smtp::Envelope>>,
    /// The places of the ends of data whose bytes are in memory (ruling 7, `MAX_PARALLEL_DATA`).
    pub(crate) data_places: Arc<tokio::sync::Semaphore>,
    /// The places of the imports whose bytes are in memory (lane mail-gaps, ruling 12,
    /// [`crate::http::import::IMPORT_CONCURRENCY`]).
    pub(crate) imports: Arc<tokio::sync::Semaphore>,
    /// The number of ends of data that wait for a place (feature `test-support`).
    #[cfg(feature = "test-support")]
    data_waiting: watch::Sender<usize>,
    /// A test seam (feature `test-support`): an end of data that holds a place waits until this watch is true.
    #[cfg(feature = "test-support")]
    data_gate: Mutex<Option<watch::Receiver<bool>>>,
    /// The number of ends of data that hold a place and wait at the test gate (feature `test-support`).
    #[cfg(feature = "test-support")]
    data_gated: watch::Sender<usize>,
    /// A test seam (feature `test-support`): the bound of the wait for a place, in place of
    /// [`crate::smtp::session::DATA_PLACE_WAIT`].
    #[cfg(feature = "test-support")]
    data_place_wait: Mutex<Option<Duration>>,
    /// The bytes of all the spool files of the sessions (`spoolBudget`; A-I1 of the final review).
    pub spool_budget: Arc<crate::smtp::session::SpoolBudget>,
    /// A test seam (feature `test-support`): the free bytes of the disk of the files root, in place of `statvfs`.
    #[cfg(feature = "test-support")]
    free_space: Mutex<Option<u64>>,
    /// A test seam (feature `test-support`): the grace of the listeners at the stop, in place of `DEFAULT_GRACE`.
    #[cfg(feature = "test-support")]
    stop_grace: Mutex<Option<std::time::Duration>>,
    /// The time (package clock, ms) of the last `mail_dnsbl_refused` line of each zone ([`MailInstance::note_refusal`]).
    dnsbl_refusals: Mutex<BTreeMap<String, i64>>,
    /// The path of each spool file that a session of this instance made, in order (feature `test-support`).
    #[cfg(feature = "test-support")]
    spool_paths: watch::Sender<Vec<std::path::PathBuf>>,
    /// The spool bytes of each message whose spool a session of this instance read, in order (feature `test-support`).
    #[cfg(feature = "test-support")]
    smtp_messages: watch::Sender<Vec<Vec<u8>>>,
    /// The number of filter steps after the built-in filter that the filter chain of this instance started (feature
    /// `test-support`; [`crate::filters::run_chain`]).
    #[cfg(feature = "test-support")]
    filter_steps: watch::Sender<u64>,
    /// The work of later parts after the commit of a copy (ruling 24; empty in this part, mail-8 adds the iTIP hook).
    pub after_commit_hooks: Vec<Arc<dyn AfterCommitHook>>,
    /// The runner of the rows of `_mailproto_after_commit` (ruling 24).
    pub after_commit: AfterCommitRunner,
    /// The new-mail entries of each user (ruling 23).
    pub push_batch: PushBatch,
}

/// The count of one end of data that waits for a place (feature `test-support`): its drop ends the count, also when the
/// wait is cancelled.
struct DataWait<'a> {
    #[cfg(feature = "test-support")]
    inst: &'a MailInstance,
    #[cfg(not(feature = "test-support"))]
    _inst: std::marker::PhantomData<&'a MailInstance>,
}

impl<'a> DataWait<'a> {
    fn new(inst: &'a MailInstance) -> DataWait<'a> {
        #[cfg(feature = "test-support")]
        {
            inst.data_waiting.send_modify(|waiting| *waiting = waiting.saturating_add(1));
            DataWait { inst }
        }
        #[cfg(not(feature = "test-support"))]
        {
            let _ = inst;
            DataWait { _inst: std::marker::PhantomData }
        }
    }
}

impl Drop for DataWait<'_> {
    fn drop(&mut self) {
        #[cfg(feature = "test-support")]
        self.inst.data_waiting.send_modify(|waiting| *waiting = waiting.saturating_sub(1));
    }
}

/// The test seam of the batches of the follow: it gets the task and the batch.
#[cfg(feature = "test-support")]
pub type BatchHook = Arc<dyn Fn(FollowTask, &ChangeBatch) + Send + Sync>;

/// The test seam of the follower: it gets each slim batch before the follower sends it to the tasks and to
/// [`MailInstance::changes`]. A hook that waits holds the follower, and so each later batch.
#[cfg(feature = "test-support")]
pub type SendHook = Arc<dyn Fn(&ChangeBatch) + Send + Sync>;

/// The test seam of the thread task: it gets the id of a mailbox, and `true` makes the summaries of that mailbox fail, in
/// a full pass and in a batch with a changed state row of the mailbox.
/// It writes nothing, so it does not change the horizon of the database.
#[cfg(feature = "test-support")]
pub type ThreadsFault = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// The test seam of the quota step of `RCPT`: it gets the id of a mailbox, and `true` makes the quota read of that
/// mailbox fail as `Busy`, the error of a read that a stop round stopped. The database has no fault for one row only.
#[cfg(feature = "test-support")]
pub type QuotaFault = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// The test seam of the delivery write (plan mail-3, Task 11, D4): it gets the id of a mailbox, and `true` adds to the
/// copy of that mailbox one private statement that the database refuses (a NULL key), so the one transaction of the
/// delivery fails with `StoreError::Data(Storage)` at that copy and rolls back each copy.
#[cfg(feature = "test-support")]
pub type StoreFault = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// The test seam of the filter chain of a delivery (plan mail-3, Task 11, D5): it gets the result of the chain and gives
/// the result that the delivery uses.
#[cfg(feature = "test-support")]
pub type FilterOverride = Arc<dyn Fn(crate::filters::FilterResult) -> crate::filters::FilterResult + Send + Sync>;

/// The statement of [`StoreFault`]: the key of `_mailproto_after_commit` is `NOT NULL`, so the insert always fails.
#[cfg(feature = "test-support")]
const STORE_FAULT_SQL: &str = "INSERT INTO \"_mailproto_after_commit\" (\"id\", \"kind\", \"message\", \"mailbox\", \"user\", \"created_at\", \"attempts\", \
     \"next_at\") VALUES (NULL, 'fault', '', '', '', 0, 0, 0)";

/// The gate of the HTML cache build of one message ([`MailInstance::html_gate`]). Its drop removes the entry of the map
/// when no other read holds the gate.
pub(crate) struct HtmlGate<'a> {
    inst: &'a MailInstance,
    message: String,
    /// The lock: one build at a time for the message.
    pub(crate) gate: Arc<tokio::sync::Mutex<()>>,
}

impl Drop for HtmlGate<'_> {
    fn drop(&mut self) {
        let mut gates = self.inst.html_gates.lock().unwrap_or_else(PoisonError::into_inner);
        // The map and this handle hold it: no other read waits. A clone is made only under this lock.
        if Arc::strong_count(&self.gate) <= 2 {
            gates.remove(&self.message);
        }
    }
}

/// The time between two hourly runs of the reconciler, on the database clock (ruling 29).
const HOUR_MS: i64 = 3_600_000;

/// The most time between two reads of the database clock by the hourly task: a clock that jumped (a host that slept) is
/// seen after this time at most. A test that moves the test clock wakes the task instead (`wake_hourly`), so this time
/// is longer than the hang guard of the tests, and a test that the wake does not reach fails.
const CLOCK_CHECK: Duration = Duration::from_secs(300);

/// The free bytes of the disk that holds `dir` for a user that is not root: the available blocks times the fragment
/// size of `statvfs`.
#[cfg(unix)]
fn free_bytes(dir: &std::path::Path) -> std::io::Result<u64> {
    let facts = nix::sys::statvfs::statvfs(dir).map_err(std::io::Error::from)?;
    Ok(to_u64(facts.blocks_available()).saturating_mul(to_u64(facts.fragment_size())))
}

/// No `statvfs` off Unix: the check passes.
#[cfg(not(unix))]
fn free_bytes(_dir: &std::path::Path) -> std::io::Result<u64> {
    Ok(u64::MAX)
}

/// `value` as a `u64`, `u64::MAX` when it does not fit. The `statvfs` counts are `u64` on Linux and narrower on macOS.
#[cfg(unix)]
fn to_u64<T: TryInto<u64>>(value: T) -> u64 {
    value.try_into().unwrap_or(u64::MAX)
}

impl std::fmt::Debug for MailInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MailInstance").finish_non_exhaustive()
    }
}

impl MailInstance {
    /// A new instance of `cx` with `settings` and `dns`.
    #[must_use]
    pub fn new(cx: Arc<PackageContext>, settings: MailSettings, dns: Arc<dyn Dns>) -> Arc<MailInstance> {
        MailInstance::build(cx, settings, dns, Vec::new())
    }

    /// As [`MailInstance::new`], with the after-commit hooks `hooks`.
    ///
    /// # Errors
    /// `mail_hook_invalid` for a hook whose kind is not valid ([`crate::after_commit::check_hooks`]).
    pub fn with_hooks(
        cx: Arc<PackageContext>,
        settings: MailSettings,
        dns: Arc<dyn Dns>,
        hooks: Vec<Arc<dyn AfterCommitHook>>,
    ) -> Result<Arc<MailInstance>, PackageError> {
        check_hooks(&hooks)?;
        Ok(MailInstance::build(cx, settings, dns, hooks))
    }

    fn build(
        cx: Arc<PackageContext>,
        settings: MailSettings,
        dns: Arc<dyn Dns>,
        hooks: Vec<Arc<dyn AfterCommitHook>>,
    ) -> Arc<MailInstance> {
        let (extract_queue, extract_jobs) = mpsc::channel(EXTRACT_QUEUE);
        let (stop, _) = watch::channel(false);
        let (passes, _) = watch::channel(0);
        let dnsbl = Dnsbl::new(Arc::clone(&dns), settings.dnsbl_zones.clone());
        let external = crate::filters::External::new(&settings);
        let spool_budget = crate::smtp::session::SpoolBudget::new(settings.spool_budget);
        Arc::new(MailInstance {
            cx,
            settings: Arc::new(settings),
            dns,
            dnsbl,
            external,
            #[cfg(feature = "test-support")]
            dnsbl_wait: Mutex::default(),
            #[cfg(feature = "test-support")]
            dnsbl_waits: watch::Sender::new(0),
            extract_queue,
            extract_jobs: Mutex::new(Some(extract_jobs)),
            stop,
            passes,
            events: broadcast::Sender::new(EVENTS),
            changes: broadcast::Sender::new(EVENTS),
            follow_counts: watch::Sender::new(FollowCounts::default()),
            #[cfg(feature = "test-support")]
            batch_hook: Mutex::default(),
            #[cfg(feature = "test-support")]
            send_hook: Mutex::default(),
            #[cfg(feature = "test-support")]
            threads_fault: Mutex::default(),
            #[cfg(feature = "test-support")]
            quota_fault: Mutex::default(),
            #[cfg(feature = "test-support")]
            store_fault: Mutex::default(),
            #[cfg(feature = "test-support")]
            filter_override: Mutex::default(),
            extract_counts: watch::Sender::new(ExtractCounts::default()),
            hourly_runs: watch::Sender::new(0),
            reconcile: ReconcileGate::default(),
            hourly_wake: tokio::sync::Notify::new(),
            html_gates: Mutex::default(),
            #[cfg(feature = "test-support")]
            http_probe: Arc::default(),
            #[cfg(feature = "test-support")]
            smtp_write_peak: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "test-support")]
            smtp_ends: watch::Sender::new(Vec::new()),
            #[cfg(feature = "test-support")]
            smtp_envelopes: watch::Sender::new(Vec::new()),
            data_places: Arc::new(tokio::sync::Semaphore::new(crate::smtp::session::MAX_PARALLEL_DATA)),
            imports: Arc::new(tokio::sync::Semaphore::new(crate::http::import::IMPORT_CONCURRENCY)),
            #[cfg(feature = "test-support")]
            data_waiting: watch::Sender::new(0),
            #[cfg(feature = "test-support")]
            data_gate: Mutex::default(),
            #[cfg(feature = "test-support")]
            data_gated: watch::Sender::new(0),
            #[cfg(feature = "test-support")]
            data_place_wait: Mutex::default(),
            spool_budget,
            #[cfg(feature = "test-support")]
            free_space: Mutex::default(),
            #[cfg(feature = "test-support")]
            stop_grace: Mutex::default(),
            dnsbl_refusals: Mutex::default(),
            #[cfg(feature = "test-support")]
            spool_paths: watch::Sender::new(Vec::new()),
            #[cfg(feature = "test-support")]
            smtp_messages: watch::Sender::new(Vec::new()),
            #[cfg(feature = "test-support")]
            filter_steps: watch::Sender::new(0),
            after_commit_hooks: hooks,
            after_commit: AfterCommitRunner::default(),
            push_batch: PushBatch::default(),
        })
    }

    /// Takes each place of the imports (feature `test-support`): an import gets 503 `server_busy` until the permits go.
    ///
    /// # Panics
    /// When a place is not free: this is a test helper.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn hold_imports_for_tests(&self) -> Vec<tokio::sync::OwnedSemaphorePermit> {
        (0..crate::http::import::IMPORT_CONCURRENCY)
            .map(|_| Arc::clone(&self.imports).try_acquire_owned().expect("a free place of an import"))
            .collect()
    }

    /// Tells the probe that the filter chain starts a step after the built-in filter (feature `test-support`; else
    /// nothing).
    pub(crate) fn note_filter_step(&self) {
        #[cfg(feature = "test-support")]
        self.filter_steps.send_modify(|steps| *steps = steps.saturating_add(1));
    }

    /// The number of filter steps after the built-in filter (ClamAV, rspamd, the registry) that the filter chain of this
    /// instance started (feature `test-support`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn filter_steps(&self) -> watch::Receiver<u64> {
        self.filter_steps.subscribe()
    }

    /// One of the places of the ends of data (ruling 7): at once when one is free, else after a wait. `None` only when
    /// the semaphore is closed, which no code does.
    pub(crate) async fn data_place(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        if let Ok(place) = Arc::clone(&self.data_places).try_acquire_owned() {
            return Some(place);
        }
        let _wait = DataWait::new(self);
        Arc::clone(&self.data_places).acquire_owned().await.ok()
    }

    /// The number of ends of data that wait for a place (feature `test-support`): a test waits on it.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn data_places_waiting(&self) -> watch::Receiver<usize> {
        self.data_waiting.subscribe()
    }

    /// Sets the test seam of the ends of data (feature `test-support`): an end of data that holds a place waits until
    /// `gate` is true.
    #[cfg(feature = "test-support")]
    pub fn set_data_gate(&self, gate: watch::Receiver<bool>) {
        *self.data_gate.lock().unwrap_or_else(PoisonError::into_inner) = Some(gate);
    }

    /// Waits at the test seam of the ends of data (feature `test-support`; else nothing). A closed watch opens it.
    pub(crate) async fn data_gate(&self) {
        #[cfg(feature = "test-support")]
        {
            // The clone is taken under the lock, and the wait is after it: no lock is held across the wait.
            let gate = self.data_gate.lock().unwrap_or_else(PoisonError::into_inner).clone();
            if let Some(mut gate) = gate {
                self.data_gated.send_modify(|gated| *gated = gated.saturating_add(1));
                let _ = gate.wait_for(|open| *open).await;
                self.data_gated.send_modify(|gated| *gated = gated.saturating_sub(1));
            }
        }
    }

    /// The number of ends of data that hold a place and wait at the test gate (feature `test-support`): a test waits on
    /// it.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn data_places_held(&self) -> watch::Receiver<usize> {
        self.data_gated.subscribe()
    }

    /// Sets the test seam of the wait for a place (feature `test-support`): the ends of data after this call wait at most
    /// `wait`.
    #[cfg(feature = "test-support")]
    pub fn set_data_place_wait(&self, wait: Duration) {
        *self.data_place_wait.lock().unwrap_or_else(PoisonError::into_inner) = Some(wait);
    }

    /// The bound of the wait for a place: [`crate::smtp::session::DATA_PLACE_WAIT`], or the value of the test seam
    /// (feature `test-support`).
    pub(crate) fn data_place_wait(&self) -> Duration {
        #[cfg(feature = "test-support")]
        if let Some(wait) = *self.data_place_wait.lock().unwrap_or_else(PoisonError::into_inner) {
            return wait;
        }
        crate::smtp::session::DATA_PLACE_WAIT
    }

    /// Sets the test seam of the free space (feature `test-support`): the checks after this call read `free` bytes, and
    /// `None` reads the disk again.
    #[cfg(feature = "test-support")]
    pub fn set_free_space(&self, free: Option<u64>) {
        *self.free_space.lock().unwrap_or_else(PoisonError::into_inner) = free;
    }

    /// Sets the grace of the listeners at the stop of the package (feature `test-support`); `None` is `DEFAULT_GRACE`.
    #[cfg(feature = "test-support")]
    pub fn set_stop_grace(&self, grace: Option<std::time::Duration>) {
        *self.stop_grace.lock().unwrap_or_else(PoisonError::into_inner) = grace;
    }

    /// The grace of the listeners at the stop of the package: `DEFAULT_GRACE` (5 s), or the value of the test seam.
    pub(crate) fn stop_grace(&self) -> std::time::Duration {
        #[cfg(feature = "test-support")]
        if let Some(grace) = *self.stop_grace.lock().unwrap_or_else(PoisonError::into_inner) {
            return grace;
        }
        ferrobase_listen::DEFAULT_GRACE
    }

    /// The free bytes of the disk that holds `dir`, for a user that is not root (`statvfs`, on a blocking thread), or
    /// the value of the test seam (feature `test-support`).
    ///
    /// # Errors
    /// The `statvfs` call failed, or its task did not end.
    pub(crate) async fn free_space(&self, dir: std::path::PathBuf) -> std::io::Result<u64> {
        #[cfg(feature = "test-support")]
        if let Some(free) = *self.free_space.lock().unwrap_or_else(PoisonError::into_inner) {
            return Ok(free);
        }
        ferrobase_spawn::spawn_blocking(move || free_bytes(&dir))
            .await
            .map_err(|_| std::io::Error::other("the free-space task did not end"))?
    }

    /// Waits for `lookup` ([`DnsblLookup::finish_with`]): a zone writes at most one `mail_dnsbl_refused` line in
    /// [`crate::dnsbl::REFUSED_LOG_INTERVAL`] of the package clock.
    pub async fn dnsbl_finish(&self, lookup: DnsblLookup) -> DnsblResult {
        lookup.finish_with(|zone| self.note_refusal(zone)).await
    }

    /// True when a `mail_dnsbl_refused` line of `zone` is due: the zone had no line in the last
    /// [`crate::dnsbl::REFUSED_LOG_INTERVAL`] of the package clock. A due line sets the time of the zone to now. The map
    /// has at most one entry for each zone of `dnsbl.zones` (at most `MAX_DNSBL_ZONES`).
    fn note_refusal(&self, zone: &str) -> bool {
        let now = self.cx.clock().now_ms();
        let interval = i64::try_from(crate::dnsbl::REFUSED_LOG_INTERVAL.as_millis()).unwrap_or(i64::MAX);
        let mut last = self.dnsbl_refusals.lock().unwrap_or_else(PoisonError::into_inner);
        match last.get(zone) {
            // A clock that went back writes a line: the time of the zone is then in the future.
            Some(&at) if now >= at && now.saturating_sub(at) < interval => false,
            _ => {
                last.insert(zone.to_string(), now);
                true
            }
        }
    }

    /// Tells the probe the path of a new spool file (feature `test-support`; else nothing).
    pub(crate) fn note_spool(&self, path: &std::path::Path) {
        #[cfg(feature = "test-support")]
        self.spool_paths.send_modify(|paths| paths.push(path.to_path_buf()));
        #[cfg(not(feature = "test-support"))]
        let _ = path;
    }

    /// The path of each spool file that a session of this instance made, in order (feature `test-support`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn spool_paths(&self) -> watch::Receiver<Vec<std::path::PathBuf>> {
        self.spool_paths.subscribe()
    }

    /// Tells the probe the spool bytes of a message (feature `test-support`; else nothing).
    pub(crate) fn note_smtp_message(&self, bytes: &[u8]) {
        #[cfg(feature = "test-support")]
        self.smtp_messages.send_modify(|messages| messages.push(bytes.to_vec()));
        #[cfg(not(feature = "test-support"))]
        let _ = bytes;
    }

    /// The spool bytes of each message whose spool a session of this instance read, in order (feature `test-support`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn smtp_messages(&self) -> watch::Receiver<Vec<Vec<u8>>> {
        self.smtp_messages.subscribe()
    }

    /// Tells the probe the envelope of an SMTP transaction whose data ended (feature `test-support`; else nothing).
    pub(crate) fn note_smtp_envelope(&self, envelope: &crate::smtp::Envelope) {
        #[cfg(feature = "test-support")]
        self.smtp_envelopes.send_modify(|envelopes| envelopes.push(envelope.clone()));
        #[cfg(not(feature = "test-support"))]
        let _ = envelope;
    }

    /// The envelope of each SMTP transaction of this instance whose data ended, in order (feature `test-support`): a test
    /// waits on it.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn smtp_envelopes(&self) -> watch::Receiver<Vec<crate::smtp::Envelope>> {
        self.smtp_envelopes.subscribe()
    }

    /// Tells the probe the end reason of an SMTP session (feature `test-support`; else nothing).
    pub(crate) fn note_smtp_end(&self, reason: &'static str) {
        #[cfg(feature = "test-support")]
        self.smtp_ends.send_modify(|ends| ends.push(reason));
        #[cfg(not(feature = "test-support"))]
        let _ = reason;
    }

    /// The end reason of each SMTP session of this instance that ended, in order (feature `test-support`): a test waits on
    /// it.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn smtp_ends(&self) -> watch::Receiver<Vec<&'static str>> {
        self.smtp_ends.subscribe()
    }

    /// Tells the probe the bytes of one write of the replies of an SMTP session (feature `test-support`; else nothing).
    pub(crate) fn note_smtp_write(&self, bytes: usize) {
        #[cfg(feature = "test-support")]
        self.smtp_write_peak.fetch_max(bytes, std::sync::atomic::Ordering::Relaxed);
        #[cfg(not(feature = "test-support"))]
        let _ = bytes;
    }

    /// The most bytes of one write of the replies of an SMTP session of this instance so far (feature `test-support`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn smtp_write_peak(&self) -> usize {
        self.smtp_write_peak.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The gate of the HTML cache build of `message`. The drop of the returned handle gives it back, also when the read is
    /// dropped while it waits or builds (a client that goes away).
    pub(crate) fn html_gate(&self, message: &str) -> HtmlGate<'_> {
        let mut gates = self.html_gates.lock().unwrap_or_else(PoisonError::into_inner);
        let gate = Arc::clone(gates.entry(message.to_string()).or_default());
        HtmlGate { inst: self, message: message.to_string(), gate }
    }

    /// The number of messages with an HTML gate (feature `test-support`): 0 when no read builds.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn html_gate_count(&self) -> usize {
        self.html_gates.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    /// Tells the probe of a step of the HTML read (feature `test-support`; else nothing).
    pub(crate) fn http_step(&self, step: crate::http::HtmlStep) {
        #[cfg(feature = "test-support")]
        self.http_probe.step(step);
        #[cfg(not(feature = "test-support"))]
        let _ = step;
    }

    /// The call that the HTML build makes on its blocking thread before the parse (feature `test-support`: the
    /// [`crate::http::HtmlStep::Build`] step; else nothing).
    pub(crate) fn build_step(&self) -> impl Fn() + Send + 'static {
        #[cfg(feature = "test-support")]
        let probe = Arc::clone(&self.http_probe);
        move || {
            #[cfg(feature = "test-support")]
            probe.step(crate::http::HtmlStep::Build);
        }
    }

    /// What the routes of this instance did with the files service (feature `test-support`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn http_probe(&self) -> &Arc<crate::http::HttpProbe> {
        &self.http_probe
    }

    /// A new instance of `cx`: its settings are parsed and its DNS resolver is made.
    ///
    /// # Errors
    /// `mail_setting_invalid` for a bad setting (the message names the key); `mail_dns_failed` when the resolver cannot be
    /// made.
    pub fn of_context(cx: &Arc<PackageContext>) -> Result<Arc<MailInstance>, PackageError> {
        let settings = MailSettings::from_context(cx)?;
        let dns = dns_of(&settings)
            .map_err(|error| PackageError { code: "mail_dns_failed", message: format!("the DNS resolver cannot be made: {error:?}") })?;
        Ok(MailInstance::new(Arc::clone(cx), settings, dns))
    }

    /// The context of the start.
    #[must_use]
    pub fn context(&self) -> &Arc<PackageContext> {
        &self.cx
    }

    /// The receiver of the extraction queue; `None` after the first call.
    pub fn take_extract_jobs(&self) -> Option<mpsc::Receiver<String>> {
        self.extract_jobs.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// Puts the receiver of the extraction queue back, for the task of a later start of this instance. `None` changes
    /// nothing.
    pub(crate) fn give_back_extract_jobs(&self, jobs: Option<mpsc::Receiver<String>>) {
        if let Some(jobs) = jobs {
            *self.extract_jobs.lock().unwrap_or_else(PoisonError::into_inner) = Some(jobs);
        }
    }

    /// Starts the tasks of this part (see the module text). [`MailInstance::stop`] ends each; the caller then waits for
    /// each handle.
    pub fn start_tasks(self: &Arc<Self>) -> Vec<JoinHandle<()>> {
        self.stop.send_replace(false);
        // Each task takes its receiver before the follower starts, so it gets each event of the follower.
        let receivers = FollowTask::ALL.map(|task| (task, self.events.subscribe()));
        let hourly = Arc::clone(self).hourly(self.stop.subscribe());
        let mut tasks = vec![ferrobase_spawn::spawn(run_follower(Arc::clone(self), self.stop.subscribe())), ferrobase_spawn::spawn(hourly)];
        for (task, events) in receivers {
            tasks.push(ferrobase_spawn::spawn(run_task(Arc::clone(self), task, events, self.stop.subscribe())));
        }
        tasks.extend(self.start_after_commit());
        tasks
    }

    /// Starts the after-commit runner and the drain task of the push batch (rulings 23, 24); part of
    /// [`MailInstance::start_tasks`]. [`MailInstance::stop`] ends both. With the crash seam of the tests on
    /// ([`AfterCommitRunner::paused`]) it starts neither.
    pub fn start_after_commit(self: &Arc<Self>) -> Vec<JoinHandle<()>> {
        if self.after_commit.paused() {
            return Vec::new();
        }
        self.stop.send_replace(false);
        vec![
            AfterCommitRunner::start(self, self.stop.subscribe()),
            ferrobase_spawn::spawn(crate::push_batch::run_drain(Arc::clone(self), self.stop.subscribe())),
        ]
    }

    /// The slim batches of the follow, from the time of the call. A batch holds only the changes of the collections that
    /// a task of the follow reads (`states`, `domains`, `domain_groups`, `addresses`, `user_groups`, `group_members` and
    /// `mailboxes`). Each change has its collection, id and sequence number, and its row (`None` for a delete) holds only
    /// the fields `thread`, `mailbox` and `_version` that it has: never a body or other text. A batch with no such change is not sent,
    /// so `through` can skip numbers. A receiver that falls behind more than [`crate::follower::EVENTS`] batches gets
    /// `Lagged`, and reads its state again from the rows. After a resync of the follower (`FollowCounts::resyncs` of
    /// [`MailInstance::follow_counts`]) a batch can be missing: a receiver that keeps a state reads it again. A batch that
    /// a receiver gets here is already queued for each task of the follow.
    pub fn changes(&self) -> broadcast::Receiver<Arc<ChangeBatch>> {
        self.changes.subscribe()
    }

    /// What the follow did: the counts of each task and the resyncs of the follower.
    #[must_use]
    pub fn follow_counts(&self) -> watch::Receiver<FollowCounts> {
        self.follow_counts.subscribe()
    }

    /// Changes the counts of the follow with `change`.
    pub(crate) fn count_follow(&self, change: impl FnOnce(&mut FollowCounts)) {
        self.follow_counts.send_modify(change);
    }

    /// Counts one start of the follow that ended.
    pub(crate) fn count_pass(&self) {
        self.passes.send_modify(|passes| *passes = passes.saturating_add(1));
    }

    /// Sends `event` to the tasks of the follow, and a batch then also to [`MailInstance::changes`]. A send with no
    /// receiver is not an error: no task waits.
    pub(crate) fn send_event(&self, event: FollowEvent) {
        let batch = match &event {
            FollowEvent::Batch(batch) => Some(Arc::clone(batch)),
            FollowEvent::Begin(_) | FollowEvent::Resync => None,
        };
        // The tasks first: a receiver of `changes()` that gets the batch knows that each task has it queued.
        let _ = self.events.send(event);
        if let Some(batch) = batch {
            let _ = self.changes.send(batch);
        }
    }

    /// Sets the test seam of the batches (feature `test-support`): `hook` runs before each later batch of a task of the
    /// follow.
    #[cfg(feature = "test-support")]
    pub fn set_batch_hook(&self, hook: BatchHook) {
        *self.batch_hook.lock().unwrap_or_else(PoisonError::into_inner) = Some(hook);
    }

    /// Sets the test seam of the follower (feature `test-support`): `hook` runs before the follower sends each later slim
    /// batch.
    #[cfg(feature = "test-support")]
    pub fn set_send_hook(&self, hook: SendHook) {
        *self.send_hook.lock().unwrap_or_else(PoisonError::into_inner) = Some(hook);
    }

    /// Runs the test seam of the follower for `batch` (feature `test-support`; else nothing).
    pub(crate) fn send_hook(&self, batch: &ChangeBatch) {
        #[cfg(feature = "test-support")]
        {
            let hook = self.send_hook.lock().unwrap_or_else(PoisonError::into_inner).clone();
            if let Some(hook) = hook {
                hook(batch);
            }
        }
        #[cfg(not(feature = "test-support"))]
        let _ = batch;
    }

    /// Runs the test seam of the batches for `task` and `batch` (feature `test-support`; else nothing).
    pub(crate) fn batch_hook(&self, task: FollowTask, batch: &ChangeBatch) {
        #[cfg(feature = "test-support")]
        {
            let hook = self.batch_hook.lock().unwrap_or_else(PoisonError::into_inner).clone();
            if let Some(hook) = hook {
                hook(task, batch);
            }
        }
        #[cfg(not(feature = "test-support"))]
        let _ = (task, batch);
    }

    /// Sets the test seam of the thread task (feature `test-support`): see [`ThreadsFault`].
    #[cfg(feature = "test-support")]
    pub fn set_threads_fault(&self, fault: ThreadsFault) {
        *self.threads_fault.lock().unwrap_or_else(PoisonError::into_inner) = Some(fault);
    }

    /// Sets the test seam of the quota step of `RCPT` (feature `test-support`): see [`QuotaFault`].
    #[cfg(feature = "test-support")]
    pub fn set_quota_fault(&self, fault: QuotaFault) {
        *self.quota_fault.lock().unwrap_or_else(PoisonError::into_inner) = Some(fault);
    }

    /// Sets the test seam of the DNSBL wait (feature `test-support`): the sessions that start their lookups after this
    /// call wait at most `wait` for all the zones together.
    #[cfg(feature = "test-support")]
    pub fn set_dnsbl_wait(&self, wait: Duration) {
        *self.dnsbl_wait.lock().unwrap_or_else(PoisonError::into_inner) = Some(wait);
    }

    /// The bound of the DNSBL wait of a session: [`crate::dnsbl::WAIT`], or the value of the test seam (feature
    /// `test-support`).
    pub(crate) fn dnsbl_wait(&self) -> Duration {
        #[cfg(feature = "test-support")]
        if let Some(wait) = *self.dnsbl_wait.lock().unwrap_or_else(PoisonError::into_inner) {
            return wait;
        }
        crate::dnsbl::WAIT
    }

    /// Tells the probe that an `RCPT` starts to wait for the DNSBL lookups (feature `test-support`; else nothing).
    pub(crate) fn note_dnsbl_wait(&self) {
        #[cfg(feature = "test-support")]
        self.dnsbl_waits.send_modify(|waits| *waits = waits.saturating_add(1));
    }

    /// The number of DNSBL waits of `RCPT` that started (feature `test-support`): a test waits on it.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn dnsbl_waits(&self) -> watch::Receiver<u64> {
        self.dnsbl_waits.subscribe()
    }

    /// Whether the test seam makes the quota read of `mailbox` fail (feature `test-support`; else `false`).
    pub(crate) fn quota_fault(&self, mailbox: &str) -> bool {
        #[cfg(feature = "test-support")]
        {
            let fault = self.quota_fault.lock().unwrap_or_else(PoisonError::into_inner).clone();
            fault.is_some_and(|fault| fault(mailbox))
        }
        #[cfg(not(feature = "test-support"))]
        {
            let _ = mailbox;
            false
        }
    }

    /// Sets the test seam of the delivery write (feature `test-support`): see [`StoreFault`].
    #[cfg(feature = "test-support")]
    pub fn set_store_fault(&self, fault: StoreFault) {
        *self.store_fault.lock().unwrap_or_else(PoisonError::into_inner) = Some(fault);
    }

    /// Removes the test seam of the delivery write (feature `test-support`).
    #[cfg(feature = "test-support")]
    pub fn clear_store_fault(&self) {
        *self.store_fault.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The private statement that the test seam adds to the copy of `mailbox` (feature `test-support`); `None` with no
    /// fault, and always `None` without the feature.
    pub(crate) fn store_fault_write(&self, mailbox: &str) -> Option<crate::store::pending::PrivateWrite> {
        #[cfg(feature = "test-support")]
        {
            let fault = self.store_fault.lock().unwrap_or_else(PoisonError::into_inner).clone();
            fault
                .is_some_and(|fault| fault(mailbox))
                .then(|| crate::store::pending::PrivateWrite { sql: STORE_FAULT_SQL, values: Vec::new() })
        }
        #[cfg(not(feature = "test-support"))]
        {
            let _ = mailbox;
            None
        }
    }

    /// Sets the test seam of the filter chain of a delivery (feature `test-support`): see [`FilterOverride`].
    #[cfg(feature = "test-support")]
    pub fn set_filter_override(&self, change: FilterOverride) {
        *self.filter_override.lock().unwrap_or_else(PoisonError::into_inner) = Some(change);
    }

    /// The result of the filter chain after the test seam (feature `test-support`); without the feature, `result`.
    pub(crate) fn filter_override(&self, result: crate::filters::FilterResult) -> crate::filters::FilterResult {
        #[cfg(feature = "test-support")]
        {
            let change = self.filter_override.lock().unwrap_or_else(PoisonError::into_inner).clone();
            if let Some(change) = change {
                return change(result);
            }
        }
        result
    }

    /// Removes the test seam of the quota step (feature `test-support`).
    #[cfg(feature = "test-support")]
    pub fn clear_quota_fault(&self) {
        *self.quota_fault.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Whether the test seam makes the summaries of `mailbox` fail (feature `test-support`; else `false`).
    pub(crate) fn threads_fault(&self, mailbox: &str) -> bool {
        #[cfg(feature = "test-support")]
        {
            let fault = self.threads_fault.lock().unwrap_or_else(PoisonError::into_inner).clone();
            fault.is_some_and(|fault| fault(mailbox))
        }
        #[cfg(not(feature = "test-support"))]
        {
            let _ = mailbox;
            false
        }
    }

    /// The run state of the reconciler (feature `test-support`): a test sets its hook and waits on its requests.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn reconcile_gate(&self) -> &ReconcileGate {
        &self.reconcile
    }

    /// Wakes the hourly task (feature `test-support`): it reads the database clock at once, so a test that moved the test
    /// clock past the hour sees the run with no wait.
    #[cfg(feature = "test-support")]
    pub fn wake_hourly(&self) {
        self.hourly_wake.notify_one();
    }

    /// The hourly reconcile (ruling 29): a run each hour of the database clock, until the stop.
    async fn hourly(self: Arc<Self>, mut stop: watch::Receiver<bool>) {
        let clock = self.cx.clock();
        let mut due = clock.now_ms().saturating_add(HOUR_MS);
        loop {
            let left = u64::try_from(due.saturating_sub(clock.now_ms())).unwrap_or(0);
            let wait = Duration::from_millis(left).min(CLOCK_CHECK);
            tokio::select! {
                // A closed watch is a stop too: the instance that holds the sender is gone.
                _ = stop.wait_for(|stopped| *stopped) => return,
                () = tokio::time::sleep(wait) => {}
                () = self.hourly_wake.notified() => {}
            }
            if clock.now_ms() < due {
                continue;
            }
            // The task ends at the stop and does not wait for the run; the run reads the stop before each step.
            tokio::select! {
                _ = stop.wait_for(|stopped| *stopped) => return,
                answer = reconcile(&self, ReconcileReason::Hourly) => {
                    if let Err(error) = answer {
                        tracing::warn!(event = "mail_reconcile_failed", code = error.code, "the hourly reconcile failed");
                    }
                }
            }
            // The extraction task tries a busy part again at each run (a busy registry has no counter of its own).
            self.hourly_runs.send_modify(|runs| *runs = runs.wrapping_add(1));
            due = clock.now_ms().saturating_add(HOUR_MS);
        }
    }

    /// Stops each task of the instance. A task in a pass stops after its current batch.
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }

    /// True after [`MailInstance::stop`], until the next [`MailInstance::start_tasks`].
    pub(crate) fn stopped(&self) -> bool {
        *self.stop.borrow()
    }

    /// `MailInstance::stopped` for a test (feature `test-support`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn tasks_stopped(&self) -> bool {
        self.stopped()
    }

    /// The stop of the tasks of the instance: it turns true at [`MailInstance::stop`].
    pub(crate) fn stop_watch(&self) -> watch::Receiver<bool> {
        self.stop.subscribe()
    }

    /// The number of runs of the hourly task that ended (the hourly reconcile, ruling 29).
    #[must_use]
    pub fn hourly_runs(&self) -> watch::Receiver<u64> {
        self.hourly_runs.subscribe()
    }

    /// Changes the counts of the extraction task with `change`.
    pub(crate) fn count_extract(&self, change: impl FnOnce(&mut ExtractCounts)) {
        self.extract_counts.send_modify(change);
    }

    /// What the extraction task did (feature `test-support`): a test waits on it.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn extract_counts(&self) -> watch::Receiver<ExtractCounts> {
        self.extract_counts.subscribe()
    }

    /// The number of starts of the follow that ended and were not stopped (feature `test-support`): a test waits on it.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn passes(&self) -> watch::Receiver<u64> {
        self.passes.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Wake, Waker};

    use super::*;
    use crate::test_support::MailHarness;

    /// The waker of a receiver of `changes()`. The send of a batch wakes it on the thread of the send, inside the send:
    /// it then reads whether the batch is already queued for the tasks.
    struct QueuedCheck {
        events: Mutex<broadcast::Receiver<FollowEvent>>,
        queued: Mutex<Vec<bool>>,
    }

    impl Wake for QueuedCheck {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            let event = self.events.lock().unwrap_or_else(PoisonError::into_inner).try_recv();
            let queued = matches!(event, Ok(FollowEvent::Batch(batch)) if batch.through == 1);
            self.queued.lock().unwrap_or_else(PoisonError::into_inner).push(queued);
        }
    }

    /// A batch that a receiver of `changes()` gets is already queued for the tasks of the follow: a test that waits on
    /// `changes()` knows that the tasks have the batch (tests/follow.rs, `waiting_events_share_one_full_pass`).
    #[tokio::test]
    async fn a_batch_on_changes_is_already_queued_for_the_tasks() {
        let harness = MailHarness::start(&[]).await;
        let inst = MailInstance::of_context(harness.cx()).expect("an instance");
        let check = Arc::new(QueuedCheck { events: Mutex::new(inst.events.subscribe()), queued: Mutex::default() });
        let waker = Waker::from(Arc::clone(&check));
        let mut context = Context::from_waker(&waker);
        let mut changes = inst.changes();
        let mut recv = pin!(changes.recv());
        assert!(recv.as_mut().poll(&mut context).is_pending(), "no batch yet");

        inst.send_event(FollowEvent::Batch(Arc::new(ChangeBatch { through: 1, changes: Vec::new() })));
        assert_eq!(*check.queued.lock().unwrap_or_else(PoisonError::into_inner), [true], "the wake found the batch queued");
        let Poll::Ready(Ok(batch)) = recv.poll(&mut context) else { panic!("changes() has the batch") };
        assert_eq!(batch.through, 1);
    }
}
