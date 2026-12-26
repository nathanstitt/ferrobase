//! The push batch (spec 22.2, plan mail-3 ruling 23): the new-mail entries of each user, sent as one push at each drain.
//!
//! Each entry has its `_mailproto_after_commit` row of kind `push` (ruling 24); the runner adds the entry from the row
//! and parks the row (no later pass reads it), and the drain deletes the rows of the entries that it sent or dropped,
//! after the push call. The ids of the rows that the batch or a drain holds are in one set, under the lock of the
//! entries, so an add never puts back the entry of a row that a drain took. A crash between the push
//! call and the delete sends that push again (at least once). At most [`MAX_TEXT_ENTRIES`] entries of a user keep their
//! sender and subject; more entries count only (security C27).
//!
//! At the drain, an entry whose message's one state row is no longer in the inbox of the mailbox, is `seen`, or is gone,
//! is dropped. An entry of a user who is no longer a push user of the mailbox (not a member, a guest, deleted, or
//! `profiles.notify` not `all`) is dropped too. The title and body of a push hold the sender and the subject (spec 22.2); no log line holds them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use ferrobase_data::{Expr, Row, Value};
use ferrobase_js::push::AppPushTarget;
use ferrobase_packages::package_data::{DataError, PackageData};
use ferrobase_packages::package_handles::PushRequest;
use tokio::sync::watch;

use crate::after_commit::{AbortOnDrop, copy_users, delete_rows};
use crate::instance::MailInstance;
use crate::rows::{FOLDERS, MESSAGES, STATES, eq, text};

/// The most entries of one user that keep their sender and subject.
pub const MAX_TEXT_ENTRIES: usize = 100;

/// The collapse key of each push of new mail.
pub const COLLAPSE_KEY: &str = "mail";

/// The hold of the rows of a drain whose delete failed: 1 min, the first retry delay of the runner.
const DELETE_HOLD_MS: i64 = 60_000;

/// One entry of a user.
#[derive(Clone)]
struct Entry {
    /// The id of its `push` row.
    row: String,
    mailbox: String,
    message: String,
    /// The sender name (else address) and the subject; `None` above [`MAX_TEXT_ENTRIES`].
    text: Option<(String, String)>,
}

/// No sender and no subject (security C50): a `{:?}` can reach a log line.
impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Entry")
            .field("row", &self.row)
            .field("mailbox", &self.mailbox)
            .field("message", &self.message)
            .field("text", &self.text.is_some())
            .finish()
    }
}

/// The entries of each user, and the ids of the rows that the batch or a drain holds, under one lock: an add, a hold
/// check and the take of a drain see the same state.
#[derive(Default)]
struct Held {
    users: BTreeMap<String, Vec<Entry>>,
    /// The number of entries of each user in `users` that keep their text (at most [`MAX_TEXT_ENTRIES`]).
    texts: BTreeMap<String, usize>,
    /// The rows of the entries in `users`, and of the entries that a drain took and did not delete yet.
    rows: BTreeSet<String>,
}

/// The entries of each user, and the rows that a drain holds now.
#[derive(Default)]
pub struct PushBatch {
    held: Mutex<Held>,
    /// The pause point of each drain after its take (feature `test-support`).
    #[cfg(feature = "test-support")]
    pause: Mutex<Option<Arc<DrainPause>>>,
    /// The push calls of all drains that the push service answered (feature `test-support`): a test waits on it.
    #[cfg(feature = "test-support")]
    pushed: watch::Sender<u64>,
}

/// A pause point of the drains of a batch (feature `test-support`): each drain counts itself in `entered` after its
/// take, then waits for `release`.
#[cfg(feature = "test-support")]
#[derive(Debug)]
pub struct DrainPause {
    entered: watch::Sender<usize>,
    release: tokio::sync::Notify,
}

#[cfg(feature = "test-support")]
impl DrainPause {
    /// The number of drains that reached the pause point.
    #[must_use]
    pub fn entered(&self) -> watch::Receiver<usize> {
        self.entered.subscribe()
    }

    /// Lets one drain at the pause point go on.
    pub fn release(&self) {
        self.release.notify_one();
    }
}

/// Gives the taken entries back when the drain does not reach its end: its future was dropped (the stop) or a part of
/// it failed. Their ids are still in `rows`.
struct DrainGuard<'a> {
    batch: &'a PushBatch,
    kept: Option<Taken>,
}

