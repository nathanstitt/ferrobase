//! The durable work after the commit of an inbound copy (plan mail-3 rulings 23, 24, 29 and 30; spec 15.3, 22.2).
//!
//! `receive` writes one `_mailproto_after_commit` row for each piece of work in the ONE transaction of the copies
//! ([`pending_rows`], Task 11 carry 1): `delivered` (the `mailproto.delivered` registry call), `push` (one entry of the
//! push batch for each member user whose `profiles.notify` is `all`, when the copy is not junk) and one row for each
//! [`AfterCommitHook`] that wants the copy. A rolled-back transaction writes none of them, and a crash after the commit
//! loses none of them: the runner of the next start finds the rows.
//!
//! The runner ([`AfterCommitRunner`]) is a task of the instance. `receive` wakes it after the commit; it reads the due
//! rows (`next_at <= now`, 100 at a time, ordered by `created_at` and `id`) and runs each one. The work is at least once:
//! a crash after a call and before the delete of its row runs that call again. A `Busy` answer keeps the row and runs it
//! again after 1, 5, 15, 30 min, then each hour; a row older than 24 h at a retry is dropped. Each read and delete of the
//! table is a static statement with bound values on `PackageDb` (a private table: no rule, no audit row).
//!
//! The log lines hold the row kind, the message id, the package and codes: never a subject, a sender or body text
//! (security C50).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "test-support")]
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use ferrobase_js::{EntryOutcome, RegistryAnswer};
use ferrobase_packages::package_data::{DataError, PackageData};
use ferrobase_packages::rust_package::{PackageError, PackageFuture};
use rusqlite::OptionalExtension as _;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use crate::auth_results::AuthResults;
use crate::ids::RowIds;
use crate::instance::MailInstance;
use crate::members::mailbox_users;
use crate::model::Verdict;
use crate::rows::{MESSAGES, PROFILES, find_in, text};
use crate::store::parse::ParsedMessage;
use crate::store::pending::{KIND_DELIVERED, KIND_PUSH, PrivateWrite, row};

/// The most rows of one read of the due rows (pre-flight F9).
pub const PAGE: usize = 100;

/// A row older than this at a retry is dropped (ruling 24): 24 h, in milliseconds.
pub const RETRY_WINDOW_MS: i64 = 86_400_000;

/// The most time between two reads of the due rows when no wake comes: a retry whose time came is run after this time
/// at most. A test that moves the test clock calls `run_due` instead.
const CLOCK_CHECK: Duration = Duration::from_secs(300);

/// The longest kind of a hook.
const MAX_KIND: usize = 32;

/// The due rows after a place in the order of the runner (`created_at`, `id`).
const READ_DUE: &str = "SELECT \"id\", \"kind\", \"message\", \"mailbox\", \"user\", \"created_at\", \"attempts\" \
                        FROM \"_mailproto_after_commit\" WHERE \"next_at\" <= ?1 \
                        AND (\"created_at\" > ?2 OR (\"created_at\" = ?2 AND \"id\" > ?3)) \
                        ORDER BY \"created_at\", \"id\" LIMIT ?4";

/// The first `next_at` of a row that is not a push row (a push row waits for the drain, not for the runner).
const READ_NEXT: &str = "SELECT \"next_at\" FROM \"_mailproto_after_commit\" WHERE \"kind\" <> 'push' ORDER BY \"next_at\" LIMIT 1";

/// The delete of one row.
pub(crate) const DELETE_ROW: &str = "DELETE FROM \"_mailproto_after_commit\" WHERE \"id\" = ?1";

/// The retry of one row.
const RETRY_ROW: &str = "UPDATE \"_mailproto_after_commit\" SET \"attempts\" = ?2, \"next_at\" = ?3 WHERE \"id\" = ?1";

/// What a hook sees before the commit, to decide if it wants a row (no I/O).
#[derive(Debug, Clone, Copy)]
pub struct PendingCopy<'a> {
    /// The id of the mailbox of the copy.
    pub mailbox: &'a str,
    /// The member users of the mailbox (`members::mailbox_users`).
    pub users: &'a [String],
    /// The verdict of the copy.
    pub verdict: Verdict,
    /// The parse of the message (its ranges are of the stored blob).
    pub parsed: &'a ParsedMessage,
    /// The auth results of the message.
    pub auth: Option<&'a AuthResults>,
}

