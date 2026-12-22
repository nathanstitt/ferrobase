//! The follow of the changes (spec 15.4, 15.5; plan mail-2 rulings 5, 29 and 45): one follower task reads `follow()` and
//! gives each batch to the tasks that use it, and each of those tasks keeps its durable cursor in `_mailproto_cursors`.
//!
//! - The thread task computes again the summary of each (user, thread) of a changed `states` row (spec 15.4).
//! - The backfill task runs the backfill of each mailbox of a changed `members` row, and of each mailbox of the group of a
//!   changed `group_members` row (spec 15.5).
//! - The reconcile task runs the reconciler after a change of `domains`, `domain_groups`, `addresses`, `user_groups` or
//!   `group_members` (ruling 29).
//!
//! A task writes its summaries first and its cursor after, so a stop or a crash between the two does the batch again:
//! each step is a recompute. A batch with a deleted row of the task (`row: None`: no old value is given), a follow below
//! the horizon, a change of the followed collections and a lagged receiver all have one path (ruling 45): a full pass of
//! the task, from the newest sequence number read before the pass, then the follow goes on.
//!
//! At the start, the follower reads the newest number, runs the start reconcile, then runs the full pass of each task
//! whose cursor is absent, above the newest number (a copy of an older database), or of another database (the database
//! id changed: a restore). Then it follows from the lowest cursor. A cursor below the horizon gets `BelowHorizon` at the
//! first read, and each task then does its full pass.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::FollowError;
use ferrobase_data::package_scope::PackageDb;
use ferrobase_packages::package_data::{DataError, PackageData};
use ferrobase_packages::package_handles::{ChangeBatch, FollowChange};
use ferrobase_packages::rust_package::PackageError;
use rusqlite::OptionalExtension as _;
use tokio::sync::{broadcast, watch};

use crate::backfill::backfill_until;
use crate::ids::ClockIds;
use crate::instance::MailInstance;
use crate::reconcile::{ReconcileReason, reconcile};
use crate::rows::{DOMAIN_GROUPS, DOMAINS, GROUP_MEMBERS, MAILBOXES, MEMBERS, STATES, USERS, eq, every_row, find_all, text};
use crate::threads::{thread_states_for, thread_states_of_user};

/// The most events that wait for the slowest task of the follow, and the most batches that wait for a receiver of
/// [`MailInstance::changes`]. A task that falls behind more than this does a full pass, so a small ring loses no change.
/// The ring is small because a sender outside the org can fill it during a pass: each batch holds up to 1000 slim
/// changes (a few ids each, no body), so 64 batches hold a few MiB at most.
pub const EVENTS: usize = 64;

/// The time between two tries of a read of the follower that failed (a storage fault). Not a limit of the work.
const RETRY_PAUSE: Duration = Duration::from_secs(1);

/// The name of the row of `_mailproto_cursors` that holds the id of the database of the cursors.
const DATABASE_ROW: &str = "database";

/// The core collection of the groups.
const USER_GROUPS: &str = "user_groups";

/// The collections whose change runs the reconciler (ruling 29).
const RECONCILE_INPUTS: [&str; 5] = [DOMAINS, DOMAIN_GROUPS, crate::rows::ADDRESSES, USER_GROUPS, GROUP_MEMBERS];

/// The collections whose changes a task reads: the batches of the tasks and of [`MailInstance::changes`] hold only
/// these.
const SLIM_COLLECTIONS: [&str; 7] = [STATES, MEMBERS, GROUP_MEMBERS, DOMAINS, DOMAIN_GROUPS, crate::rows::ADDRESSES, USER_GROUPS];

/// The fields of a row that a task reads: the rows of a batch hold only these (no body, no address text).
const SLIM_FIELDS: [&str; 6] = ["user", "thread", "mailbox", "group_id", "role", "_version"];

/// The batch of the tasks from a batch of the follow: only the changes of [`SLIM_COLLECTIONS`], each row with only
/// [`SLIM_FIELDS`]. `None` when no change is left: no task acts on the batch.
fn slim(batch: &ChangeBatch) -> Option<ChangeBatch> {
    let changes: Vec<FollowChange> = batch
        .changes
        .iter()
        .filter(|change| SLIM_COLLECTIONS.contains(&change.collection.to_string().as_str()))
        .map(|change| FollowChange {
            collection: change.collection.clone(),
            id: change.id.clone(),
            seq: change.seq,
            row: change.row.as_ref().map(|row| {
                row.iter()
                    .filter(|(field, _)| SLIM_FIELDS.contains(&field.as_str()))
                    .map(|(field, value)| (field.clone(), value.clone()))
                    .collect()
            }),
        })
        .collect();
    (!changes.is_empty()).then(|| ChangeBatch { through: batch.through, changes })
}

