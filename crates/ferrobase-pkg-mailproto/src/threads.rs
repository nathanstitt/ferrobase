//! The thread summaries of the users (spec 15.4, ruling 8 of the spec): a `thread_states` row of a (user, thread) is
//! derived from the `states` rows of that user in that thread, and is always computed again from them, never changed
//! by a delta.
//!
//! Only the server writes `thread_states`, so each caller gives a `system()` handle: the rows are derived from `states`
//! rows that the rules of `states` already let in, so a write of them skips no user decision.

use std::collections::{BTreeMap, BTreeSet};

use ferrobase_data::{Expr, Row, Value};
use ferrobase_packages::package_data::{DataError, DataOp, PackageData};

use crate::ids::RowIds;
use crate::model::SpecialFolder;
use crate::rows::{FOLDERS, STATES, THREAD_STATES, each_page, eq, find_all, find_in, int, text};
use crate::store::deliver::{MAX_RETRIES, row_of, version_of};

/// The most (user, thread) pairs of one write.
pub const PAIRS_PER_BATCH: usize = 500;

/// The summary of the state rows of one user in one thread (spec 15.4).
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

/// The write of the `thread_states` row of `user` in `thread`: an update with the version that was read, an insert of a
/// new row with an id of `ids`, or (with no state row left) a delete. With no `ids` no row is inserted. A stored row that
/// already holds the summary gets no write.
pub(crate) fn thread_state_op(
    data: &PackageData,
    ids: Option<&dyn RowIds>,
    (thread, user, mailbox): (&str, &str, &str),
    summary: &Summary,
) -> Result<Option<DataOp>, DataError> {
    let stored = find_all(data, THREAD_STATES, Expr::And(vec![eq("thread", thread), eq("user", user)]))?.into_iter().next();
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
            Some(DataOp::Insert { collection, row: thread_state_row(&ids.new_id()?, (thread, user, mailbox), summary, &specials) })
        }
    })
}

/// The new `thread_states` row `id` of `user` in `thread` of `mailbox` with the fields of `summary`; `specials` gives the
/// special of each folder of the summary. The seed makes it too.
pub(crate) fn thread_state_row(
    id: &str,
    (thread, user, mailbox): (&str, &str, &str),
    summary: &Summary,
    specials: &BTreeMap<String, SpecialFolder>,
) -> Row {
    let mut row = summary.fields(specials);
    row.extend(row_of(vec![
        ("id", Value::Text(id.to_string())),
        ("thread", Value::Text(thread.to_string())),
        ("user", Value::Text(user.to_string())),
        ("mailbox", Value::Text(mailbox.to_string())),
    ]));
    row
}

/// The writes of one try for `pairs`: each summary computed again from the stored state rows.
fn pair_ops(data: &PackageData, ids: &dyn RowIds, pairs: &[(String, String)]) -> Result<Vec<DataOp>, DataError> {
    let mut ops = Vec::new();
    for (user, thread) in pairs {
        let states = find_all(data, STATES, Expr::And(vec![eq("user", user), eq("thread", thread)]))?;
        let mut summary = Summary::default();
        for state in &states {
            summary.add_row(state);
        }
        let mailbox = states.first().and_then(|state| text(state, "mailbox")).unwrap_or_default();
        ops.extend(thread_state_op(data, Some(ids), (thread, user, mailbox), &summary)?);
    }
    Ok(ops)
}

/// One write of at most [`PAIRS_PER_BATCH`] pairs. A `Stale` or `Conflict` answer (a delivery wrote a summary of the
/// same pair at the same time) reads all again, at most [`MAX_RETRIES`] times.
fn write_pairs(data: &PackageData, ids: &dyn RowIds, pairs: &[(String, String)]) -> Result<usize, DataError> {
    for _ in 0..=MAX_RETRIES {
        let ops = pair_ops(data, ids, pairs)?;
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

/// Blocking. Computes again the `thread_states` row of each (user, thread) pair of `pairs` from its `states` rows: a
/// pair with state rows gets its row (an insert with an id of `ids`, or an update with the version that was read); a pair
/// with no state row left loses its row. A row that already holds its summary is not written. The pairs are written in
/// batches of at most [`PAIRS_PER_BATCH`]. It gives the number of rows written (inserted, changed or deleted).
///
/// `data` is a `system()` handle (see the module text).
///
/// `stopped` is read before each batch: `true` ends the call after the batches written so far.
///
/// # Errors
/// The read and write errors of `data`; `Stale` after the last retry of a batch; the errors of `ids`.
pub fn thread_states_for(
    data: &PackageData,
    ids: &dyn RowIds,
    pairs: &[(String, String)],
    stopped: &dyn Fn() -> bool,
) -> Result<usize, DataError> {
    let pairs: Vec<(String, String)> = pairs.iter().cloned().collect::<BTreeSet<_>>().into_iter().collect();
    let mut written = 0;
    for chunk in pairs.chunks(PAIRS_PER_BATCH) {
        if stopped() {
            break;
        }
        written += write_pairs(data, ids, chunk)?;
    }
    Ok(written)
}

/// Blocking. A full recompute of the summaries of `user`: each thread of a state row of the user and each thread of a
/// `thread_states` row of the user (a row whose states are gone is deleted), as [`thread_states_for`]. The rows of the
/// user are read in pages of [`PAIRS_PER_BATCH`] rows, and the distinct threads of each page are computed before the
/// next page is read, so the memory does not grow with the rows of the user. A thread whose rows are on two pages is
/// computed two times; the second time writes nothing. `stopped` is read before each page and each batch.
///
/// # Errors
/// As [`thread_states_for`].
pub fn thread_states_of_user(data: &PackageData, ids: &dyn RowIds, user: &str, stopped: &dyn Fn() -> bool) -> Result<usize, DataError> {
    let mut written = 0;
    for collection in [STATES, THREAD_STATES] {
        each_page(data, collection, &eq("user", user), PAIRS_PER_BATCH, &mut |page| {
            if stopped() {
                return Ok(false);
            }
            let threads: BTreeSet<&str> = page.iter().filter_map(|row| text(row, "thread")).collect();
            let pairs: Vec<(String, String)> = threads.into_iter().map(|thread| (user.to_string(), thread.to_string())).collect();
            written += thread_states_for(data, ids, &pairs, stopped)?;
            Ok(true)
        })?;
    }
    Ok(written)
}