/// The end of a hook call that did not succeed.
#[derive(Debug, thiserror::Error)]
pub enum HookError {
    /// Run the row again later (as a busy registry entry).
    #[error("retry")]
    Retry,
    /// The work cannot succeed: the row is deleted.
    #[error("permanent")]
    Permanent,
}

/// Work of a later part that runs after the commit of a copy (mail-8 adds the iTIP hook).
pub trait AfterCommitHook: Send + Sync + 'static {
    /// The `kind` of its rows: `[a-z0-9_.]{1,32}`, not `delivered` or `push`, unique in the instance.
    fn kind(&self) -> &'static str;
    /// True when this copy has work for the hook (a row is written in the copy's transaction). No I/O.
    fn wants(&self, copy: &PendingCopy<'_>) -> bool;
    /// Runs once for each row (at least once). It reads its input with `StoredCopy::load`. `Retry` keeps the row.
    fn run<'a>(&'a self, inst: &'a Arc<MailInstance>, message: &'a str) -> PackageFuture<'a, Result<(), HookError>>;
}

/// Checks the kinds of `hooks` (see [`AfterCommitHook::kind`]).
///
/// # Errors
/// `mail_hook_invalid` for a kind that has a bad form, is `delivered` or `push`, or is used two times.
pub fn check_hooks(hooks: &[Arc<dyn AfterCommitHook>]) -> Result<(), PackageError> {
    let mut seen = std::collections::BTreeSet::new();
    for hook in hooks {
        let kind = hook.kind();
        let form = !kind.is_empty()
            && kind.len() <= MAX_KIND
            && kind.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'.');
        if !form || kind == KIND_DELIVERED || kind == KIND_PUSH || !seen.insert(kind) {
            return Err(PackageError {
                code: "mail_hook_invalid",
                message: format!("the kind of an after-commit hook is not valid: {kind}"),
            });
        }
    }
    Ok(())
}

/// Blocking. The member users of `mailbox`, and those of them whose `profiles.notify` is `all` (ruling 23: a user with
/// no `profiles` row gets no push).
///
/// # Errors
/// The read errors of `data`.
pub fn copy_users(data: &PackageData, mailbox: &str) -> Result<(Vec<String>, Vec<String>), DataError> {
    let users: Vec<String> = mailbox_users(data, mailbox)?.into_iter().map(|(user, _)| user).collect();
    let profiles = find_in(data, PROFILES, "user", &users)?;
    let push = users
        .iter()
        .filter(|user| {
            profiles.iter().any(|profile| text(profile, "user") == Some(user.as_str()) && text(profile, "notify") == Some("all"))
        })
        .cloned()
        .collect();
    Ok((users, push))
}

/// The `_mailproto_after_commit` inserts for one copy (static SQL, bound values): `delivered`, `push` for each user of
/// `push_users` when the copy is not junk (its one state row is then in the inbox), and each hook that `wants` it. A hook
/// whose `wants` panics wants nothing (one `warn` line `mail_hook_failed`).
///
/// # Errors
/// The errors of `ids`.
pub fn pending_rows(
    ids: &dyn RowIds,
    inst: &MailInstance,
    message: &str,
    copy: &PendingCopy<'_>,
    push_users: &[String],
    now_ms: i64,
) -> Result<Vec<PrivateWrite>, DataError> {
    let mut rows = vec![row(ids, KIND_DELIVERED, message, copy.mailbox, None, now_ms)?];
    // Ruling 23: a junk copy's state row is in the junk folder, so it gives no push.
    if copy.verdict != Verdict::Junk {
        for user in push_users {
            rows.push(row(ids, KIND_PUSH, message, copy.mailbox, Some(user), now_ms)?);
        }
    }
    for hook in &inst.after_commit_hooks {
        let wants = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hook.wants(copy))).unwrap_or_else(|_| {
            tracing::warn!(
                event = "mail_hook_failed",
                kind = hook.kind(),
                id = message,
                code = "wants_panic",
                "the wants check of a hook panicked"
            );
            false
        });
        if wants {
            rows.push(row(ids, hook.kind(), message, copy.mailbox, None, now_ms)?);
        }
    }
    Ok(rows)
}