/// A task of the follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowTask {
    /// The thread summaries (spec 15.4).
    Threads,
    /// The member backfill (spec 15.5).
    Backfill,
    /// The reconciler (ruling 29).
    Reconcile,
}

impl FollowTask {
    /// Each task, in the order of the start passes.
    pub const ALL: [FollowTask; 3] = [FollowTask::Reconcile, FollowTask::Backfill, FollowTask::Threads];

    /// The name of the cursor of the task in `_mailproto_cursors` (ruling 5).
    #[must_use]
    pub fn cursor_name(self) -> &'static str {
        match self {
            FollowTask::Threads => "threads",
            FollowTask::Backfill => "backfill",
            FollowTask::Reconcile => "reconcile",
        }
    }

    /// The place of the task in [`FollowTask::ALL`].
    fn index(self) -> usize {
        match self {
            FollowTask::Reconcile => 0,
            FollowTask::Backfill => 1,
            FollowTask::Threads => 2,
        }
    }
}

/// What one task of the follow did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TaskCounts {
    /// The batches that the task handled and whose cursor it wrote.
    pub batches: u64,
    /// The full passes of the task that ended (at the start and after a deleted row, a resync or a lag).
    pub full_passes: u64,
    /// The cursor that the task wrote last (0: none yet).
    pub cursor: u64,
    /// The steps of the task that failed (a full pass with a failed mailbox or user, a failed batch). A failed step
    /// writes no cursor, and the next event of the task does a full pass.
    pub failures: u64,
    /// The times that the task fell behind more than [`EVENTS`] events (`Lagged`): each gives a full pass.
    pub lags: u64,
    /// The events that the task took from its receiver, also those that a full pass covers with no step of their own
    /// (a lag counts as one).
    pub events: u64,
}

/// How a full pass of the backfill or of the summaries ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassEnd {
    /// Each mailbox or user is done.
    Clean,
    /// The pass visited each mailbox or user, and one or more failed (each failure is logged with its id).
    Failed,
    /// The stop ended the pass.
    Stopped,
}

/// What the follow did: a test waits on it, and a later part that keeps a state from [`MailInstance::changes`] reads
/// `resyncs` to know that it must read its state again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FollowCounts {
    /// The thread task.
    pub threads: TaskCounts,
    /// The backfill task.
    pub backfill: TaskCounts,
    /// The reconcile task.
    pub reconcile: TaskCounts,
    /// The times that the follower started again from the newest number (`BelowHorizon`, `CollectionsChanged`).
    pub resyncs: u64,
}

impl FollowCounts {
    fn of_mut(&mut self, task: FollowTask) -> &mut TaskCounts {
        match task {
            FollowTask::Threads => &mut self.threads,
            FollowTask::Backfill => &mut self.backfill,
            FollowTask::Reconcile => &mut self.reconcile,
        }
    }

    /// The counts of `task`.
    #[must_use]
    pub fn of(&self, task: FollowTask) -> TaskCounts {
        match task {
            FollowTask::Threads => self.threads,
            FollowTask::Backfill => self.backfill,
            FollowTask::Reconcile => self.reconcile,
        }
    }
}

/// The start cursor of each task, and the tasks whose start pass failed: each of them starts dirty (its next event does a
/// full pass).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct StartCursors {
    threads: u64,
    backfill: u64,
    reconcile: u64,
    failed: [bool; 3],
}

impl StartCursors {
    fn failed(self, task: FollowTask) -> bool {
        self.failed[task.index()]
    }

    fn set_failed(&mut self, task: FollowTask) {
        self.failed[task.index()] = true;
    }

    fn of(self, task: FollowTask) -> u64 {
        match task {
            FollowTask::Threads => self.threads,
            FollowTask::Backfill => self.backfill,
            FollowTask::Reconcile => self.reconcile,
        }
    }

    fn set(&mut self, task: FollowTask, seq: u64) {
        match task {
            FollowTask::Threads => self.threads = seq,
            FollowTask::Backfill => self.backfill = seq,
            FollowTask::Reconcile => self.reconcile = seq,
        }
    }

    fn lowest(self) -> u64 {
        self.threads.min(self.backfill).min(self.reconcile)
    }
}

