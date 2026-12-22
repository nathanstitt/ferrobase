//! The state rows of the members of a mailbox (spec 15.5, ruling 6 of the plan): a user who becomes a member gets a state
//! row for each message of the mailbox, and a user who stops being a member loses the state rows of the mailbox, in
//! batches of [`ROWS_PER_BATCH`] rows, as tinycld does (`mail/server/member_backfill.go`).
//!
//! The run reads the membership again before each batch (security T8a): a member who is removed during a run gets no row
//! of a later batch, and loses the rows of the earlier batches when the run comes to them again.
//!
//! Each write is a `system()` write: the state rows are derived from the membership that the run read just before the
//! batch (the users of [`mailbox_users`], which leaves out guests), so no user rule applies. A new row is a read row: a
//! new member does not get the old mail of the mailbox as unread (as tinycld).

use std::collections::{BTreeMap, BTreeSet};

use ferrobase_data::{Expr, Row, Scalar, Value};
use ferrobase_packages::package_data::{DataError, DataOp, PackageData};

use crate::folders::{SpecialIds, ensure_special};
use crate::ids::RowIds;
use crate::members::mailbox_users;
use crate::model::{Direction, SpecialFolder, Verdict};
use crate::rows::{MESSAGES, STATES, by_id, eq, field, find_all, find_in, int, text};
use crate::store::deliver::{MAX_RETRIES, row_of, special_id, version_of};
use crate::threads::{Summary, thread_state_op};

/// The most state rows (new and deleted) of one batch.
pub const ROWS_PER_BATCH: usize = 500;

/// The most message rows of one read. A message row holds its search text, so a read of a whole page at one time could
/// hold a large amount of memory.
const MESSAGE_READ: usize = 100;

/// What one run did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackfillCount {
    /// The state rows that the run added.
    pub added: usize,
    /// The state rows that the run deleted.
    pub removed: usize,
    /// The batches that the run wrote.
    pub batches: usize,
}

/// The fields of a message that the run uses.
#[derive(Debug, Clone)]
struct MessageInfo {
    id: String,
    thread: String,
    received_at: i64,
    direction: Option<Direction>,
    verdict: Option<Verdict>,
    sent_by: Option<String>,
}

impl MessageInfo {
    /// The fields of `row`; `None` for a row with no id, thread or time.
    fn of(row: &Row) -> Option<MessageInfo> {
        Some(MessageInfo {
            id: text(row, "id")?.to_string(),
            thread: text(row, "thread")?.to_string(),
            received_at: int(row, "received_at")?,
            direction: text(row, "direction").and_then(Direction::parse),
            verdict: text(row, "verdict").and_then(Verdict::parse),
            sent_by: text(row, "sent_by").map(str::to_string),
        })
    }

    /// The folder of the state row of `user`, as a delivery gives it (spec 15.2): the inbox, or the junk folder for the
    /// verdict `junk`; the sent folder for a sent copy. A draft gets a row only for its writer. `None`: no row.
    fn folder_for(&self, user: &str) -> Option<SpecialFolder> {
        match self.direction? {
            Direction::In if self.verdict == Some(Verdict::Junk) => Some(SpecialFolder::Junk),
            Direction::In => Some(SpecialFolder::Inbox),
            Direction::Out => Some(SpecialFolder::Sent),
            Direction::Draft => (self.sent_by.as_deref() == Some(user)).then_some(SpecialFolder::Drafts),
        }
    }
}

/// One page of messages: at most [`ROWS_PER_BATCH`] messages in id order after the cursor.
struct Page {
    messages: Vec<MessageInfo>,
    /// The id of the last row that the page read.
    last: Option<String>,
    /// The mailbox can have messages after the page.
    more: bool,
}

/// The messages of `mailbox` after the id `after`, in id order, read [`MESSAGE_READ`] rows at a time.
fn message_page(data: &PackageData, mailbox: &str, after: Option<&str>) -> Result<Page, DataError> {
    let mut page = Page { messages: Vec::new(), last: after.map(str::to_string), more: true };
    while page.messages.len() < ROWS_PER_BATCH {
        let mut filter = vec![eq("mailbox", mailbox)];
        filter.extend(page.last.as_deref().map(|last| Expr::Gt(field("id"), Box::new(Expr::Value(Scalar::Text(last.to_string()))))));
        let limit = MESSAGE_READ.min(ROWS_PER_BATCH - page.messages.len());
        let rows = data.find(MESSAGES, Some(&Expr::And(filter)), &by_id(), Some(limit))?;
        page.more = rows.len() == limit;
        if let Some(last) = rows.last().and_then(|row| text(row, "id")) {
            page.last = Some(last.to_string());
        }
        page.messages.extend(rows.iter().filter_map(MessageInfo::of));
        if !page.more {
            break;
        }
    }
    Ok(page)
}