/// What the runner did (feature `test-support` reads it).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunnerCounts {
    /// The passes over the due rows that ended.
    pub passes: u64,
    /// The rows whose work ended (done or failed) and that were deleted.
    pub done: u64,
    /// The push rows that went into the push batch.
    pub batched: u64,
    /// The rows that are run again later.
    pub retried: u64,
    /// The rows dropped at the end of the retry window.
    pub dropped: u64,
}

/// The task of the instance that runs the rows of `_mailproto_after_commit`; `wake` after a commit.
pub struct AfterCommitRunner {
    /// Wakes the task.
    wake: Notify,
    /// One pass at a time (the task and `run_due`).
    gate: tokio::sync::Mutex<()>,
    /// What the runner did.
    counts: watch::Sender<RunnerCounts>,
    /// The crash seam of the tests: the task does not start and `wake` does nothing. Always false without the feature
    /// `test-support`.
    paused: AtomicBool,
    /// The answers of each `mailproto.delivered` call (feature `test-support`).
    #[cfg(feature = "test-support")]
    delivered: Mutex<Vec<Vec<RegistryAnswer>>>,
}

impl Default for AfterCommitRunner {
    fn default() -> AfterCommitRunner {
        AfterCommitRunner {
            wake: Notify::new(),
            gate: tokio::sync::Mutex::new(()),
            counts: watch::Sender::new(RunnerCounts::default()),
            paused: AtomicBool::new(false),
            #[cfg(feature = "test-support")]
            delivered: Mutex::default(),
        }
    }
}

impl std::fmt::Debug for AfterCommitRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AfterCommitRunner").field("counts", &*self.counts.borrow()).finish_non_exhaustive()
    }
}

/// How the work of one row ended.
enum End {
    /// Done, or failed for good: the row is deleted.
    Delete,
    /// Run again later.
    Retry,
    /// The row is in the push batch: the drain deletes it.
    Batched,
    /// Nothing changed (a read failed, or the row is already in the push batch).
    Skip,
}

/// One row of `_mailproto_after_commit`.
#[derive(Debug, Clone)]
struct Pending {
    id: String,
    kind: String,
    message: String,
    mailbox: String,
    user: String,
    created_at: i64,
    attempts: i64,
}

impl AfterCommitRunner {
    /// Wakes the task after a commit. Nothing when the crash seam of the tests is on.
    pub fn wake(&self) {
        if !self.paused.load(Ordering::Relaxed) {
            self.wake.notify_one();
        }
    }

    /// True when the crash seam of the tests is on.
    #[must_use]
    pub fn paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Turns the crash seam on or off (feature `test-support`): when on, the task does not start and `wake` does nothing.
    #[cfg(feature = "test-support")]
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    /// The task of `inst`: at its start it runs the rows that remain (the push rows go into the batch again), then it
    /// runs the due rows at each wake, until `stop`. With `notifyBatch = 0s` it drains the push batch after each pass.
    pub fn start(inst: &Arc<MailInstance>, stop: watch::Receiver<bool>) -> JoinHandle<()> {
        ferrobase_spawn::spawn(run(Arc::clone(inst), stop))
    }

    /// Runs the due rows now, one pass (feature `test-support`). Gives the rows whose work ended or went into the batch.
    #[cfg(feature = "test-support")]
    pub async fn run_due(&self, inst: &Arc<MailInstance>) -> usize {
        pass(inst).await
    }

    /// What the runner did (feature `test-support`): a test waits on it.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn counts(&self) -> watch::Receiver<RunnerCounts> {
        self.counts.subscribe()
    }

    /// The answers of each `mailproto.delivered` call of this runner, in order (feature `test-support`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn delivered_calls(&self) -> Vec<Vec<RegistryAnswer>> {
        self.delivered.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Records the answers of one `mailproto.delivered` call (feature `test-support`; else nothing).
    fn note_delivered(&self, answers: &[RegistryAnswer]) {
        #[cfg(feature = "test-support")]
        self.delivered.lock().unwrap_or_else(PoisonError::into_inner).push(answers.to_vec());
        #[cfg(not(feature = "test-support"))]
        let _ = answers;
    }

    fn count(&self, change: impl FnOnce(&mut RunnerCounts)) {
        self.counts.send_modify(change);
    }
}

