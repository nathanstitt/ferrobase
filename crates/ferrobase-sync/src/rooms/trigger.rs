//! The after-append trigger (spec 2d section 15.3; plan 2d-3 Task 16; rulings 18 and 19). After an append to a document
//! whose field has a trigger (`ServerCode::yjs_triggers`), a timer of its delay on the rooms' clock starts; a later
//! append starts it again. When it ends, and at park, the Yjs writer task enqueues the job of the trigger, unless a job
//! of the document waits or runs; then the end of that job ([`Rooms::trigger_ran`]) enqueues the next one. The job marks
//! the document (`notified_seq`), so a document above its mark is enqueued again at each start: at least once.
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex, OnceLock, PoisonError, RwLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use ferrobase_data::{
    Database, NewJob, Origin, ServerCode,
    yjs::{DocTarget, DocumentId, StoreError, YjsTrigger, trigger_job_name},
};
use serde_json::json;
use tokio::sync::watch;

use super::{Room, Rooms, locked, timers::Timers};
use crate::server::blocking;

/// The server code of the hub, which the rooms read weakly: the server code holds a service that holds the rooms.
pub(crate) type CodeSlot = Weak<RwLock<Arc<dyn ServerCode>>>;

/// The triggers of a hub.
#[derive(Default)]
pub(crate) struct Triggers {
    code: OnceLock<CodeSlot>,
    timers: Mutex<Timers>,
    /// The documents that the writer enqueues now.
    due: Mutex<Due>,
    /// Sent at each change of the timers and of `due`, for `triggers_idle`.
    moved: watch::Sender<()>,
    /// The documents whose enqueue waits for the end of a job.
    deferred: Mutex<HashSet<DocumentId>>,
    /// Set by `queue_pending_triggers_at_start`; the writer takes it.
    scan: AtomicBool,
    tried: Mutex<Tried>,
}

/// The work of the writer on due triggers.
#[derive(Default)]
struct Due {
    /// The documents that wait for the writer.
    queued: Vec<DocumentId>,
    /// The passes that the writer took and has not ended.
    firing: usize,
}

/// For each document whose job ran with the server code of now: the sequence that its runs saw or made. A document with
/// no sequence above it gets no job, so a handler that appends and then fails for good makes no loop.
#[derive(Default)]
struct Tried {
    /// The number of the server code: each swap makes the next one.
    epoch: u64,
    seqs: HashMap<DocumentId, u64>,
}

/// What a pass did.
enum Pass {
    /// The job is enqueued, or there is nothing to notify.
    Done,
    /// A job of the document waits or runs.
    Held,
    /// The store is busy or read-only: the pass runs again after the delay.
    Again,
}

/// What the read of a pass found.
enum Prepared {
    /// Nothing to notify.
    Nothing,
    /// A job of the document waits or runs.
    Held,
    /// The job to enqueue.
    Job(NewJob),
}

/// The read of a pass: the job of `document`, when it has appends that are not notified and above `tried`.
///
/// The check for an active job comes before the read of the marks and of `tried`. A job sets both before its row ends,
/// and only this task enqueues these jobs: so with no active job, the values of the last job are in the read.
fn prepare(
    database: &Database,
    triggers: &[YjsTrigger],
    document: &DocumentId,
    tried: impl FnOnce() -> u64,
) -> Result<Prepared, StoreError> {
    let target = database.yjs_text_state(document)?.target;
    let Some(trigger) = trigger_of(triggers, &target) else { return Ok(Prepared::Nothing) };
    let package = trigger.collection.package().map_or_else(String::new, |package| package.as_str().to_string());
    let name = trigger_job_name(&trigger.collection, &trigger.field);
    if database.job_is_active(&package, &name, document.as_str())? {
        return Ok(Prepared::Held);
    }
    let state = database.yjs_text_state(document)?;
    if state.seq <= state.notified_seq.max(tried()) {
        return Ok(Prepared::Nothing);
    }
    let payload = json!({
        "target": {"collection": target.collection.to_string(), "id": target.record.as_str(), "field": target.field},
        "seq": state.seq,
        "fromSeq": state.notified_seq,
    });
    let job = NewJob { package, name, payload: payload.to_string(), key: Some(document.as_str().to_string()), delay_ms: 0 };
    Ok(Prepared::Job(job))
}