/// A state row to add.
struct Add<'a> {
    message: &'a MessageInfo,
    user: String,
    folder: SpecialFolder,
}

/// The work of a page for the members `members`: the state rows to add and the stored state rows to delete.
struct Work<'a> {
    adds: Vec<Add<'a>>,
    removes: Vec<Row>,
}

impl<'a> Work<'a> {
    /// Each missing row of a member, and each stored row of a user who is not a member.
    fn of(messages: &'a [MessageInfo], members: &BTreeSet<String>, states: Vec<Row>) -> Work<'a> {
        let held: BTreeSet<(String, String)> =
            states.iter().filter_map(|state| Some((text(state, "message")?.to_string(), text(state, "user")?.to_string()))).collect();
        let mut adds = Vec::new();
        for message in messages {
            for user in members {
                if held.contains(&(message.id.clone(), user.clone())) {
                    continue;
                }
                if let Some(folder) = message.folder_for(user) {
                    adds.push(Add { message, user: user.clone(), folder });
                }
            }
        }
        let removes = states
            .into_iter()
            .filter(|state| text(state, "id").is_some() && text(state, "thread").is_some())
            .filter(|state| text(state, "user").is_some_and(|user| !members.contains(user)))
            .collect();
        Work { adds, removes }
    }

    /// At most [`ROWS_PER_BATCH`] rows: the deletes first, then the adds.
    fn cut(mut self) -> Work<'a> {
        self.removes.truncate(ROWS_PER_BATCH);
        self.adds.truncate(ROWS_PER_BATCH - self.removes.len());
        self
    }

    fn is_empty(&self) -> bool {
        self.adds.is_empty() && self.removes.is_empty()
    }
}

/// The changes of one (user, thread) in a batch: the new rows (folder id and time) and the ids of the deleted rows.
#[derive(Default)]
struct Touched {
    added: Vec<(String, i64)>,
    removed: BTreeSet<String>,
}

/// The writes of one batch: the deletes, the inserts, and the `thread_states` row of each touched (user, thread),
/// computed again from the stored rows with the changes of the batch (spec 15.4: a change by the package updates the
/// summary in the same transaction).
fn batch_ops(
    data: &PackageData,
    ids: &dyn RowIds,
    mailbox: &str,
    work: &Work<'_>,
    folders: &mut BTreeMap<String, SpecialIds>,
) -> Result<Vec<DataOp>, DataError> {
    let mut ops = Vec::new();
    let mut touched: BTreeMap<(String, String), Touched> = BTreeMap::new();
    for state in &work.removes {
        let (Some(id), Some(user), Some(thread)) = (text(state, "id"), text(state, "user"), text(state, "thread")) else { continue };
        ops.push(DataOp::Delete { collection: STATES.to_string(), id: id.to_string(), version: version_of(state)? });
        touched.entry((user.to_string(), thread.to_string())).or_default().removed.insert(id.to_string());
    }
    for add in &work.adds {
        let special = match folders.get(&add.user) {
            Some(special) => special.clone(),
            None => {
                let made = ensure_special(data, ids, &add.user, mailbox)?;
                folders.insert(add.user.clone(), made.clone());
                made
            }
        };
        let folder = special_id(&special, add.folder).to_string();
        ops.push(DataOp::Insert {
            collection: STATES.to_string(),
            row: row_of(vec![
                ("id", Value::Text(ids.new_id()?)),
                ("message", Value::Text(add.message.id.clone())),
                ("user", Value::Text(add.user.clone())),
                ("mailbox", Value::Text(mailbox.to_string())),
                ("thread", Value::Text(add.message.thread.clone())),
                ("folder", Value::Text(folder.clone())),
                ("user_mailbox", Value::Text(format!("{}:{mailbox}", add.user))),
                ("seen", Value::Bool(true)),
                ("flagged", Value::Bool(false)),
                ("received_at", Value::Int(add.message.received_at)),
            ]),
        });
        touched.entry((add.user.clone(), add.message.thread.clone())).or_default().added.push((folder, add.message.received_at));
    }
    for ((user, thread), changes) in &touched {
        let mut summary = Summary::default();
        for state in find_all(data, STATES, Expr::And(vec![eq("user", user), eq("thread", thread)]))? {
            if !text(&state, "id").is_some_and(|id| changes.removed.contains(id)) {
                summary.add_row(&state);
            }
        }
        for (folder, received_at) in &changes.added {
            summary.add(true, false, Some(*received_at), folder);
        }
        ops.extend(thread_state_op(data, Some(ids), (thread, user, mailbox), &summary)?);
    }
    Ok(ops)
}