/// The loop of the task (see [`AfterCommitRunner::start`]).
async fn run(inst: Arc<MailInstance>, mut stop: watch::Receiver<bool>) {
    loop {
        // The task ends at the stop and does not wait for the pass: the rows of the pass stay and run at the next start.
        tokio::select! {
            _ = stop.wait_for(|stopped| *stopped) => return,
            _ = pass(&inst) => {}
        }
        if inst.settings.notify_batch.is_zero() {
            tokio::select! {
                _ = stop.wait_for(|stopped| *stopped) => return,
                _ = inst.push_batch.drain(&inst) => {}
            }
        }
        let wait = next_wait(&inst).await;
        tokio::select! {
            // A closed watch is a stop too: the instance that holds the sender is gone.
            _ = stop.wait_for(|stopped| *stopped) => return,
            () = inst.after_commit.wake.notified() => {}
            () = tokio::time::sleep(wait) => {}
        }
    }
}

/// The time to the first `next_at` of a row that is not a push row, at most [`CLOCK_CHECK`].
async fn next_wait(inst: &Arc<MailInstance>) -> Duration {
    let db = inst.cx.db().clone();
    let read =
        ferrobase_spawn::spawn_blocking(move || db.read(|conn| conn.query_row(READ_NEXT, [], |row| row.get::<_, i64>(0)).optional())).await;
    match read {
        Ok(Ok(Some(next))) => {
            let left = u64::try_from(next.saturating_sub(inst.cx.clock().now_ms())).unwrap_or(0);
            Duration::from_millis(left).min(CLOCK_CHECK)
        }
        _ => CLOCK_CHECK,
    }
}

/// One pass over the due rows: a page of [`PAGE`] rows at a time, after the last row of the page before, until no due
/// row is left. A row that is retried gets a later `next_at`, so the pass does not read it again.
async fn pass(inst: &Arc<MailInstance>) -> usize {
    let _gate = inst.after_commit.gate.lock().await;
    let now = inst.cx.clock().now_ms();
    let mut after = (i64::MIN, String::new());
    let mut ended = 0;
    loop {
        let Some(rows) = read_due(inst, now, after.clone()).await else { break };
        let full = rows.len() == PAGE;
        for pending in rows {
            after = (pending.created_at, pending.id.clone());
            if !matches!(run_row(inst, &pending, now).await, End::Skip) {
                ended += 1;
            }
        }
        if !full {
            break;
        }
    }
    inst.after_commit.count(|counts| counts.passes = counts.passes.saturating_add(1));
    ended
}

