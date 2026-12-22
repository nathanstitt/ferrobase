//! The state of one start of the package (spec 7.4): the context, the settings, the DNS resolver, the extraction queue
//! and the tasks of the instance. No `static` holds a state: each start (each org of a shard) has its own instance.
//!
//! The tasks of this part: one start pass and the hourly reconcile. The start pass runs the reconciler first (spec 11.3),
//! then gives each member of each mailbox the state rows of the mailbox and takes them from each user who is not a
//! member (spec 15.5), then computes each user's thread summaries again (spec 15.4). The follow of the changes is Task
//! 8b; until then a change of the membership reaches the rows at the next start.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ferrobase_packages::package_data::{DataError, PackageData};
use ferrobase_packages::rust_package::{PackageContext, PackageError};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::backfill::backfill_until;
use crate::dns::{Dns, dns_of};
use crate::extract::job::ExtractCounts;
use crate::ids::ClockIds;
use crate::reconcile::{ReconcileGate, ReconcileReason, reconcile};
use crate::rows::{MAILBOXES, USERS, every_row, find_all, text};
use crate::settings::MailSettings;
use crate::threads::thread_states_of_user;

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
    /// The ids of new messages whose attachment text is to be extracted (ruling 6). Each `store_copy` caller sends the id.
    pub extract_queue: mpsc::Sender<String>,
    /// The receiver of [`MailInstance::extract_queue`], until the extraction task takes it (Task 12).
    extract_jobs: Mutex<Option<mpsc::Receiver<String>>>,
    /// `true` stops each task of the instance.
    stop: watch::Sender<bool>,
    /// The number of start passes that ended (with or without an error, not stopped).
    passes: watch::Sender<u64>,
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
}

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

impl std::fmt::Debug for MailInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MailInstance").finish_non_exhaustive()
    }
}