/// The run of one page: batches until the page has no work. `between` gets the number of batches written so far before
/// each read of the membership; `false` stops the run. It gives `false` when the run stopped.
fn fill_page(
    data: &PackageData,
    ids: &dyn RowIds,
    mailbox: &str,
    messages: &[MessageInfo],
    count: &mut BackfillCount,
    between: &mut dyn FnMut(usize) -> bool,
) -> Result<bool, DataError> {
    let message_ids: Vec<String> = messages.iter().map(|message| message.id.clone()).collect();
    let mut folders = BTreeMap::new();
    let mut failed = 0;
    loop {
        if !between(count.batches) {
            return Ok(false);
        }
        // Security T8a: the membership is read again before each batch, so a member who is removed during the run gets
        // no row of this batch.
        let members: BTreeSet<String> = mailbox_users(data, mailbox)?.into_iter().map(|(user, _)| user).collect();
        let states = find_in(data, STATES, "message", &message_ids)?;
        let work = Work::of(messages, &members, states).cut();
        if work.is_empty() {
            return Ok(true);
        }
        let ops = batch_ops(data, ids, mailbox, &work, &mut folders)?;
        // A system() write: the rows follow the membership that was read just above (see the module text).
        match data.batch(ops) {
            Ok(_) => {
                count.batches += 1;
                count.added += work.adds.len();
                count.removed += work.removes.len();
                failed = 0;
            }
            // A delivery or a user's change wrote a row of the batch at the same time: read all again.
            Err(DataError::Stale | DataError::Conflict) if failed < MAX_RETRIES => {
                failed += 1;
                folders.clear();
            }
            Err(error) => {
                tracing::warn!(event = "mail_backfill_failed", code = error.code(), id = mailbox, "a backfill batch was not written");
                return Err(error);
            }
        }
    }
}

/// The run of [`backfill_mailbox`], with `between` before each batch: see [`fill_page`].
pub(crate) fn backfill_until(
    data: &PackageData,
    ids: &dyn RowIds,
    mailbox: &str,
    between: &mut dyn FnMut(usize) -> bool,
) -> Result<BackfillCount, DataError> {
    let mut count = BackfillCount::default();
    let mut after: Option<String> = None;
    loop {
        let page = message_page(data, mailbox, after.as_deref())?;
        if !fill_page(data, ids, mailbox, &page.messages, &mut count, between)? {
            return Ok(count);
        }
        if !page.more {
            return Ok(count);
        }
        after = page.last;
    }
}

/// Blocking. Gives each member of `mailbox` (direct or through a group, not a guest) a state row for each message of the
/// mailbox that it has none for, and deletes each state row of the mailbox whose user is not a member, in batches of at
/// most [`ROWS_PER_BATCH`] rows. Each batch also writes the `thread_states` rows of the (user, thread) pairs that it
/// touched. The membership is read again before each batch. A new row is read (`seen`), in the folder that a delivery
/// gives (the inbox, junk for the verdict `junk`, sent for a sent copy); a draft gets a row only for its writer. New ids
/// come from `ids`.
///
/// `data` is a `system()` handle (see the module text).
///
/// # Errors
/// The read and write errors of `data`; `Stale` or `Conflict` when a batch loses more than [`MAX_RETRIES`] tries in a
/// row to other writers; the errors of `ids`.
pub fn backfill_mailbox(data: &PackageData, ids: &dyn RowIds, mailbox: &str) -> Result<BackfillCount, DataError> {
    backfill_until(data, ids, mailbox, &mut |_| true)
}

/// [`backfill_mailbox`] with a test seam (feature `test-support`): `hook` gets the number of batches written so far
/// before each read of the membership, so a test can change the membership between two batches.
///
/// # Errors
/// As [`backfill_mailbox`].
#[cfg(feature = "test-support")]
pub fn backfill_mailbox_with_hook(
    data: &PackageData,
    ids: &dyn RowIds,
    mailbox: &str,
    hook: &mut dyn FnMut(usize),
) -> Result<BackfillCount, DataError> {
    backfill_until(data, ids, mailbox, &mut |batches| {
        hook(batches);
        true
    })
}
