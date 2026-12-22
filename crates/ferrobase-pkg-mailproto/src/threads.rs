//! The thread summaries of a mailbox (spec 15.4, ruling 8 of the spec): the `thread_states` row of a thread is derived
//! from the shared `states` rows of that thread, and is always computed again from them, never changed by a delta. A
//! draft has no thread, so it is in no summary.
//!
//! Only the server writes `thread_states`, so each caller gives a `system()` handle: the rows are derived from `states`
//! rows that the rules of `states` already let in, so a write of them skips no user decision.

use std::collections::{BTreeMap, BTreeSet};

use ferrobase_data::{Row, Value};
use ferrobase_packages::package_data::{DataError, DataOp, PackageData};

use crate::ids::RowIds;
use crate::model::SpecialFolder;
use crate::rows::{FOLDERS, STATES, THREAD_STATES, THREADS, each_page, eq, find_all, find_in, int, text};
use crate::store::deliver::{MAX_RETRIES, row_of, version_of};

/// The most threads of one write.
pub const THREADS_PER_BATCH: usize = 500;

/// The summary of the state rows of one thread (spec 15.4).
#[derive(Debug, Default)]
pub(crate) struct Summary {
    unread: i64,
    total: i64,
    flagged: i64,
    latest_at: Option<i64>,
    /// The ids of the folders that hold the rows.
    folders: BTreeSet<String>,
}

impl Summary {
    /// Adds one state row: its flags, its time and the id of its folder.
    pub(crate) fn add(&mut self, seen: bool, flagged: bool, received_at: Option<i64>, folder: &str) {
        self.total += 1;
        self.unread += i64::from(!seen);
        self.flagged += i64::from(flagged);
        self.latest_at = self.latest_at.max(received_at);
        self.folders.insert(folder.to_string());
    }

    /// Adds a stored state row.
    pub(crate) fn add_row(&mut self, state: &Row) {
        let flag = |name: &str| state.get(name) == Some(&Value::Bool(true));
        self.add(flag("seen"), flag("flagged"), int(state, "received_at"), text(state, "folder").unwrap_or_default());
    }

    /// The fields of the `thread_states` row: `folders` names the special folders that hold the rows, in the order of
    /// the spec; a folder that is not special adds no name.
    fn fields(&self, specials: &BTreeMap<String, SpecialFolder>) -> Row {
        let held: BTreeSet<&str> = self.folders.iter().filter_map(|id| specials.get(id)).map(|special| special.as_str()).collect();
        let folders: Vec<&str> = SpecialFolder::ALL.iter().map(|special| special.as_str()).filter(|name| held.contains(name)).collect();
        row_of(vec![
            ("unread", Value::Int(self.unread)),
            ("total", Value::Int(self.total)),
            ("flagged", Value::Int(self.flagged)),
            ("latest_at", self.latest_at.map_or(Value::Null, Value::Int)),
            ("folders", Value::Text(folders.join(" "))),
        ])
    }
}

/// The special of each folder of `ids` that is special.
fn specials_of(data: &PackageData, ids: &BTreeSet<String>) -> Result<BTreeMap<String, SpecialFolder>, DataError> {
    let ids: Vec<String> = ids.iter().cloned().collect();
    Ok(find_in(data, FOLDERS, "id", &ids)?
        .iter()
        .filter_map(|row| Some((text(row, "id")?.to_string(), text(row, "special").and_then(SpecialFolder::parse)?)))
        .collect())
}

/// Whether `stored` already holds each field of `set`.
fn holds(stored: &Row, set: &Row) -> bool {
    set.iter().all(|(name, value)| stored.get(name).unwrap_or(&Value::Null) == value)
}

/// The summary of the stored state rows of `thread`, less the row of the message `without` (a delete in the same
/// batch).
pub(crate) fn summary_of(data: &PackageData, thread: &str, without: Option<&str>) -> Result<Summary, DataError> {
    let mut summary = Summary::default();
    for state in find_all(data, STATES, eq("thread", thread))? {
        if without.is_none() || text(&state, "message") != without {
            summary.add_row(&state);
        }
    }
    Ok(summary)
}

/// The write of the `thread_states` row of `thread` in `mailbox`: an update with the version that was read, an insert
/// of a new row with an id of `ids`, or (with no state row left) a delete. With no `ids` no row is inserted. A stored row
/// that already holds the summary gets no write.
pub(crate) fn thread_state_op(
    data: &PackageData,
    ids: Option<&dyn RowIds>,
    (thread, mailbox): (&str, &str),
    summary: &Summary,
) -> Result<Option<DataOp>, DataError> {
    let stored = find_all(data, THREAD_STATES, eq("thread", thread))?.into_iter().next();
    let specials = specials_of(data, &summary.folders)?;
    let collection = THREAD_STATES.to_string();
    Ok(match (stored, summary.total, ids) {
        (Some(row), 0, _) => {
            Some(DataOp::Delete { collection, id: text(&row, "id").unwrap_or_default().to_string(), version: version_of(&row)? })
        }
        (Some(row), _, _) => {
            let set = summary.fields(&specials);
            if holds(&row, &set) {
                None
            } else {
                Some(DataOp::Update { collection, id: text(&row, "id").unwrap_or_default().to_string(), set, version: version_of(&row)? })
            }
        }
        (None, 0, _) | (None, _, None) => None,
        (None, _, Some(ids)) => {
            Some(DataOp::Insert { collection, row: thread_state_row(&ids.new_id()?, (thread, mailbox), summary, &specials) })
        }
    })
}