/// The write of a pass. `request_id` is of the enqueue: the job is not of one append.
fn insert(database: &Database, job: NewJob, request_id: String) -> Result<Pass, StoreError> {
    match database.enqueue_job_if_idle(&Origin::new(request_id, None), job) {
        Ok(true) => Ok(Pass::Done),
        Ok(false) => Ok(Pass::Held),
        Err(error) if matches!(error.code, "server_busy" | "read_only") => Ok(Pass::Again),
        Err(error) => Err(StoreError::Storage(error.message)),
    }
}

fn trigger_of<'a>(triggers: &'a [YjsTrigger], target: &DocTarget) -> Option<&'a YjsTrigger> {
    triggers.iter().find(|trigger| trigger.collection == target.collection && trigger.field == target.field)
}

impl Rooms {
    /// The server code of the hub, for its triggers; set once, when the hub is made.
    pub(crate) fn attach_code(&self, code: CodeSlot) {
        let _ = self.triggers.code.set(code);
    }

    fn triggers_of_code(&self) -> Vec<YjsTrigger> {
        let Some(slot) = self.triggers.code.get().and_then(Weak::upgrade) else { return Vec::new() };
        let code = slot.read().unwrap_or_else(PoisonError::into_inner).clone();
        code.yjs_triggers()
    }

    /// The delay of the trigger of the field of `target`, when it has one.
    fn trigger_delay(&self, target: &DocTarget) -> Option<Duration> {
        let triggers = self.triggers_of_code();
        trigger_of(&triggers, target).map(|trigger| trigger.delay.unwrap_or(self.limits().append_delay))
    }

    /// Resolves when no trigger is due at the time of the rooms' clock: no timer that has ended has its pass still to
    /// do. A job that the pass enqueued is the job runner's. `ferrobase test-server` waits for this.
    ///
    /// Limit: it does not wait for a store notice that the writer task has not handled. The append of a row transaction
    /// starts its timer only there, so a caller that moves the clock just after such a commit can be before the timer.
    pub async fn triggers_idle(&self) {
        let mut moved = self.triggers.moved.subscribe();
        loop {
            moved.borrow_and_update();
            if self.no_trigger_due() || moved.changed().await.is_err() {
                return;
            }
        }
    }

    fn no_trigger_due(&self) -> bool {
        let now_ms = i64::try_from(self.now().as_millis()).unwrap_or(i64::MAX);
        // The timers' lock is held while the due list is read: a document goes from one to the other under it.
        let timers = locked(&self.triggers.timers);
        !timers.ends_by(now_ms) && {
            let due = locked(&self.triggers.due);
            due.queued.is_empty() && due.firing == 0
        }
    }

    /// Something that `no_trigger_due` reads has changed.
    fn triggers_moved(&self) {
        self.triggers.moved.send_replace(());
    }

    fn start_trigger(&self, document: &DocumentId, delay: Duration) {
        Timers::start(&self.triggers.timers, self, document, delay, Rooms::trigger_due);
        self.triggers_moved();
        self.notify_changed();
    }

    /// Starts the trigger timer of the document of `room` again, after an append, when its field has a trigger.
    pub(crate) fn arm_room_trigger(&self, room: &Arc<Room>) {
        let Ok(opened) = room.opened() else { return };
        if let Some(delay) = self.trigger_delay(&opened.target) {
            self.start_trigger(room.document(), delay);
        }
    }