/// The due rows after `after` (`created_at`, `id`); `None` when there is none or the read failed (one `warn` line).
async fn read_due(inst: &Arc<MailInstance>, now: i64, (created, id): (i64, String)) -> Option<Vec<Pending>> {
    let db = inst.cx.db().clone();
    let limit = i64::try_from(PAGE).unwrap_or(i64::MAX);
    let read = ferrobase_spawn::spawn_blocking(move || {
        db.read(move |conn| {
            let mut statement = conn.prepare(READ_DUE)?;
            let rows = statement.query_map(rusqlite::params![now, created, id, limit], |row| {
                Ok(Pending {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    message: row.get(2)?,
                    mailbox: row.get(3)?,
                    user: row.get(4)?,
                    created_at: row.get(5)?,
                    attempts: row.get(6)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
    })
    .await;
    match read {
        Ok(Ok(rows)) if rows.is_empty() => None,
        Ok(Ok(rows)) => Some(rows),
        Ok(Err(error)) => {
            tracing::warn!(event = "mail_after_commit_failed", code = error.code(), "the due rows cannot be read");
            None
        }
        Err(_) => {
            tracing::warn!(event = "mail_after_commit_failed", code = "task_failed", "the due rows cannot be read");
            None
        }
    }
}

/// Runs the work of one row and ends it (delete, retry, batch).
async fn run_row(inst: &Arc<MailInstance>, pending: &Pending, now: i64) -> End {
    if pending.kind == KIND_PUSH && inst.push_batch.holds(&pending.id) {
        return End::Skip;
    }
    let index = match read_message(inst, &pending.message).await {
        Ok(index) => index,
        Err(code) => {
            tracing::warn!(
                event = "mail_after_commit_failed",
                kind = pending.kind.as_str(),
                id = pending.message.as_str(),
                code = code.as_str(),
                "a row of after-commit work cannot read its message"
            );
            return End::Skip;
        }
    };
    let end = match index {
        // A writer deleted the message: the work has no input, and the row goes with no call.
        None => End::Delete,
        Some(index) if pending.kind == KIND_DELIVERED => delivered(inst, pending, &index).await,
        Some(index) if pending.kind == KIND_PUSH => {
            let sender =
                text(&index, "from_name").filter(|name| !name.is_empty()).or_else(|| text(&index, "from_address")).unwrap_or_default();
            let subject = text(&index, "subject").unwrap_or_default();
            inst.push_batch.add(&pending.id, &pending.user, sender, subject, &pending.mailbox, &pending.message);
            End::Batched
        }
        Some(_) => hook(inst, pending).await,
    };
    finish(inst, pending, end, now).await
}

/// Ends a row: a delete, a retry (or a drop at the end of the retry window), or nothing.
async fn finish(inst: &Arc<MailInstance>, pending: &Pending, end: End, now: i64) -> End {
    let runner = &inst.after_commit;
    match end {
        End::Delete => {
            if delete_rows(inst, vec![pending.id.clone()]).await {
                runner.count(|counts| counts.done = counts.done.saturating_add(1));
            }
            End::Delete
        }
        End::Retry if now.saturating_sub(pending.created_at) > RETRY_WINDOW_MS => {
            tracing::warn!(
                event = "mail_after_commit_dropped",
                kind = pending.kind.as_str(),
                id = pending.message.as_str(),
                "a row of after-commit work was dropped after its retry window"
            );
            if delete_rows(inst, vec![pending.id.clone()]).await {
                runner.count(|counts| counts.dropped = counts.dropped.saturating_add(1));
            }
            End::Delete
        }
        End::Retry => {
            let attempts = pending.attempts.saturating_add(1);
            let next = now.saturating_add(retry_delay_ms(attempts));
            let (db, id) = (inst.cx.db().clone(), pending.id.clone());
            let written = ferrobase_spawn::spawn_blocking(move || {
                db.write(move |tx| {
                    tx.execute(RETRY_ROW, rusqlite::params![id, attempts, next])?;
                    Ok(())
                })
            })
            .await;
            if matches!(written, Ok(Ok(()))) {
                runner.count(|counts| counts.retried = counts.retried.saturating_add(1));
            } else {
                tracing::warn!(
                    event = "mail_after_commit_failed",
                    kind = pending.kind.as_str(),
                    id = pending.message.as_str(),
                    code = "retry_write",
                    "the retry of a row was not written"
                );
            }
            End::Retry
        }
        End::Batched => {
            runner.count(|counts| counts.batched = counts.batched.saturating_add(1));
            End::Batched
        }
        End::Skip => End::Skip,
    }
}

/// The time to the next run of a row after its `attempts`-th retry (ruling 24): 1, 5, 15, 30 min, then each hour.
fn retry_delay_ms(attempts: i64) -> i64 {
    const MINUTE: i64 = 60_000;
    match attempts {
        ..=1 => MINUTE,
        2 => 5 * MINUTE,
        3 => 15 * MINUTE,
        4 => 30 * MINUTE,
        _ => 60 * MINUTE,
    }
}

/// Deletes the rows `ids` in one write; false (one `warn` line) when the write failed: the rows then run again.
pub(crate) async fn delete_rows(inst: &Arc<MailInstance>, ids: Vec<String>) -> bool {
    if ids.is_empty() {
        return true;
    }
    let db = inst.cx.db().clone();
    let written = ferrobase_spawn::spawn_blocking(move || {
        db.write(move |tx| {
            for id in &ids {
                tx.execute(DELETE_ROW, [id])?;
            }
            Ok(())
        })
    })
    .await;
    let ok = matches!(written, Ok(Ok(())));
    if !ok {
        tracing::warn!(event = "mail_after_commit_failed", code = "delete", "rows of after-commit work were not deleted; they run again");
    }
    ok
}

/// The index row of `message` (a whole row, ruling 30); `None` when it is gone; `Err` with a code when the read failed.
async fn read_message(inst: &Arc<MailInstance>, message: &str) -> Result<Option<ferrobase_data::Row>, String> {
    let Some(data) = inst.cx.system() else { return Err("no_data".to_string()) };
    let id = message.to_string();
    match ferrobase_spawn::spawn_blocking(move || data.get(MESSAGES, &id)).await {
        Ok(Ok(row)) => Ok(row),
        Ok(Err(error)) => Err(error.code().to_string()),
        Err(_) => Err("task_failed".to_string()),
    }
}

/// The `mailproto.delivered` call of a row (spec 23.2): the worst outcome of its entries. A busy or unavailable entry,
/// or no pool, runs the row again; a failed entry writes one `warn` line `mail_delivered_failed` with its package and
/// code, and the row is deleted.
async fn delivered(inst: &Arc<MailInstance>, pending: &Pending, index: &ferrobase_data::Row) -> End {
    let Some(pool) = inst.cx.pool() else { return End::Retry };
    let Some(data) = inst.cx.system() else { return End::Retry };
    let mailbox = pending.mailbox.clone();
    let users = match ferrobase_spawn::spawn_blocking(move || mailbox_users(&data, &mailbox)).await {
        Ok(Ok(users)) => users.into_iter().map(|(user, _)| user).collect::<Vec<_>>(),
        _ => return End::Retry,
    };
    let input = serde_json::json!({
        "message": pending.message,
        "mailbox": pending.mailbox,
        "thread": text(index, "thread").unwrap_or_default(),
        "users": users,
        "verdict": text(index, "verdict").unwrap_or_default(),
    });
    // Withheld: an entry reads the message, and its throw can copy the text of the message into the log line of the
    // pool (security C50).
    let answers = match pool.call_registry_withheld(crate::DELIVERED.name, &input, None).await {
        Ok(answers) => answers,
        Err(error) => {
            tracing::warn!(
                event = "mail_delivered_failed",
                id = pending.message.as_str(),
                code = error.code(),
                "the delivered registry cannot be called"
            );
            return End::Delete;
        }
    };
    inst.after_commit.note_delivered(&answers);
    let mut retry = false;
    for answer in &answers {
        match &answer.outcome {
            EntryOutcome::Answered(_) => {}
            EntryOutcome::Busy | EntryOutcome::Unavailable => retry = true,
            outcome => {
                tracing::warn!(
                    event = "mail_delivered_failed",
                    package = %answer.package,
                    id = pending.message.as_str(),
                    code = outcome.code().unwrap_or("registry_entry_failed"),
                    "an entry of mailproto.delivered failed"
                );
            }
        }
    }
    if retry { End::Retry } else { End::Delete }
}

/// The call of the hook of the row's kind. No hook of the kind (a hook of a later build) runs the row again, so it is
/// dropped at the end of the retry window. A panic of the hook is caught: one `warn` line `mail_hook_failed`.
async fn hook(inst: &Arc<MailInstance>, pending: &Pending) -> End {
    let Some(hook) = inst.after_commit_hooks.iter().find(|hook| hook.kind() == pending.kind).cloned() else {
        return End::Retry;
    };
    let (owner, message) = (Arc::clone(inst), pending.message.clone());
    let called = ferrobase_spawn::spawn(async move { hook.run(&owner, &message).await }).await;
    let code = match called {
        Ok(Ok(())) => return End::Delete,
        Ok(Err(HookError::Retry)) => return End::Retry,
        Ok(Err(HookError::Permanent)) => "permanent",
        Err(_) => "panic",
    };
    tracing::warn!(
        event = "mail_hook_failed",
        kind = pending.kind.as_str(),
        id = pending.message.as_str(),
        code,
        "an after-commit hook failed"
    );
    End::Delete
}