/// The new `thread_states` row `id` of `thread` in `mailbox` with the fields of `summary`; `specials` gives the special
/// of each folder of the summary. The seed makes it too.
pub(crate) fn thread_state_row(
    id: &str,
    (thread, mailbox): (&str, &str),
    summary: &Summary,
    specials: &BTreeMap<String, SpecialFolder>,
) -> Row {
    let mut row = summary.fields(specials);
    row.extend(row_of(vec![
        ("id", Value::Text(id.to_string())),
        ("thread", Value::Text(thread.to_string())),
        ("mailbox", Value::Text(mailbox.to_string())),
    ]));
    row
}

/// The writes of one try for `threads`: each summary computed again from the stored state rows. With no `ids`, a thread
/// with no `thread_states` row gets none.
fn batch_ops(data: &PackageData, ids: Option<&dyn RowIds>, threads: &[String]) -> Result<Vec<DataOp>, DataError> {
    let mut ops = Vec::new();
    for thread in threads {
        let summary = summary_of(data, thread, None)?;
        // The mailbox of a new row: the mailbox of the thread. A thread that is gone has no state row, so it needs none.
        let mailbox = match data.get(THREADS, thread)? {
            Some(row) => text(&row, "mailbox").unwrap_or_default().to_string(),
            None => String::new(),
        };
        ops.extend(thread_state_op(data, ids, (thread, &mailbox), &summary)?);
    }
    Ok(ops)
}

/// One write of at most [`THREADS_PER_BATCH`] threads. A `Stale` or `Conflict` answer (a delivery wrote a summary of
/// the same thread at the same time) reads all again, at most [`MAX_RETRIES`] times.
fn write_threads(data: &PackageData, ids: Option<&dyn RowIds>, threads: &[String]) -> Result<usize, DataError> {
    for _ in 0..=MAX_RETRIES {
        let ops = batch_ops(data, ids, threads)?;
        if ops.is_empty() {
            return Ok(0);
        }
        let count = ops.len();
        match data.batch(ops) {
            Ok(_) => return Ok(count),
            Err(DataError::Stale | DataError::Conflict) => {}
            Err(error) => return Err(error),
        }
    }
    tracing::warn!(event = "mail_threads_stale", "a summary write lost each retry to other writers");
    Err(DataError::Stale)
}

/// Blocking. Computes again the `thread_states` row of each thread of `threads` from its `states` rows: a thread with
/// state rows gets its row (an insert with an id of `ids`, or an update with the version that was read); a thread with no
/// state row left loses its row. A row that already holds its summary is not written. The threads are written in batches
/// of at most [`THREADS_PER_BATCH`]. It gives the number of rows written (inserted, changed or deleted).
///
/// `data` is a `system()` handle (see the module text).
///
/// `stopped` is read before each batch: `true` ends the call after the batches written so far.
///
/// # Errors
/// The read and write errors of `data`; `Stale` after the last retry of a batch; the errors of `ids`.
pub fn thread_states_for(data: &PackageData, ids: &dyn RowIds, threads: &[String], stopped: &dyn Fn() -> bool) -> Result<usize, DataError> {
    let threads: Vec<String> = threads.iter().cloned().collect::<BTreeSet<_>>().into_iter().collect();
    let mut written = 0;
    for chunk in threads.chunks(THREADS_PER_BATCH) {
        if stopped() {
            break;
        }
        written += write_threads(data, Some(ids), chunk)?;
    }
    Ok(written)
}

/// Blocking. Computes again the `thread_states` row of `thread` from the committed state rows, as [`thread_states_for`],
/// but inserts no row. A delete of a message runs it after its commit: a state change of another message of the thread
/// that committed between the reads of the delete and its write is then in the summary (whole-branch review M1).
///
/// # Errors
/// The read and write errors of `data`; `Stale` after the last retry.
pub(crate) fn thread_state_again(data: &PackageData, thread: &str) -> Result<usize, DataError> {
    write_threads(data, None, &[thread.to_string()])
}

/// Blocking. A full recompute of the summaries of `mailbox`: each thread of the mailbox, as [`thread_states_for`]. A
/// `thread_states` row always names a thread of its mailbox (its thread deletes it), so the threads of the mailbox cover
/// each row. The threads are read in pages of [`THREADS_PER_BATCH`] rows, and each page is computed before the next page
/// is read, so the memory does not grow with the threads of the mailbox. `stopped` is read before each page and each
/// batch.
///
/// # Errors
/// As [`thread_states_for`].
pub fn thread_states_of_mailbox(
    data: &PackageData,
    ids: &dyn RowIds,
    mailbox: &str,
    stopped: &dyn Fn() -> bool,
) -> Result<usize, DataError> {
    let mut written = 0;
    each_page(data, THREADS, &eq("mailbox", mailbox), THREADS_PER_BATCH, &mut |page| {
        if stopped() {
            return Ok(false);
        }
        let threads: Vec<String> = page.iter().filter_map(|row| text(row, "id")).map(str::to_string).collect();
        written += thread_states_for(data, ids, &threads, stopped)?;
        Ok(true)
    })?;
    Ok(written)
}