impl Drop for DrainGuard<'_> {
    fn drop(&mut self) {
        if let Some(kept) = self.kept.take() {
            self.batch.give_back(kept);
        }
    }
}

/// Counts only: no sender and no subject (security C50).
impl std::fmt::Debug for PushBatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let held = self.lock();
        f.debug_struct("PushBatch")
            .field("users", &held.users.len())
            .field("entries", &held.users.values().map(Vec::len).sum::<usize>())
            .field("rows", &held.rows.len())
            .finish()
    }
}

/// What the drain decided for one user: the kept entries (in order of their add).
struct Decided {
    user: String,
    kept: Vec<Entry>,
    /// For one kept entry with no text: the sender and subject read from its index row.
    single: Option<(String, String)>,
}

impl PushBatch {
    fn lock(&self) -> std::sync::MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds the entry of the row `row` for `user`. A row that the batch or a drain holds already changes nothing.
    pub fn add(&self, row: &str, user: &str, sender: &str, subject: &str, mailbox: &str, message: &str) {
        let mut guard = self.lock();
        let held = &mut *guard;
        if !held.rows.insert(row.to_string()) {
            return;
        }
        let texts = held.texts.entry(user.to_string()).or_default();
        let with_text = *texts < MAX_TEXT_ENTRIES;
        if with_text {
            *texts += 1;
        }
        held.users.entry(user.to_string()).or_default().push(Entry {
            row: row.to_string(),
            mailbox: mailbox.to_string(),
            message: message.to_string(),
            text: with_text.then(|| (sender.to_string(), subject.to_string())),
        });
    }

    /// True when the batch or a drain holds the row `row`.
    #[must_use]
    pub fn holds(&self, row: &str) -> bool {
        self.lock().rows.contains(row)
    }