/// One event of the follower for the tasks, in order.
#[derive(Debug, Clone)]
pub(crate) enum FollowEvent {
    /// The start passes ended: the cursor of each task. It comes before each batch.
    Begin(StartCursors),
    /// The changes of one batch.
    Batch(Arc<ChangeBatch>),
    /// The follow starts again from a newer number: each task does a full pass.
    Resync,
}

/// The failure of a step of the follow, as the code of its log line.
#[derive(Debug)]
struct Failed(String);

impl From<DataError> for Failed {
    fn from(error: DataError) -> Failed {
        Failed(error.code().to_string())
    }
}

impl From<PackageError> for Failed {
    fn from(error: PackageError) -> Failed {
        Failed(error.code.to_string())
    }
}

/// The cursor error of a read or a write of `_mailproto_cursors`.
fn cursor_error(message: impl std::fmt::Display) -> PackageError {
    PackageError { code: "mail_cursor_failed", message: format!("the cursor table: {message}") }
}

/// Blocking. The cursor `name` of `_mailproto_cursors` (ruling 5); `None` when the task has none.
///
/// # Errors
/// `mail_cursor_failed` for a failed read and for a stored value below 0.
pub fn cursor_get(db: &PackageDb, name: &str) -> Result<Option<u64>, PackageError> {
    let name = name.to_string();
    let stored = db
        .read(move |conn| {
            conn.query_row("SELECT seq FROM _mailproto_cursors WHERE name = ?1", [name], |row| row.get::<_, i64>(0)).optional()
        })
        .map_err(cursor_error)?;
    stored.map(|seq| u64::try_from(seq).map_err(cursor_error)).transpose()
}

/// Blocking. Sets the cursor `name` of `_mailproto_cursors` to `seq` (ruling 5).
///
/// # Errors
/// `mail_cursor_failed` for a failed write and for a number above `i64::MAX`.
pub fn cursor_set(db: &PackageDb, name: &str, seq: u64) -> Result<(), PackageError> {
    let seq = i64::try_from(seq).map_err(cursor_error)?;
    let name = name.to_string();
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO _mailproto_cursors (name, seq) VALUES (?1, ?2) ON CONFLICT (name) DO UPDATE SET seq = excluded.seq",
            rusqlite::params![name, seq],
        )?;
        Ok(())
    })
    .map_err(cursor_error)
}

/// Blocking. Removes the cursor `name`: the next start does the full pass of its task.
fn cursor_clear(db: &PackageDb, name: &str) -> Result<(), PackageError> {
    let name = name.to_string();
    db.write(move |tx| {
        tx.execute("DELETE FROM _mailproto_cursors WHERE name = ?1", [name])?;
        Ok(())
    })
    .map_err(cursor_error)
}

/// Blocking. The database id that the cursors are of (its 64 bits as an integer); `None` before the first start.
fn stored_database(db: &PackageDb) -> Result<Option<u64>, PackageError> {
    let name = DATABASE_ROW.to_string();
    let stored = db
        .read(move |conn| {
            conn.query_row("SELECT seq FROM _mailproto_cursors WHERE name = ?1", [name], |row| row.get::<_, i64>(0)).optional()
        })
        .map_err(cursor_error)?;
    Ok(stored.map(|bits| u64::from_be_bytes(bits.to_be_bytes())))
}

/// Blocking. Keeps `id` as the database id of the cursors.
fn store_database(db: &PackageDb, id: u64) -> Result<(), PackageError> {
    let bits = i64::from_be_bytes(id.to_be_bytes());
    let name = DATABASE_ROW.to_string();
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO _mailproto_cursors (name, seq) VALUES (?1, ?2) ON CONFLICT (name) DO UPDATE SET seq = excluded.seq",
            rusqlite::params![name, bits],
        )?;
        Ok(())
    })
    .map_err(cursor_error)
}

/// Blocking. The newest sequence number and the id of the database.
fn newest_and_id(inst: &MailInstance) -> Result<(u64, u64), Failed> {
    let changes = inst.cx.changes().ok_or_else(|| Failed("no_data".to_string()))?;
    let newest = changes.newest_seq().map_err(|_| Failed("storage".to_string()))?;
    let id = changes.database_id().map_err(|_| Failed("storage".to_string()))?;
    Ok((newest, id))
}

/// Blocking. The newest sequence number.
fn newest(inst: &MailInstance) -> Result<u64, Failed> {
    newest_and_id(inst).map(|(newest, _)| newest)
}

/// The id of each row of `collection`.
fn ids_of(data: &PackageData, collection: &str) -> Result<Vec<String>, DataError> {
    Ok(find_all(data, collection, every_row())?.iter().filter_map(|row| text(row, "id")).map(str::to_string).collect())
}