impl MailInstance {
    /// A new instance of `cx` with `settings` and `dns`.
    #[must_use]
    pub fn new(cx: Arc<PackageContext>, settings: MailSettings, dns: Arc<dyn Dns>) -> Arc<MailInstance> {
        let (extract_queue, extract_jobs) = mpsc::channel(EXTRACT_QUEUE);
        let (stop, _) = watch::channel(false);
        let (passes, _) = watch::channel(0);
        Arc::new(MailInstance {
            cx,
            settings: Arc::new(settings),
            dns,
            extract_queue,
            extract_jobs: Mutex::new(Some(extract_jobs)),
            stop,
            passes,
            extract_counts: watch::Sender::new(ExtractCounts::default()),
            hourly_runs: watch::Sender::new(0),
            reconcile: ReconcileGate::default(),
            hourly_wake: tokio::sync::Notify::new(),
            html_gates: Mutex::default(),
            #[cfg(feature = "test-support")]
            http_probe: Arc::default(),
        })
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
        let instance = Arc::clone(self);
        let stop = self.stop.subscribe();
        let hourly = Arc::clone(self).hourly(self.stop.subscribe());
        vec![ferrobase_spawn::spawn(instance.start_pass(stop)), ferrobase_spawn::spawn(hourly)]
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

    /// The stop of the tasks of the instance: it turns true at [`MailInstance::stop`].
    pub(crate) fn stop_watch(&self) -> watch::Receiver<bool> {
        self.stop.subscribe()
    }

    /// The number of runs of the hourly task that ended (see [`MailInstance::hourly`]).
    pub(crate) fn hourly_runs(&self) -> watch::Receiver<u64> {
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

    /// The number of start passes that ended and were not stopped (feature `test-support`): a test waits on it.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn passes(&self) -> watch::Receiver<u64> {
        self.passes.subscribe()
    }

    /// Blocking. One start pass in the caller's thread (feature `test-support`): `hook` gets the number of batches that
    /// the backfill of a mailbox wrote so far before each batch, before the stop is read, so a test can stop the pass
    /// between two batches. It gives `false` when the stop ended the pass.
    ///
    /// # Errors
    /// The read errors of the mailbox and user lists and of the system handle. A failure of one mailbox or one user is
    /// logged and the pass goes on.
    #[cfg(feature = "test-support")]
    pub fn pass_with_hook(&self, hook: &mut dyn FnMut(usize)) -> Result<bool, DataError> {
        let stop = self.stop.subscribe();
        self.full_pass(&|| *stop.borrow(), hook)
    }

    /// The start reconcile, then the start pass on a blocking thread, then the wait for the stop.
    async fn start_pass(self: Arc<Self>, mut stop: watch::Receiver<bool>) {
        // The task ends at the stop and does not wait for the run; the run reads the stop before each step.
        tokio::select! {
            _ = stop.wait_for(|stopped| *stopped) => return,
            answer = reconcile(&self, ReconcileReason::Start) => {
                if let Err(error) = answer {
                    tracing::warn!(event = "mail_reconcile_failed", code = error.code, "the start reconcile failed");
                }
            }
        }
        let instance = Arc::clone(&self);
        let stopped = stop.clone();
        let pass = ferrobase_spawn::spawn_blocking(move || instance.full_pass(&|| *stopped.borrow(), &mut |_| {}));
        let ended = match pass.await {
            Ok(Ok(ended)) => ended,
            Ok(Err(error)) => {
                tracing::warn!(event = "mail_start_pass_failed", code = error.code(), "the start pass did not end");
                true
            }
            Err(_) => {
                tracing::warn!(event = "mail_start_pass_failed", code = "panic", "the start pass did not end");
                true
            }
        };
        if ended {
            self.passes.send_modify(|passes| *passes = passes.saturating_add(1));
        }
        // A closed watch is a stop too: the instance that holds the sender is gone.
        let _ = stop.wait_for(|stopped| *stopped).await;
    }

    /// Blocking. The backfill of each mailbox, then the summaries of each user; `stopped` is read between batches, after
    /// `hook` (a test seam; a no-op in production). A failure of one mailbox or one user is logged with its id, and the
    /// pass goes on with the next. It gives `false` when the stop ended it.
    fn full_pass(&self, stopped: &dyn Fn() -> bool, hook: &mut dyn FnMut(usize)) -> Result<bool, DataError> {
        // A system() handle: the pass writes only derived rows. The state rows follow the membership that the backfill
        // reads before each batch, and the summaries follow the state rows. The caller is the package itself (its own
        // start), not a user or a request, so no user rule can apply.
        let Some(data) = self.cx.system() else {
            tracing::debug!(event = "mail_start_pass_skipped", code = "no_data", "the context has no data handle");
            return Ok(true);
        };
        let ids = ClockIds::new(self.cx.clock());
        for mailbox in ids_of(&data, MAILBOXES)? {
            let run = backfill_until(&data, &ids, &mailbox, &mut |batches| {
                hook(batches);
                !stopped()
            });
            if let Err(error) = run {
                tracing::warn!(
                    event = "mail_pass_mailbox_failed",
                    code = error.code(),
                    id = mailbox.as_str(),
                    "the backfill of a mailbox failed"
                );
            }
            if stopped() {
                return Ok(false);
            }
        }
        for user in ids_of(&data, USERS)? {
            if stopped() {
                return Ok(false);
            }
            if let Err(error) = thread_states_of_user(&data, &ids, &user, stopped) {
                tracing::warn!(event = "mail_threads_failed", code = error.code(), id = user.as_str(), "the summaries of a user failed");
            }
        }
        Ok(!stopped())
    }
}

/// The id of each row of `collection`.
fn ids_of(data: &PackageData, collection: &str) -> Result<Vec<String>, DataError> {
    Ok(find_all(data, collection, every_row())?.iter().filter_map(|row| text(row, "id")).map(str::to_string).collect())
}