    /// The number of entries of `user` (feature `test-support`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn pending(&self, user: &str) -> usize {
        self.lock().users.get(user).map_or(0, Vec::len)
    }

    /// The number of entries of `user` that keep their text (feature `test-support`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn texts(&self, user: &str) -> usize {
        self.lock().users.get(user).map_or(0, |entries| entries.iter().filter(|entry| entry.text.is_some()).count())
    }

    /// Sends one push to each user whose kept entries are not empty, then deletes the rows of each entry that it took
    /// (sent or dropped). Gives the number of push calls that the push service answered without a refusal (a user with
    /// no device is one, with `sent == 0`). A refusal writes one `warn` line `mail_push_failed` with its code. When the
    /// reads fail, the entries go back into the batch. When the delete fails, the runner holds the rows (they are parked
    /// or held, so no pass adds them again before the next start or the end of the hold).
    pub async fn drain(&self, inst: &Arc<MailInstance>) -> usize {
        // The rows stay in `rows` while the drain runs: a pass that reads one of them does not add it again.
        let taken = {
            let mut held = self.lock();
            held.texts.clear();
            std::mem::take(&mut held.users)
        };
        if taken.is_empty() {
            return 0;
        }
        let rows: Vec<String> = taken.values().flatten().map(|entry| entry.row.clone()).collect();
        // Until the delete ends, a drain that stops gives its entries back (a push can then go again: at least once).
        let mut guard = DrainGuard { batch: self, kept: Some(taken.clone()) };
        #[cfg(feature = "test-support")]
        self.pause_point().await;
        let Some(data) = inst.cx.system() else { return 0 };
        let decided = match ferrobase_spawn::spawn_blocking(move || decide(&data, taken)).await {
            Ok(Ok(decided)) => decided,
            Ok(Err(code)) => {
                tracing::warn!(event = "mail_push_failed", code = code.as_str(), "the state rows of the push batch cannot be read");
                return 0;
            }
            Err(_) => {
                tracing::warn!(event = "mail_push_failed", code = "task_failed", "the state rows of the push batch cannot be read");
                return 0;
            }
        };
        let mut sent = 0;
        for user in decided {
            let Some(request) = request_of(&user) else { continue };
            let Some(push) = inst.cx.push().cloned() else {
                tracing::debug!(event = "mail_push_skipped", code = "no_push", "the context has no push service");
                continue;
            };
            // Its own task, so a panic of the push service is caught; the guard ends the task when the drain stops.
            let task = ferrobase_spawn::spawn(async move { push.send(request).await });
            let _abort = AbortOnDrop(task.abort_handle());
            match task.await {
                Ok(Ok(_)) => sent += 1,
                Ok(Err(refusal)) => tracing::warn!(
                    event = "mail_push_failed",
                    code = refusal.code,
                    user = user.user.as_str(),
                    "a push of new mail was refused"
                ),
                Err(_) => {
                    tracing::warn!(
                        event = "mail_push_failed",
                        code = "task_failed",
                        user = user.user.as_str(),
                        "a push of new mail failed"
                    );
                }
            }
        }
        // A failed delete leaves the rows: the next start loads them again (at least once). Until then the runner holds
        // them, so a row whose park failed too is not added again at once.
        let deleted = delete_rows(inst, rows.clone()).await;
        guard.kept = None;
        if !deleted {
            let now = inst.cx.clock().now_ms();
            inst.after_commit.hold(&rows, now.saturating_add(DELETE_HOLD_MS));
        }
        let mut held = self.lock();
        for row in &rows {
            held.rows.remove(row);
        }
        drop(held);
        #[cfg(feature = "test-support")]
        self.pushed.send_modify(|pushed| *pushed = pushed.saturating_add(u64::try_from(sent).unwrap_or(u64::MAX)));
        sent
    }

    /// The push calls of all drains that the push service answered, as a watch (feature `test-support`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn pushed(&self) -> watch::Receiver<u64> {
        self.pushed.subscribe()
    }

    /// Puts `taken` back into the batch, before the entries that came after the take (a drain that did not end). Its
    /// rows are still in `rows`. After the join, only the first [`MAX_TEXT_ENTRIES`] entries of a user with text keep
    /// it (security C27): the adds after the take counted their text from 0.
    fn give_back(&self, taken: Taken) {
        let mut guard = self.lock();
        let held = &mut *guard;
        for (user, mut entries) in taken {
            let list = held.users.entry(user.clone()).or_default();
            entries.append(list);
            let mut texts = 0;
            for entry in &mut entries {
                if entry.text.is_some() {
                    if texts < MAX_TEXT_ENTRIES {
                        texts += 1;
                    } else {
                        entry.text = None;
                    }
                }
            }
            *list = entries;
            held.texts.insert(user, texts);
        }
    }

    /// Sets the pause point of each later drain (feature `test-support`).
    #[cfg(feature = "test-support")]
    pub fn pause_drains(&self) -> Arc<DrainPause> {
        let pause = Arc::new(DrainPause { entered: watch::Sender::new(0), release: tokio::sync::Notify::new() });
        *self.pause.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&pause));
        pause
    }

    /// Ends the pause point of later drains (feature `test-support`).
    #[cfg(feature = "test-support")]
    pub fn resume_drains(&self) {
        *self.pause.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The pause point of a drain after its take (feature `test-support`).
    #[cfg(feature = "test-support")]
    async fn pause_point(&self) {
        let pause = self.pause.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(pause) = pause {
            pause.entered.send_modify(|entered| *entered += 1);
            pause.release.notified().await;
        }
    }
}

/// The push of one user: `None` when no entry is kept.
fn request_of(decided: &Decided) -> Option<PushRequest> {
    let newest = decided.kept.last()?;
    let (title, body) = match decided.kept.as_slice() {
        [one] => {
            let (sender, subject) = one.text.clone().or_else(|| decided.single.clone()).unwrap_or_default();
            (format!("New mail from {sender}"), Some(subject))
        }
        kept => (format!("{} new messages", kept.len()), None),
    };
    let data = BTreeMap::from([("mailbox".to_string(), newest.mailbox.clone()), ("message".to_string(), newest.message.clone())]);
    Some(PushRequest {
        target: AppPushTarget::Users(vec![decided.user.clone()]),
        title: Some(title),
        body,
        data,
        badge: None,
        sound: None,
        collapse_key: Some(COLLAPSE_KEY.to_string()),
        tag: None,
        ttl_seconds: None,
    })
}

/// The entries that a drain took, by user.
type Taken = BTreeMap<String, Vec<Entry>>;