/// How a pass ended, from the stop and from whether a mailbox or a user failed.
fn pass_end(stopped: bool, failed: bool) -> PassEnd {
    match (stopped, failed) {
        (true, _) => PassEnd::Stopped,
        (false, true) => PassEnd::Failed,
        (false, false) => PassEnd::Clean,
    }
}

/// Blocking. The backfill of each mailbox (spec 15.5); `stopped` is read between batches, after `hook` (a test seam; a
/// no-op in production). A failure of one mailbox is logged with its id, and the pass goes on with the next: the end is
/// then [`PassEnd::Failed`].
pub(crate) fn backfill_pass(inst: &MailInstance, stopped: &dyn Fn() -> bool, hook: &mut dyn FnMut(usize)) -> Result<PassEnd, DataError> {
    // A system() handle: the pass writes only derived rows. The state rows follow the membership that the backfill reads
    // before each batch. The caller is the package itself, not a user or a request, so no user rule can apply.
    let Some(data) = inst.cx.system() else {
        tracing::debug!(event = "mail_pass_skipped", code = "no_data", "the context has no data handle");
        return Ok(PassEnd::Clean);
    };
    let ids = ClockIds::new(inst.cx.clock());
    let mut failed = false;
    for mailbox in ids_of(&data, MAILBOXES)? {
        let run = if inst.backfill_fault(&mailbox) {
            Err(DataError::Stale)
        } else {
            backfill_until(&data, &ids, &mailbox, &mut |batches| {
                hook(batches);
                !stopped()
            })
        };
        if let Err(error) = run {
            failed = true;
            tracing::warn!(
                event = "mail_pass_mailbox_failed",
                code = error.code(),
                id = mailbox.as_str(),
                "the backfill of a mailbox failed"
            );
        }
        if stopped() {
            return Ok(PassEnd::Stopped);
        }
    }
    Ok(pass_end(stopped(), failed))
}

/// Blocking. The summaries of each user, computed again (spec 15.4). A failure of one user is logged with its id, and the
/// pass goes on with the next: the end is then [`PassEnd::Failed`].
pub(crate) fn threads_pass(inst: &MailInstance, stopped: &dyn Fn() -> bool) -> Result<PassEnd, DataError> {
    // A system() handle: the summaries are derived from the state rows, which the rules of `states` already let in. The
    // caller is the package itself, so no user rule can apply.
    let Some(data) = inst.cx.system() else {
        tracing::debug!(event = "mail_pass_skipped", code = "no_data", "the context has no data handle");
        return Ok(PassEnd::Clean);
    };
    let ids = ClockIds::new(inst.cx.clock());
    let mut failed = false;
    for user in ids_of(&data, USERS)? {
        if stopped() {
            return Ok(PassEnd::Stopped);
        }
        if let Err(error) = thread_states_of_user(&data, &ids, &user, stopped) {
            failed = true;
            tracing::warn!(event = "mail_threads_failed", code = error.code(), id = user.as_str(), "the summaries of a user failed");
        }
    }
    Ok(pass_end(stopped(), failed))
}

/// The changes of `batch` with a number above `after` in one of `collections`.
fn changes_in<'a>(batch: &'a ChangeBatch, after: u64, collections: &'a [&str]) -> impl Iterator<Item = &'a FollowChange> + 'a {
    batch.changes.iter().filter(move |change| change.seq > after && collections.contains(&change.collection.to_string().as_str()))
}

/// What a step of a task gave.
enum Step {
    /// The step ended, with a full pass or not; the cursor is now the number.
    Done { cursor: u64, full: bool },
    /// The stop ended the step: no cursor was written.
    Stopped,
}

/// Blocking. The full pass of `task` (not the reconciler): the newest number first, then the pass, then the cursor. A
/// pass in which a mailbox or a user failed writes no cursor: the caller then sets the task dirty, and the next event
/// does the full pass again (security T8b).
fn full_pass_blocking(inst: &MailInstance, task: FollowTask, stopped: &dyn Fn() -> bool) -> Result<Step, Failed> {
    let mark = newest(inst)?;
    let end = match task {
        FollowTask::Threads => threads_pass(inst, stopped)?,
        FollowTask::Backfill => backfill_pass(inst, stopped, &mut |_| {})?,
        FollowTask::Reconcile => PassEnd::Clean,
    };
    match end {
        PassEnd::Stopped => return Ok(Step::Stopped),
        PassEnd::Failed => return Err(Failed("mail_pass_failed".to_string())),
        PassEnd::Clean => {}
    }
    cursor_set(inst.cx.db(), task.cursor_name(), mark)?;
    Ok(Step::Done { cursor: mark, full: true })
}