    /// As [`Rooms::arm_room_trigger`] for a document with no loaded room: its target comes from the store.
    pub(crate) async fn arm_trigger(&self, document: &DocumentId) {
        if self.triggers_of_code().is_empty() {
            return;
        }
        let Ok(database) = self.database() else { return };
        let id = document.clone();
        let fault = self.take_trigger_read_fault();
        let read = blocking(move || match fault {
            Some(failure) => Err(failure),
            None => database.yjs_text_state(&id),
        })
        .await;
        let code = match read {
            Ok(Ok(state)) => {
                if let Some(delay) = self.trigger_delay(&state.target) {
                    self.start_trigger(document, delay);
                }
                return;
            }
            // A document that is gone has no trigger.
            Ok(Err(StoreError::UnknownDocument(_))) => return,
            // The target is not known, so the delay is the default; the pass reads the document again.
            Ok(Err(StoreError::Busy)) => {
                self.start_trigger(document, self.limits().append_delay);
                None
            }
            Ok(Err(error)) => Some(error.code()),
            Err(_) => Some("server_error"),
        };
        if let Some(code) = code {
            // The id and the code only (ruling 64).
            tracing::warn!(parent: None, document = %document.as_str(), code, "the append of a trigger was not read");
        }
        self.count_trigger_pass();
    }

    /// The sequence that the runs of the job of `document` saw or made with the server code of now; 0 with no run.
    pub fn trigger_tried(&self, document: &DocumentId) -> u64 {
        locked(&self.triggers.tried).seqs.get(document).copied().unwrap_or(0)
    }

    /// The number of the server code of the runs: [`Rooms::forget_trigger_tried`] makes the next one.
    #[must_use]
    pub fn trigger_epoch(&self) -> u64 {
        locked(&self.triggers.tried).epoch
    }

    /// Forgets the tried sequences: new server code runs a failed document again.
    pub(crate) fn forget_trigger_tried(&self) {
        let mut tried = locked(&self.triggers.tried);
        tried.epoch += 1;
        tried.seqs.clear();
    }

    /// A run of the job of `document` that started at `epoch` saw or made the sequences up to `seq`. Call it before the
    /// end of the job row. A run of an earlier server code records nothing.
    pub fn set_trigger_tried(&self, document: &DocumentId, seq: u64, epoch: u64) {
        let mut tried = locked(&self.triggers.tried);
        if tried.epoch != epoch {
            return;
        }
        let held = tried.seqs.entry(document.clone()).or_insert(seq);
        *held = (*held).max(seq);
    }

    fn trigger_due(&self, document: DocumentId, number: u64) {
        let mut timers = locked(&self.triggers.timers);
        if timers.ended(&document, number) {
            self.queue_trigger(document);
        }
    }

    fn queue_trigger(&self, document: DocumentId) {
        locked(&self.triggers.due).queued.push(document);
        self.wake.notify_one();
    }

    /// The documents whose job the writer enqueues now; it calls `fire_trigger` for each.
    pub(crate) fn take_triggers(&self) -> Vec<DocumentId> {
        let mut due = locked(&self.triggers.due);
        due.firing += due.queued.len();
        std::mem::take(&mut due.queued)
    }

    /// True when a trigger timer of `document` ran: a park enqueues its job now, with `fire_trigger`.
    pub(crate) fn stop_trigger(&self, document: &DocumentId) -> bool {
        let mut timers = locked(&self.triggers.timers);
        let ran = timers.stop(document);
        if ran {
            locked(&self.triggers.due).firing += 1;
        }
        ran
    }

    /// The job of the trigger of `document` ended: appends during it get one more job. A timer that runs does it at its
    /// end.
    pub fn trigger_ran(&self, document: &DocumentId) {
        if locked(&self.triggers.deferred).remove(document) && !locked(&self.triggers.timers).runs(document) {
            self.queue_trigger(document.clone());
        }
    }

    /// One trigger pass of `document`, on the writer task, after `take_triggers` or `stop_trigger`.
    pub(crate) async fn fire_trigger(&self, document: DocumentId) {
        self.trigger_pass(document).await;
        locked(&self.triggers.due).firing -= 1;
        self.triggers_moved();
    }