/// Blocking. Decides the kept entries of `taken`; on a read error gives the code (the guard of the drain gives the
/// entries back).
fn decide(data: &PackageData, taken: Taken) -> Result<Vec<Decided>, String> {
    decide_rows(data, &taken).map_err(|error| error.code().to_string())
}

/// Blocking. The kept entries of each user of `taken`: the one state row of each message is read one time. The push
/// users of each mailbox are read again (C-I1 of the final review): an entry of a user who is no longer a member, who
/// is a guest or deleted now, or whose `profiles.notify` is no longer `all`, is dropped.
fn decide_rows(data: &PackageData, taken: &Taken) -> Result<Vec<Decided>, DataError> {
    let mut inboxes: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut push_users: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut live: BTreeMap<String, bool> = BTreeMap::new();
    let mut out = Vec::with_capacity(taken.len());
    for (user, entries) in taken {
        let mut kept = Vec::new();
        for entry in entries {
            if !push_users.contains_key(&entry.mailbox) {
                let (_, push) = copy_users(data, &entry.mailbox)?;
                push_users.insert(entry.mailbox.clone(), push.into_iter().collect());
            }
            if !push_users.get(&entry.mailbox).is_some_and(|push| push.contains(user)) {
                continue;
            }
            if !inboxes.contains_key(&entry.mailbox) {
                inboxes.insert(entry.mailbox.clone(), inbox_of(data, &entry.mailbox)?);
            }
            let inbox = inboxes.get(&entry.mailbox).cloned().flatten();
            let unread = match live.get(&entry.message) {
                Some(unread) => *unread,
                None => {
                    let unread = unread_in_inbox(data, &entry.message, inbox.as_deref())?;
                    live.insert(entry.message.clone(), unread);
                    unread
                }
            };
            if unread {
                kept.push(entry.clone());
            }
        }
        let single = match kept.as_slice() {
            [one] if one.text.is_none() => data.get(MESSAGES, &one.message)?.map(|row| sender_and_subject(&row)),
            _ => None,
        };
        out.push(Decided { user: user.clone(), kept, single });
    }
    Ok(out)
}

/// The id of the inbox folder of `mailbox`.
fn inbox_of(data: &PackageData, mailbox: &str) -> Result<Option<String>, DataError> {
    let filter = Expr::And(vec![eq("mailbox", mailbox), eq("special", "inbox")]);
    let rows = data.find(FOLDERS, Some(&filter), &[], Some(1))?;
    Ok(rows.first().and_then(|row| text(row, "id")).map(str::to_string))
}

/// True when the one state row of `message` is in the folder `inbox` and not `seen`.
fn unread_in_inbox(data: &PackageData, message: &str, inbox: Option<&str>) -> Result<bool, DataError> {
    let Some(inbox) = inbox else { return Ok(false) };
    let rows = data.find(STATES, Some(&eq("message", message)), &[], Some(1))?;
    Ok(rows.first().is_some_and(|state| text(state, "folder") == Some(inbox) && state.get("seen") != Some(&Value::Bool(true))))
}

/// The sender name (else address) and the subject of an index row.
fn sender_and_subject(row: &Row) -> (String, String) {
    let sender = text(row, "from_name").filter(|name| !name.is_empty()).or_else(|| text(row, "from_address")).unwrap_or_default();
    (sender.to_string(), text(row, "subject").unwrap_or_default().to_string())
}

/// The drain task of the instance (ruling 23): a drain each `notifyBatch`, until `stop`. With `notifyBatch = 0s` the
/// runner drains after each pass, and this task only waits for the stop (no zero timer: a zero interval panics).
pub(crate) async fn run_drain(inst: Arc<MailInstance>, mut stop: watch::Receiver<bool>) {
    let every = inst.settings.notify_batch;
    if every.is_zero() {
        let _ = stop.wait_for(|stopped| *stopped).await;
        return;
    }
    loop {
        tokio::select! {
            // A closed watch is a stop too.
            _ = stop.wait_for(|stopped| *stopped) => return,
            () = tokio::time::sleep(every) => {}
        }
        // M3 of the final review: a stop also ends a drain that runs (a slow push service); its guard gives the
        // entries back, and their rows stay for the next start.
        tokio::select! {
            _ = stop.wait_for(|stopped| *stopped) => return,
            _ = inst.push_batch.drain(&inst) => {}
        }
    }
}