/// Blocking. One batch of the thread task: the summary of each (user, thread) of a changed `states` row, computed again;
/// a deleted state row starts a full pass (ruling 45). Then the cursor.
fn threads_batch(inst: &MailInstance, batch: &ChangeBatch, after: u64, stopped: &dyn Fn() -> bool) -> Result<Step, Failed> {
    let mut pairs = BTreeSet::new();
    for change in changes_in(batch, after, &[STATES]) {
        let Some(row) = &change.row else {
            // Ruling 45: a delete gives no old row, so its (user, thread) is not known.
            return full_pass_blocking(inst, FollowTask::Threads, stopped);
        };
        if let (Some(user), Some(thread)) = (text(row, "user"), text(row, "thread")) {
            pairs.insert((user.to_string(), thread.to_string()));
        }
    }
    if !pairs.is_empty() {
        // A system() handle: the summaries are derived from the state rows, which the rules of `states` already let in.
        // The caller is the package itself, so no user rule can apply.
        let Some(data) = inst.cx.system() else { return Err(Failed("no_data".to_string())) };
        let pairs: Vec<(String, String)> = pairs.into_iter().collect();
        thread_states_for(&data, &ClockIds::new(inst.cx.clock()), &pairs, stopped)?;
    }
    if stopped() {
        return Ok(Step::Stopped);
    }
    cursor_set(inst.cx.db(), FollowTask::Threads.cursor_name(), batch.through)?;
    Ok(Step::Done { cursor: batch.through, full: false })
}

/// Blocking. One batch of the backfill task: the backfill of each mailbox of a changed `members` row and of each mailbox
/// of the group of a changed `group_members` row; a deleted row of the two starts a full pass (ruling 45). Then the
/// cursor.
fn backfill_batch(inst: &MailInstance, batch: &ChangeBatch, after: u64, stopped: &dyn Fn() -> bool) -> Result<Step, Failed> {
    let mut mailboxes = BTreeSet::new();
    let mut groups = BTreeSet::new();
    for change in changes_in(batch, after, &[MEMBERS, GROUP_MEMBERS]) {
        // Ruling 45: a delete gives no old row, so the mailbox that the user left is not known. An update (a version
        // above 1) gives no old row either: it can move the row to another user, group or mailbox, and the old user must
        // lose the rows of the old mailbox (security T8a). The batch does not tell which fields changed.
        let Some(row) = change.row.as_ref().filter(|row| !is_update(row)) else {
            return full_pass_blocking(inst, FollowTask::Backfill, stopped);
        };
        let (set, field) = if change.collection.to_string() == MEMBERS { (&mut mailboxes, "mailbox") } else { (&mut groups, "group_id") };
        set.extend(text(row, field).map(str::to_string));
    }
    if !mailboxes.is_empty() || !groups.is_empty() {
        // A system() handle: the state rows follow the membership that the backfill reads before each batch. The caller
        // is the package itself, so no user rule can apply.
        let Some(data) = inst.cx.system() else { return Err(Failed("no_data".to_string())) };
        for group in &groups {
            mailboxes.extend(group_mailboxes(&data, group)?);
        }
        let ids = ClockIds::new(inst.cx.clock());
        for mailbox in &mailboxes {
            backfill_until(&data, &ids, mailbox, &mut |_| !stopped())?;
            if stopped() {
                return Ok(Step::Stopped);
            }
        }
    }
    if stopped() {
        return Ok(Step::Stopped);
    }
    cursor_set(inst.cx.db(), FollowTask::Backfill.cursor_name(), batch.through)?;
    Ok(Step::Done { cursor: batch.through, full: false })
}

/// Whether the row of a follow change was updated after its insert: an insert writes `_version` 1, and each update adds
/// 1. A row with no version counts as updated, so it gets the full pass.
fn is_update(row: &ferrobase_data::Row) -> bool {
    !matches!(row.get("_version"), Some(ferrobase_data::Value::Int(1)))
}

/// The ids of the mailboxes with a member row of the group `group`.
fn group_mailboxes(data: &PackageData, group: &str) -> Result<Vec<String>, DataError> {
    Ok(find_all(data, MEMBERS, eq("group_id", group))?.iter().filter_map(|row| text(row, "mailbox")).map(str::to_string).collect())
}