    async fn trigger_pass(&self, document: DocumentId) {
        let Ok(database) = self.database() else { return };
        let (triggers, request_id) = (self.triggers_of_code(), self.new_version_id());
        // Before the enqueue: a job that ends during it finds the document.
        locked(&self.triggers.deferred).insert(document.clone());
        let id = document.clone();
        let (reader, rooms, of) = (database.clone(), self.this(), document.clone());
        let tried = move || rooms.upgrade().map_or(0, |rooms| rooms.trigger_tried(&of));
        #[cfg(feature = "test-support")]
        let held = self.take_held_trigger_read();
        let prepared = blocking(move || {
            #[cfg(feature = "test-support")]
            if let Some(gate) = held {
                tokio::runtime::Handle::current().block_on(gate.wait());
            }
            prepare(&reader, &triggers, &id, tried)
        })
        .await;
        #[cfg(feature = "test-support")]
        if let Some(gate) = self.take_held_trigger_enqueue() {
            gate.wait().await;
        }
        let passed = match prepared {
            Ok(Ok(Prepared::Job(job))) => blocking(move || insert(&database, job, request_id)).await,
            Ok(Ok(Prepared::Held)) => Ok(Ok(Pass::Held)),
            Ok(Ok(Prepared::Nothing)) => Ok(Ok(Pass::Done)),
            Ok(Err(failure)) => Ok(Err(failure)),
            Err(failure) => Err(failure),
        };
        if !matches!(passed, Ok(Ok(Pass::Held))) {
            locked(&self.triggers.deferred).remove(&document);
        }
        match passed {
            // A document that is gone has no job.
            Ok(Ok(Pass::Done | Pass::Held) | Err(StoreError::UnknownDocument(_))) => {}
            Ok(Ok(Pass::Again) | Err(StoreError::Busy)) => self.start_trigger(&document, self.limits().append_delay),
            Ok(Err(error)) => tracing::warn!(
                parent: None,
                document = %document.as_str(),
                code = error.code(),
                "the job of a trigger was not enqueued; the next append or start tries again"
            ),
            Err(_) => tracing::warn!(parent: None, document = %document.as_str(), "a trigger pass failed"),
        }
        self.count_trigger_pass();
    }

    /// Asks the writer to enqueue the job of each document whose appends are not notified.
    pub(crate) fn queue_pending_triggers_at_start(&self) {
        if self.triggers_of_code().is_empty() {
            return;
        }
        self.triggers.scan.store(true, Ordering::Release);
        // With no runtime here, the writer starts at the first open and runs the pass then.
        if tokio::runtime::Handle::try_current().is_ok() {
            self.start_writer();
        }
        self.wake.notify_one();
    }

    /// The start scan, on the writer task, when it was asked for.
    pub(crate) async fn scan_pending_triggers(&self) {
        if !self.triggers.scan.swap(false, Ordering::AcqRel) {
            return;
        }
        let Ok(database) = self.database() else { return };
        let fields: Vec<_> = self.triggers_of_code().into_iter().map(|trigger| (trigger.collection, trigger.field)).collect();
        match blocking(move || database.yjs_pending_triggers(&fields)).await {
            Ok(Ok(pending)) => pending.into_iter().for_each(|(document, ..)| self.queue_trigger(document)),
            Ok(Err(StoreError::Busy)) => {
                let at = self.now().saturating_add(self.limits().append_delay);
                let wait = self.clock().sleep_until(i64::try_from(at.as_millis()).unwrap_or(i64::MAX));
                let rooms = self.this();
                ferrobase_spawn::spawn(async move {
                    wait.await;
                    if let Some(rooms) = rooms.upgrade() {
                        rooms.queue_pending_triggers_at_start();
                    }
                });
            }
            _ => tracing::warn!(code = "storage", "the documents of the triggers were not read; each one runs after its next append"),
        }
    }
}

#[cfg(feature = "test-support")]
impl Rooms {
    /// The time when the trigger timer of `document` ends (ms from the Unix epoch), when one runs.
    #[must_use]
    pub fn trigger_deadline(&self, document: &DocumentId) -> Option<i64> {
        locked(&self.triggers.timers).deadline(document)
    }

    /// The trigger passes that ended so far.
    #[must_use]
    pub fn trigger_passes(&self) -> usize {
        self.hooks.trigger_passes.load(Ordering::SeqCst)
    }
}