/// Runs `work` on a blocking thread with a stop reader of `stop`.
async fn blocking<T: Send + 'static>(
    inst: &Arc<MailInstance>,
    stop: &watch::Receiver<bool>,
    work: impl FnOnce(&MailInstance, &dyn Fn() -> bool) -> Result<T, Failed> + Send + 'static,
) -> Result<T, Failed> {
    let instance = Arc::clone(inst);
    let stopped = stop.clone();
    ferrobase_spawn::spawn_blocking(move || work(&instance, &|| *stopped.borrow())).await.map_err(|_| Failed("panic".to_string()))?
}

/// One reconcile for the changes (ruling 29), stopped by `stop`. It gives `false` when the stop ended the wait.
async fn reconcile_now(inst: &Arc<MailInstance>, stop: &mut watch::Receiver<bool>, reason: ReconcileReason) -> Result<bool, Failed> {
    tokio::select! {
        // A closed watch is a stop too: the instance that holds the sender is gone.
        _ = stop.wait_for(|stopped| *stopped) => Ok(false),
        answer = reconcile(inst, reason) => answer.map(|_| true).map_err(Failed::from),
    }
}

/// The full pass of `task`.
async fn full_pass(inst: &Arc<MailInstance>, task: FollowTask, stop: &mut watch::Receiver<bool>) -> Result<Step, Failed> {
    if task != FollowTask::Reconcile {
        return blocking(inst, stop, move |inst, stopped| full_pass_blocking(inst, task, stopped)).await;
    }
    let mark = blocking(inst, stop, |inst, _| newest(inst)).await?;
    if !reconcile_now(inst, stop, ReconcileReason::Changes).await? {
        return Ok(Step::Stopped);
    }
    blocking(inst, stop, move |inst, _| cursor_set(inst.cx.db(), task.cursor_name(), mark).map_err(Failed::from)).await?;
    Ok(Step::Done { cursor: mark, full: true })
}

/// One batch of `task` with the changes after `after`.
async fn batch_step(
    inst: &Arc<MailInstance>,
    task: FollowTask,
    batch: Arc<ChangeBatch>,
    after: u64,
    stop: &mut watch::Receiver<bool>,
) -> Result<Step, Failed> {
    inst.batch_hook(task, &batch);
    match task {
        FollowTask::Threads => blocking(inst, stop, move |inst, stopped| threads_batch(inst, &batch, after, stopped)).await,
        FollowTask::Backfill => blocking(inst, stop, move |inst, stopped| backfill_batch(inst, &batch, after, stopped)).await,
        FollowTask::Reconcile => {
            let through = batch.through;
            if changes_in(&batch, after, &RECONCILE_INPUTS).next().is_some() && !reconcile_now(inst, stop, ReconcileReason::Changes).await?
            {
                return Ok(Step::Stopped);
            }
            blocking(inst, stop, move |inst, _| cursor_set(inst.cx.db(), task.cursor_name(), through).map_err(Failed::from)).await?;
            Ok(Step::Done { cursor: through, full: false })
        }
    }
}

/// What a task does with one event.
enum Work {
    Batch(Arc<ChangeBatch>, u64),
    Full,
}

/// The task `task` of the follow: it takes each event of `events` until the stop.
pub(crate) async fn run_task(
    inst: Arc<MailInstance>,
    task: FollowTask,
    mut events: broadcast::Receiver<FollowEvent>,
    mut stop: watch::Receiver<bool>,
) {
    let mut cursor: Option<u64> = None;
    // A step failed: the next event does a full pass, so no change of the failed step is lost.
    let mut dirty = false;
    loop {
        let event = tokio::select! {
            // A closed watch is a stop too: the instance that holds the sender is gone.
            _ = stop.wait_for(|stopped| *stopped) => return,
            event = events.recv() => event,
        };
        if !matches!(event, Err(broadcast::error::RecvError::Closed)) {
            inst.count_follow(|counts| counts.of_mut(task).events += 1);
        }
        let work = match event {
            Ok(FollowEvent::Begin(start)) => {
                if cursor.is_none() {
                    cursor = Some(start.of(task));
                    dirty = start.failed(task);
                }
                continue;
            }
            Ok(FollowEvent::Batch(batch)) => match cursor {
                Some(at) if batch.through <= at => continue,
                Some(at) if !dirty => Work::Batch(batch, at),
                _ => Work::Full,
            },
            Ok(FollowEvent::Resync) => Work::Full,
            Err(broadcast::error::RecvError::Lagged(_)) => {
                tracing::info!(event = "mail_follow_lagged", code = task.cursor_name(), "a task of the follow fell behind: a full pass");
                inst.count_follow(|counts| counts.of_mut(task).lags += 1);
                Work::Full
            }
            Err(broadcast::error::RecvError::Closed) => return,
        };
        let step = match work {
            Work::Batch(batch, at) => batch_step(&inst, task, batch, at, &mut stop).await,
            Work::Full => {
                // One pass covers each event that waits now: its mark is read after the drain. A mailbox that fails at
                // each pass then costs one pass per wait, not one per event (a sender outside the org sets the rate of
                // the events).
                if !drain(&inst, task, &mut events, &mut cursor, &mut dirty) {
                    return;
                }
                full_pass(&inst, task, &mut stop).await
            }
        };
        match step {
            Ok(Step::Done { cursor: through, full }) => {
                cursor = Some(through);
                dirty = false;
                inst.count_follow(|counts| {
                    let counts = counts.of_mut(task);
                    if full {
                        counts.full_passes += 1;
                    } else {
                        counts.batches += 1;
                    }
                    counts.cursor = through;
                });
            }
            Ok(Step::Stopped) => return,
            Err(Failed(code)) => {
                tracing::warn!(
                    event = "mail_follow_step_failed",
                    code = code.as_str(),
                    id = task.cursor_name(),
                    "a step of the follow failed"
                );
                dirty = true;
                inst.count_follow(|counts| counts.of_mut(task).failures += 1);
            }
        }
    }
}

/// Takes each event that waits on `events` with no wait, before a full pass of `task`: the pass covers each of them. A
/// `Begin` sets the start state when the task has none yet; a lag is counted. It gives `false` when the sender is gone.
fn drain(
    inst: &MailInstance,
    task: FollowTask,
    events: &mut broadcast::Receiver<FollowEvent>,
    cursor: &mut Option<u64>,
    dirty: &mut bool,
) -> bool {
    loop {
        let event = events.try_recv();
        if matches!(event, Ok(_) | Err(broadcast::error::TryRecvError::Lagged(_))) {
            inst.count_follow(|counts| counts.of_mut(task).events += 1);
        }
        match event {
            Ok(FollowEvent::Begin(start)) => {
                if cursor.is_none() {
                    *cursor = Some(start.of(task));
                    *dirty = start.failed(task);
                }
            }
            Ok(FollowEvent::Batch(_) | FollowEvent::Resync) => {}
            Err(broadcast::error::TryRecvError::Lagged(_)) => {
                tracing::info!(event = "mail_follow_lagged", code = task.cursor_name(), "a task of the follow fell behind: a full pass");
                inst.count_follow(|counts| counts.of_mut(task).lags += 1);
            }
            Err(broadcast::error::TryRecvError::Empty) => return true,
            Err(broadcast::error::TryRecvError::Closed) => return false,
        }
    }
}

/// Waits `RETRY_PAUSE`, or less at the stop. It gives `false` at the stop.
async fn pause(stop: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        _ = stop.wait_for(|stopped| *stopped) => false,
        () = tokio::time::sleep(RETRY_PAUSE) => true,
    }
}

/// The start: the newest number, the start reconcile, the full passes of the tasks that need one, then the cursors. It
/// gives the cursor of each task, or `None` at the stop.
async fn start(inst: &Arc<MailInstance>, stop: &mut watch::Receiver<bool>) -> Result<Option<StartCursors>, Failed> {
    let (newest, database) = blocking(inst, stop, |inst, _| newest_and_id(inst)).await?;
    let stored = blocking(inst, stop, |inst, _| {
        let db = inst.cx.db();
        let mut cursors = Vec::new();
        for task in FollowTask::ALL {
            cursors.push((task, cursor_get(db, task.cursor_name())?));
        }
        Ok((stored_database(db)?, cursors))
    })
    .await?;
    let (stored_id, cursors) = stored;
    let mut start = StartCursors::default();
    // Ruling 29: the reconciler runs at each start; it covers each change up to `newest`. A failed run does not stop the
    // start, but it writes no cursor, and the task starts dirty: its next event runs the reconciler again.
    match reconcile_now(inst, stop, ReconcileReason::Start).await {
        Ok(true) => {}
        Ok(false) => return Ok(None),
        Err(Failed(code)) => {
            tracing::warn!(event = "mail_reconcile_failed", code = code.as_str(), "the start reconcile failed");
            start.set_failed(FollowTask::Reconcile);
        }
    }
    let mut full = BTreeSet::new();
    for (task, cursor) in cursors {
        match cursor {
            Some(cursor) if task != FollowTask::Reconcile && stored_id == Some(database) && cursor <= newest => start.set(task, cursor),
            _ => {
                start.set(task, newest);
                full.insert(task.cursor_name());
            }
        }
    }
    let ended = blocking(inst, stop, move |inst, stopped| {
        for task in FollowTask::ALL {
            if task == FollowTask::Reconcile || !full.contains(task.cursor_name()) {
                continue;
            }
            let end = match task {
                FollowTask::Threads => threads_pass(inst, stopped)?,
                _ => backfill_pass(inst, stopped, &mut |_| {})?,
            };
            match end {
                PassEnd::Stopped => return Ok(None),
                PassEnd::Failed => {
                    start.set_failed(task);
                    inst.count_follow(|counts| counts.of_mut(task).failures += 1);
                }
                PassEnd::Clean => inst.count_follow(|counts| counts.of_mut(task).full_passes += 1),
            }
        }
        let db = inst.cx.db();
        for task in FollowTask::ALL {
            if !full.contains(task.cursor_name()) {
                continue;
            }
            if start.failed(task) {
                // A start pass runs only when the stored cursor is absent, of another database or too new: none can
                // stay (security T8b). The next start does the pass again, and the task starts dirty.
                cursor_clear(db, task.cursor_name())?;
            } else {
                cursor_set(db, task.cursor_name(), newest)?;
                inst.count_follow(|counts| counts.of_mut(task).cursor = newest);
            }
        }
        store_database(db, database)?;
        Ok(Some(start))
    })
    .await?;
    Ok(ended)
}

/// The follower: the start, then each batch of `follow()` to the tasks and to [`MailInstance::changes`], until the stop.
/// The wait in `Follow::next` does not end by itself: the stop drops it.
pub(crate) async fn run_follower(inst: Arc<MailInstance>, mut stop: watch::Receiver<bool>) {
    let cursors = loop {
        match start(&inst, &mut stop).await {
            Ok(Some(cursors)) => break cursors,
            Ok(None) => return,
            Err(Failed(code)) => {
                tracing::warn!(event = "mail_follow_start_failed", code = code.as_str(), "the start of the follow failed");
                if !pause(&mut stop).await {
                    return;
                }
            }
        }
    };
    inst.count_follow(|counts| {
        for task in FollowTask::ALL {
            counts.of_mut(task).cursor = cursors.of(task);
        }
    });
    inst.count_pass();
    inst.send_event(FollowEvent::Begin(cursors));
    let Some(mut follow) = inst.cx.follow(cursors.lowest()) else {
        tracing::warn!(event = "mail_follow_missing", code = "no_follow", "the context has no follow handle");
        let _ = stop.wait_for(|stopped| *stopped).await;
        return;
    };
    loop {
        let next = tokio::select! {
            // A closed watch is a stop too: the instance that holds the sender is gone.
            _ = stop.wait_for(|stopped| *stopped) => return,
            next = follow.next() => next,
        };
        match next {
            Ok(batch) => {
                // Only the slim batch is kept: a full row (a message body can be 2 MiB) never waits in the ring.
                if let Some(batch) = slim(&batch) {
                    inst.send_event(FollowEvent::Batch(Arc::new(batch)));
                }
            }
            Err(error @ (FollowError::BelowHorizon { .. } | FollowError::CollectionsChanged)) => {
                tracing::info!(event = "mail_follow_resync", code = %error, "the follow starts again from the newest number");
                // The newest number is read before the tasks get the resync: each task reads its own mark after it, so
                // each change after the mark of a task comes in a batch of the new follow.
                let newest = match blocking(&inst, &stop, |inst, _| newest(inst)).await {
                    Ok(newest) => newest,
                    Err(Failed(code)) => {
                        tracing::warn!(event = "mail_follow_failed", code = code.as_str(), "the newest number cannot be read");
                        if !pause(&mut stop).await {
                            return;
                        }
                        continue;
                    }
                };
                inst.send_event(FollowEvent::Resync);
                let Some(again) = inst.cx.follow(newest) else {
                    tracing::warn!(event = "mail_follow_missing", code = "no_follow", "the context has no follow handle");
                    return;
                };
                follow = again;
                inst.count_follow(|counts| counts.resyncs += 1);
            }
            Err(FollowError::Storage(_)) => {
                tracing::warn!(event = "mail_follow_failed", code = "storage", "a read of the follow failed");
                if !pause(&mut stop).await {
                    return;
                }
            }
        }
    }
}
