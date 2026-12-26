//! The durable walk below a folder that a DAV DELETE removed (plan ruling 13 and the coordinator rulings of Task 8). A
//! DELETE never refuses a large folder: the request writes the folder row (or, for a hard delete with no cascade, nothing
//! of the tree) and records the walk in `_dav_walks` in the same transaction; the walk then writes the rows below in
//! steps, each one transaction of at most [`PAGE`] rows, so that no commit comes near the limit of a commit.
//!
//! The server's job queue (`_jobs`) cannot hold the walk: its runner runs only the jobs that a JS bundle defines (a job of
//! a Rust package fails as `job_unknown`). So `dav` keeps its own: `_dav_walks` holds each walk that is not done, and
//! `_dav_walk_folders` the folders that it has still to read, each with the last id that it read there. `start` resumes
//! each walk of the table ([`resume`]), so a stop of the server in the middle of a walk does not leave rows unwritten.
//! [`Walks`] (owned by the `DavState` of the start) runs each walk in a task of its own, at most one task for each walk
//! id; the stop of the package ends them.
//!
//! - A soft delete (the entry has `deletedAt`) gives the folder's mark to each row below it that has no mark, as the
//!   deleting user (the rules and the hooks of a client write). A row that has a mark keeps it, and a folder below with
//!   another mark is not read: it went to the trash on its own, and its rows have that mark (the `drive` example does the
//!   same). The walk ends when the folder no longer has the mark (a restore, or another trash). A step that runs at the
//!   same time as the app's own job (the `drive-mark` job of the example) finds the rows that the job marked and skips
//!   them, so both can run.
//! - A hard delete with no cascade on `parent` deletes the rows below, deepest first, then the folder. A folder that still
//!   holds a row (one that the user could not delete, or cannot read) stays. With a cascade the request deletes the
//!   folder and the schema deletes the rows below: no walk.
//!
//! The `_dav_props` rows of each row that a step marks or deletes go in the transaction of that step
//! (`PackageData::batch_also`). The walk always ends (Task 8 fix round 1, ruling I1): when the batch of a step fails, the
//! step writes each row in its own transaction; a row that is gone is skipped; a stale row is read again and written one
//! more time; a row that a rule, a hook or a check refuses gets one `dav_walk_row_failed` line (the walk, the row id, the
//! code) and is skipped, and the count of such rows is kept in the walk row. Only a busy server or a fault of the storage
//! stops a step: the walk tries again in the process with a growing wait, and after [`FAULT_TRIES`] faults in a row it
//! stays for the next start.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ferrobase_data::{Direction, Expr, Nulls, OrderTerm, Row, Scalar, User, UserId, Value, WriteError};
use ferrobase_packages::package_data::{DataError, DataOp, PackageData};
use ferrobase_packages::rust_package::PackageContext;
use rusqlite::OptionalExtension as _;
use tracing::Instrument as _;

use crate::dead_props::DeadProps;
use crate::mapping::FileEntry;
use crate::resolve::text_of;
use crate::state::DavState;

/// The most rows that one step reads and writes. A write of a row runs the hooks of the app (about 0.16 ms for each row
/// of the `drive` example on a debug build), so a step stays far below the limit of a commit.
pub const PAGE: usize = 50;

/// The faults in a row (a busy server, a fault of the storage) after which a walk stops until the next start.
pub const FAULT_TRIES: u32 = 5;

/// The wait after the first fault of a step; each next fault in a row doubles it.
const FIRST_WAIT: Duration = Duration::from_secs(1);

/// The most rows that the count of the rows that the user cannot read looks at in one step (a log line only).
const HIDDEN_PROBE: usize = 1000;

/// One walk of `_dav_walks`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalkRow {
    /// The id of the walk.
    pub id: String,
    /// The id of the deleting user: the walk writes as this user.
    pub user: String,
    /// The name of the file entry.
    pub entry: String,
    /// The folder that the DELETE removed.
    pub root: String,
    /// The mark of a soft delete; `None` for a hard delete.
    pub mark: Option<i64>,
    /// The staging mark of the roll back of a COPY ([`crate::copy`]; Task 9 fix round 1, I1): the hard delete takes only
    /// the rows that still have this mark, and leaves a row that lost it and each row below that row. `None` for a
    /// DELETE.
    pub staged: Option<i64>,
}

/// The tasks of the walks of one start of the package: at most one task for each key (a walk id, or the resume), and none
/// after [`Walks::stop`].
#[derive(Default)]
pub struct Walks {
    inner: Mutex<WalkTasks>,
}

#[derive(Default)]
struct WalkTasks {
    stopped: bool,
    tasks: BTreeMap<String, tokio::task::JoinHandle<()>>,
}

impl Walks {
    /// Runs `work` in a task under `key`, unless a task of that key still runs or the walks are stopped. True when it
    /// started the task.
    pub fn start(&self, key: &str, work: impl Future<Output = ()> + Send + 'static) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if inner.stopped {
            return false;
        }
        inner.tasks.retain(|_, task| !task.is_finished());
        if inner.tasks.contains_key(key) {
            return false;
        }
        inner.tasks.insert(key.to_string(), ferrobase_spawn::spawn(work));
        true
    }

    /// True when a task of `key` runs.
    #[must_use]
    pub fn running(&self, key: &str) -> bool {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.tasks.get(key).is_some_and(|task| !task.is_finished())
    }

    /// Ends each task and waits for it; no task starts after it. A walk that it ends stays in `_dav_walks` for the next
    /// start.
    pub async fn stop(&self) {
        let tasks = {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            inner.stopped = true;
            std::mem::take(&mut inner.tasks)
        };
        for (_, task) in tasks {
            task.abort();
            // The task ends by the abort, or it had ended: its result is a cancellation or nothing.
            let _ = task.await;
        }
    }
}

/// Records `walk` in the open transaction `tx` (in the scope of the package), with the folder as its first folder to read.
///
/// # Errors
/// A storage error of a statement.
pub fn record(tx: &rusqlite::Transaction<'_>, walk: &WalkRow, now: i64) -> Result<(), WriteError> {
    tx.execute(
        "INSERT INTO _dav_walks (id, user, entry, root, mark, staged, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![walk.id, walk.user, walk.entry, walk.root, walk.mark, walk.staged, now],
    )
    .map_err(|error| storage(&error))?;
    tx.execute(
        "INSERT INTO _dav_walk_folders (walk, folder, depth, after) VALUES (?1, ?2, 0, NULL)",
        rusqlite::params![walk.id, walk.root],
    )
    .map_err(|error| storage(&error))?;
    Ok(())
}

fn storage(error: &rusqlite::Error) -> WriteError {
    WriteError::Storage(error.to_string())
}

/// The key of the task of the walk `id` in [`Walks`].
fn walk_key(id: &str) -> String {
    format!("walk:{id}")
}

/// Runs `walk` of `entry` in a task of `state`'s [`Walks`]: the request that recorded it answers at once. A walk that
/// already runs is not started again.
pub fn spawn(state: &DavState, entry: FileEntry, walk: WalkRow) {
    let span = state.cx.span();
    let key = walk_key(&walk.id);
    state.walks.start(&key, run(state.cx.clone(), entry, walk).instrument(span));
}

/// Starts each walk of `_dav_walks` that does not run in `state`: the walks that a stop of the server left in the middle.
/// A walk whose entry the mapping no longer has is dropped, with a `warn` line.
pub async fn resume(state: Arc<DavState>) {
    let db = state.cx.db().clone();
    let read = ferrobase_spawn::spawn_blocking(move || {
        db.read(|conn| {
            let mut statement = conn.prepare("SELECT id, user, entry, root, mark, staged FROM _dav_walks ORDER BY id")?;
            let rows = statement.query_map([], |row| {
                Ok(WalkRow {
                    id: row.get(0)?,
                    user: row.get(1)?,
                    entry: row.get(2)?,
                    root: row.get(3)?,
                    mark: row.get(4)?,
                    staged: row.get(5)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
    })
    .await;
    let Ok(Ok(walks)) = read else {
        tracing::error!(event = "dav_walk_failed", "the walks below deleted folders cannot be read; they run at the next start");
        return;
    };
    if walks.is_empty() {
        return;
    }
    let mapping = match state.mapping.current(&state).await {
        Ok(mapping) => mapping,
        Err(error) => {
            tracing::error!(event = "dav_walk_failed", error = %error, "no mapping for the walks below deleted folders; they run at the next start");
            return;
        }
    };
    for walk in walks {
        if state.walks.running(&walk_key(&walk.id)) {
            continue;
        }
        match mapping.file(&walk.entry) {
            Some(entry) => spawn(&state, entry.clone(), walk),
            None => {
                tracing::warn!(event = "dav_walk_dropped", walk = %walk.id, "the entry of a walk is gone: the walk is dropped");
                let db = state.cx.db().clone();
                let _ = ferrobase_spawn::spawn_blocking(move || db.write(move |tx| finish(tx, &walk.id))).await;
            }
        }
    }
}

/// The most steps of one run, from the test seam of the binary (feature `test-support`): a run that ends after them stands
/// for a stop of the server in the middle of the walk. With no seam: no limit.
fn step_limit() -> Option<usize> {
    #[cfg(feature = "test-support")]
    {
        std::env::var("FERROBASE_TEST_DAV_WALK_STEPS").ok().and_then(|steps| steps.parse().ok())
    }
    #[cfg(not(feature = "test-support"))]
    {
        None
    }
}

/// What a step did.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// The walk has more to do.
    More,
    /// The walk is done and its rows are deleted.
    Done,
}

/// Why a step did not run: a busy server or a fault of the storage, with its code. The step runs again.
#[derive(Debug)]
struct Fault(String);

impl From<DataError> for Fault {
    fn from(error: DataError) -> Fault {
        Fault(error.code().to_string())
    }
}

impl From<WriteError> for Fault {
    fn from(error: WriteError) -> Fault {
        Fault(error.code().to_string())
    }
}

impl From<ferrobase_data::QueryError> for Fault {
    fn from(error: ferrobase_data::QueryError) -> Fault {
        Fault(error.to_string())
    }
}

/// True for an error of a row write that is a fault of the server, not of the row: the step runs again. The read-only
/// mode is one too: it ends, and the row is not refused. So is `write_conflict` (plan dav-4, Task 3e): a row that a
/// guard read changed in each attempt of the server, and a later attempt can pass.
fn is_fault(error: &DataError) -> bool {
    matches!(error, DataError::Busy | DataError::Storage(_) | DataError::ReadOnly | DataError::WriteConflict)
}

/// Runs the steps of `walk` until it is done or the server stops it. A step that faults runs again after a growing wait;
/// after [`FAULT_TRIES`] faults in a row the walk stays for the next start. A COPY or a MOVE with `Overwrite: T` onto a
/// folder of a hard delete with no cascade awaits it: the tree must go before another row takes its name.
pub(crate) async fn run(cx: Arc<PackageContext>, entry: FileEntry, walk: WalkRow) {
    let limit = step_limit();
    let data = match user_handle(&cx, &walk.id, &walk.user).await {
        Ok(Some(data)) => data,
        Ok(None) => {
            let (db, id) = (cx.db().clone(), walk.id.clone());
            let _ = ferrobase_spawn::spawn_blocking(move || db.write(move |tx| finish(tx, &id))).await;
            return;
        }
        Err(()) => return,
    };
    let walker = Arc::new(Walker { data, system: cx.system(), db: cx.db().clone(), entry, walk });
    let (mut steps, mut faults) = (0_usize, 0_u32);
    loop {
        if limit.is_some_and(|limit| steps >= limit) {
            return;
        }
        steps = steps.saturating_add(1);
        let step = walker.clone();
        match ferrobase_spawn::spawn_blocking(move || step.step()).await {
            Ok(Ok(Step::More)) => faults = 0,
            Ok(Ok(Step::Done)) => return,
            Ok(Err(Fault(cause))) => {
                faults = faults.saturating_add(1);
                if faults >= FAULT_TRIES {
                    tracing::error!(event = "dav_walk_failed", walk = %walker.walk.id, cause, "a walk below a deleted folder stops after {faults} faults; it runs again at the next start");
                    return;
                }
                tracing::warn!(event = "dav_walk_fault", walk = %walker.walk.id, cause, "a step of a walk below a deleted folder runs again after a wait");
                tokio::time::sleep(FIRST_WAIT.saturating_mul(1 << (faults - 1))).await;
            }
            Err(_) => return,
        }
    }
}

/// The data handle of the user `user` of the walk (or the COPY) `walk`, with the role of the user now. `Ok(None)` (with a
/// `warn` line) for a user that is gone or disabled: the walk is dropped. `Err` when the user cannot be read now (no data
/// parts, a stopped read): the walk stays for the next start.
pub(crate) async fn user_handle(cx: &Arc<PackageContext>, walk: &str, user: &str) -> Result<Option<PackageData>, ()> {
    let unread =
        || tracing::error!(event = "dav_walk_failed", walk = %walk, "the user of a walk cannot be read; it runs again at the next start");
    let Some(system) = cx.system() else {
        unread();
        return Err(());
    };
    let id = user.to_string();
    let Ok(Ok(row)) = ferrobase_spawn::spawn_blocking(move || system.get("users", &id)).await else {
        unread();
        return Err(());
    };
    let Some(row) = row.filter(|row| !matches!(row.get("disabled"), Some(Value::Bool(true)))) else {
        tracing::warn!(event = "dav_walk_dropped", walk = %walk, "the user of a walk is gone or disabled: the walk is dropped");
        return Ok(None);
    };
    let role = text_of(&row, "role").unwrap_or_default().to_string();
    cx.as_user(User::server(UserId::from(user), role)).map(Some).ok_or_else(unread)
}

/// Deletes the rows of the walk `id`.
fn finish(tx: &rusqlite::Transaction<'_>, id: &str) -> Result<(), WriteError> {
    tx.execute("DELETE FROM _dav_walk_folders WHERE walk = ?1", [id]).map_err(|error| storage(&error))?;
    tx.execute("DELETE FROM _dav_walks WHERE id = ?1", [id]).map_err(|error| storage(&error))?;
    Ok(())
}

/// A folder that the walk has still to read.
struct Queued {
    folder: String,
    depth: i64,
    after: Option<String>,
}

/// One change of `_dav_walk_folders` that a step makes in its transaction.
#[derive(Clone)]
enum QueueChange {
    /// A folder below to read later.
    Add { folder: String, depth: i64 },
    /// The last id that the walk read in a folder.
    After { folder: String, after: String },
    /// A folder that is read to its end.
    Drop { folder: String },
    /// The walk is done.
    Finish,
}

/// The write of one row of a step.
#[derive(Clone)]
struct RowWrite {
    /// The id of the row.
    id: String,
    /// The `_version` that the step read.
    version: Option<i64>,
}

/// What the write of one row did, in its own transaction.
enum RowEnd {
    /// The row is written.
    Written,
    /// The row is gone (or the user can no longer read it): nothing to do.
    Gone,
    /// The row already has a mark of its own: nothing to do.
    Marked,
    /// A rule, a hook or a check refused the row, with the code.
    Refused(String),
}

/// The parts of one walk.
struct Walker {
    data: PackageData,
    /// The handle of the package with full authority, for the counts of rows that the user cannot read (no row of it is
    /// written or shown).
    system: Option<PackageData>,
    db: ferrobase_data::package_scope::PackageDb,
    entry: FileEntry,
    walk: WalkRow,
}

impl Walker {
    fn field(&self, name: &str) -> Box<Expr> {
        Box::new(Expr::Field(name.to_string()))
    }

    fn mark_of(&self, row: &Row) -> Option<i64> {
        let column = self.entry.deleted_at.as_ref()?;
        match row.get(column) {
            Some(Value::Int(mark)) => Some(*mark),
            _ => None,
        }
    }

    fn is_folder(&self, row: &Row) -> bool {
        matches!(row.get(&self.entry.folder), Some(Value::Bool(true)))
    }

    /// The next folder to read: the deepest one, so that a hard delete deletes the rows below a folder before it.
    fn next_folder(&self) -> Result<Option<Queued>, Fault> {
        let id = self.walk.id.clone();
        Ok(self.db.read(move |conn| {
            conn.query_row(
                "SELECT folder, depth, after FROM _dav_walk_folders WHERE walk = ?1 ORDER BY depth DESC, folder LIMIT 1",
                [&id],
                |row| Ok(Queued { folder: row.get(0)?, depth: row.get(1)?, after: row.get(2)? }),
            )
            .optional()
        })?)
    }

    /// The filter of the rows of the folder `folder` after the id `after` and, with `last`, up to it.
    fn window(&self, folder: &str, after: Option<&str>, last: Option<&str>) -> Expr {
        let text = |value: &str| Box::new(Expr::Value(Scalar::Text(value.to_string())));
        let mut filter = vec![Expr::Eq(self.field(&self.entry.parent), text(folder))];
        filter.extend(after.map(|after| Expr::Gt(self.field("id"), text(after))));
        filter.extend(last.map(|last| Expr::Lte(self.field("id"), text(last))));
        Expr::And(filter)
    }

    /// The rows of the folder `folder` after the id `after`, in id order, at most `limit`, as `data` reads them.
    fn rows(&self, data: &PackageData, filter: &Expr, limit: usize) -> Result<Vec<Row>, Fault> {
        let order = [OrderTerm { field: "id".to_string(), direction: Direction::Asc, nulls: Nulls::First }];
        Ok(data.find(&self.entry.items, Some(filter), &order, Some(limit))?)
    }

    /// One page of the folder `folder` after the id `after`, as the user reads it. The rows of the same window that the
    /// user cannot read stay as they are (they are not the user's): one `dav_walk_rows_hidden` line gives their count
    /// (at most [`HIDDEN_PROBE`]), with no id of them.
    fn page(&self, folder: &str, after: Option<&str>) -> Result<Vec<Row>, Fault> {
        let page = self.rows(&self.data, &self.window(folder, after, None), PAGE)?;
        if let Some(system) = &self.system {
            let last = (page.len() == PAGE).then(|| page.last().and_then(|row| text_of(row, "id"))).flatten();
            let all = self.rows(system, &self.window(folder, after, last), HIDDEN_PROBE)?.len();
            let hidden = all.saturating_sub(page.len());
            if hidden > 0 {
                tracing::warn!(event = "dav_walk_rows_hidden", walk = %self.walk.id, count = hidden, "rows below a deleted folder that the deleting user cannot read stay as they are");
            }
        }
        Ok(page)
    }

    /// True when the folder `folder` holds a row, also one that the user cannot read.
    fn holds_rows(&self, folder: &str) -> Result<bool, Fault> {
        let data = self.system.as_ref().unwrap_or(&self.data);
        Ok(!self.rows(data, &self.window(folder, None, None), 1)?.is_empty())
    }

    /// The op of the step for the row `row`: the mark (soft) or the delete (hard).
    fn op_of(&self, row: &RowWrite) -> DataOp {
        let (collection, id, version) = (self.entry.items.clone(), row.id.clone(), row.version);
        match (self.walk.mark, &self.entry.deleted_at) {
            (Some(mark), Some(column)) => DataOp::Update { collection, id, set: Row::from([(column.clone(), Value::Int(mark))]), version },
            _ => DataOp::Delete { collection, id, version },
        }
    }

    /// The statements of `_dav_walk_folders` and `_dav_props` of one step, in its transaction.
    fn changes_in(
        tx: &rusqlite::Transaction<'_>,
        walk: &str,
        entry: &str,
        written: &[String],
        queue: &[QueueChange],
    ) -> Result<(), WriteError> {
        for id in written {
            DeadProps::delete_resource_in(tx, &format!("{entry}:{id}"))?;
        }
        for change in queue {
            match change {
                QueueChange::Add { folder, depth } => tx.execute(
                    "INSERT OR IGNORE INTO _dav_walk_folders (walk, folder, depth, after) VALUES (?1, ?2, ?3, NULL)",
                    rusqlite::params![walk, folder, depth],
                ),
                QueueChange::After { folder, after } => tx.execute(
                    "UPDATE _dav_walk_folders SET after = ?3 WHERE walk = ?1 AND folder = ?2",
                    rusqlite::params![walk, folder, after],
                ),
                QueueChange::Drop { folder } => {
                    tx.execute("DELETE FROM _dav_walk_folders WHERE walk = ?1 AND folder = ?2", rusqlite::params![walk, folder])
                }
                QueueChange::Finish => return finish(tx, walk),
            }
            .map_err(|error| storage(&error))?;
        }
        Ok(())
    }

    /// Writes the rows `rows` and the queue changes `queue` in one transaction. When the batch fails for a reason that is
    /// not a fault of the server, each row is written in its own transaction ([`Walker::write_row`]) and the queue changes
    /// go after them. The second value holds the rows that were not written for a refusal.
    fn write(&self, rows: Vec<RowWrite>, queue: Vec<QueueChange>) -> Result<(Step, Vec<String>), Fault> {
        let (walk, entry) = (self.walk.id.clone(), self.entry.name.clone());
        let done = if queue.iter().any(|change| matches!(change, QueueChange::Finish)) { Step::Done } else { Step::More };
        let ids: Vec<String> = rows.iter().map(|row| row.id.clone()).collect();
        let ops: Vec<DataOp> = rows.iter().map(|row| self.op_of(row)).collect();
        let all = (walk.clone(), entry.clone(), ids, queue.clone());
        let written = self.data.batch_also(ops, move |tx| {
            let (walk, entry, ids, queue) = all;
            Walker::changes_in(tx, &walk, &entry, &ids, &queue).map(Ok::<(), ()>)
        });
        match written {
            Ok(_) => return Ok((done, Vec::new())),
            Err(error) if is_fault(&error) => return Err(error.into()),
            Err(_) => {}
        }
        let mut refused = Vec::new();
        for row in rows {
            match self.write_row(&row)? {
                RowEnd::Written | RowEnd::Gone | RowEnd::Marked => {}
                RowEnd::Refused(code) => {
                    tracing::warn!(event = "dav_walk_row_failed", walk = %walk, row = %row.id, code, "a row below a deleted folder cannot be written: it stays as it is");
                    let id = walk.clone();
                    self.db.write(move |tx| {
                        tx.execute("UPDATE _dav_walks SET failed = failed + 1 WHERE id = ?1", [&id])
                            .map(drop)
                            .map_err(|error| storage(&error))
                    })?;
                    refused.push(row.id);
                }
            }
        }
        self.db.write(move |tx| Walker::changes_in(tx, &walk, &entry, &[], &queue))?;
        Ok((done, refused))
    }

    /// The write of one row and the delete of its `_dav_props` rows, in one transaction. A stale row (or a conflict) is
    /// read again and written one more time.
    fn write_row(&self, row: &RowWrite) -> Result<RowEnd, Fault> {
        let mut row = row.clone();
        for attempt in 0..2 {
            let (walk, entry, one) = (self.walk.id.clone(), self.entry.name.clone(), vec![row.id.clone()]);
            let written =
                self.data.batch_also(vec![self.op_of(&row)], move |tx| Walker::changes_in(tx, &walk, &entry, &one, &[]).map(Ok::<(), ()>));
            let error = match written {
                Ok(_) => return Ok(RowEnd::Written),
                Err(DataError::NotFound) => return Ok(RowEnd::Gone),
                Err(error) if is_fault(&error) => return Err(error.into()),
                Err(error @ (DataError::Stale | DataError::Conflict)) if attempt == 0 => error,
                Err(error) => return Ok(RowEnd::Refused(error.code().to_string())),
            };
            let Some(again) = self.data.get(&self.entry.items, &row.id)? else { return Ok(RowEnd::Gone) };
            if self.walk.mark.is_some() && self.mark_of(&again).is_some() {
                return Ok(RowEnd::Marked);
            }
            // A row of a COPY that lost the staging mark is the user's now: the roll back leaves it.
            if self.walk.staged.is_some() && self.mark_of(&again) != self.walk.staged {
                return Ok(RowEnd::Marked);
            }
            tracing::debug!(event = "dav_walk_row_again", code = error.code(), "a row below a deleted folder changed; it is written again");
            row.version = crate::files::version_of(&again);
        }
        Ok(RowEnd::Refused("stale".to_string()))
    }

    /// One step of the walk.
    fn step(&self) -> Result<Step, Fault> {
        match self.walk.mark {
            Some(mark) => self.mark_step(mark),
            None => self.delete_step(),
        }
    }

    /// A step of a soft delete: the mark on one page of the rows of one folder.
    fn mark_step(&self, mark: i64) -> Result<Step, Fault> {
        if self.entry.deleted_at.is_none() {
            return self.end();
        }
        // A restore of the folder, or another trash of it, ends the walk: the rows below take the folder's new state from
        // the app.
        let root = self.data.get(&self.entry.items, &self.walk.root)?;
        if root.as_ref().and_then(|root| self.mark_of(root)) != Some(mark) {
            return self.end();
        }
        let Some(queued) = self.next_folder()? else { return self.end() };
        let page = self.page(&queued.folder, queued.after.as_deref())?;
        let (mut rows, mut queue) = (Vec::new(), Vec::new());
        for row in &page {
            let Some(id) = text_of(row, "id").map(str::to_string) else { continue };
            let own = self.mark_of(row);
            if own.is_none() {
                rows.push(RowWrite { id: id.clone(), version: crate::files::version_of(row) });
            }
            if self.is_folder(row) && own.is_none_or(|own| own == mark) {
                queue.push(QueueChange::Add { folder: id, depth: queued.depth.saturating_add(1) });
            }
        }
        match page.last().and_then(|row| text_of(row, "id")) {
            Some(last) if page.len() == PAGE => queue.push(QueueChange::After { folder: queued.folder.clone(), after: last.to_string() }),
            _ => queue.push(QueueChange::Drop { folder: queued.folder.clone() }),
        }
        // A refused row stays unmarked; the walk goes on after it (the cursor of the folder moved past it).
        Ok(self.write(rows, queue)?.0)
    }

    /// A step of a hard delete with no cascade: the files of one page of the deepest folder in the queue go and its
    /// folders go into the queue (deeper, so they come first); at the end of the folder, the folder goes, unless it still
    /// holds a row; the walk ends with the folder of the DELETE.
    ///
    /// The roll back of a COPY (`staged`) takes only the rows that still have the staging mark: a row that lost it (and so
    /// each row below it) stays, and a folder that holds such a row stays too and loses the staging mark
    /// (`unstage`). A copy root that lost the mark ends it.
    fn delete_step(&self) -> Result<Step, Fault> {
        if self.walk.staged.is_some() {
            let root = self.data.get(&self.entry.items, &self.walk.root)?;
            if root.as_ref().and_then(|root| self.mark_of(root)) != self.walk.staged {
                return self.end();
            }
        }
        let Some(queued) = self.next_folder()? else { return self.end() };
        let page = self.page(&queued.folder, queued.after.as_deref())?;
        let (mut rows, mut queue) = (Vec::new(), Vec::new());
        if page.is_empty() {
            let last =
                if queued.folder == self.walk.root { QueueChange::Finish } else { QueueChange::Drop { folder: queued.folder.clone() } };
            let folder = self.data.get(&self.entry.items, &queued.folder)?;
            if self.walk.staged.is_some() && folder.as_ref().and_then(|row| self.mark_of(row)) != self.walk.staged {
                if matches!(last, QueueChange::Finish) {
                    return self.end();
                }
                let (walk, entry) = (self.walk.id.clone(), self.entry.name.clone());
                self.db.write(move |tx| Walker::changes_in(tx, &walk, &entry, &[], &[last]))?;
                return Ok(Step::More);
            }
            // A folder that still holds a row stays: a delete would cut the row from its tree (`setNull`) or fail
            // (`restrict`).
            if self.holds_rows(&queued.folder)? {
                match (self.walk.staged, folder.as_ref()) {
                    // The roll back of a COPY keeps a staged folder that holds a row of the user. It clears the staging
                    // mark of the folder, else nobody can reach the folder and the row in it (re-review N-a).
                    (Some(_), Some(row)) => self.unstage(row)?,
                    _ => {
                        tracing::warn!(event = "dav_walk_row_failed", walk = %self.walk.id, row = %queued.folder, code = "not_empty", "a folder below a deleted folder still holds rows: it stays");
                        self.count_failed()?;
                    }
                }
                if matches!(last, QueueChange::Finish) {
                    return self.end();
                }
                let (walk, entry) = (self.walk.id.clone(), self.entry.name.clone());
                self.db.write(move |tx| Walker::changes_in(tx, &walk, &entry, &[], &[last]))?;
                return Ok(Step::More);
            }
            let version = folder.as_ref().and_then(crate::files::version_of);
            rows.push(RowWrite { id: queued.folder.clone(), version });
            queue.push(last);
            let (step, _) = self.write(rows, queue)?;
            return if step == Step::Done { self.end() } else { Ok(step) };
        }
        for row in &page {
            let Some(id) = text_of(row, "id").map(str::to_string) else { continue };
            if self.walk.staged.is_some() && self.mark_of(row) != self.walk.staged {
                continue;
            }
            if self.is_folder(row) {
                queue.push(QueueChange::Add { folder: id, depth: queued.depth.saturating_add(1) });
            } else {
                rows.push(RowWrite { id, version: crate::files::version_of(row) });
            }
        }
        if let Some(last) = page.last().and_then(|row| text_of(row, "id")) {
            queue.push(QueueChange::After { folder: queued.folder.clone(), after: last.to_string() });
        }
        Ok(self.write(rows, queue)?.0)
    }

    /// Adds one to the count of the rows that the walk could not write.
    fn count_failed(&self) -> Result<(), Fault> {
        let id = self.walk.id.clone();
        Ok(self.db.write(move |tx| {
            tx.execute("UPDATE _dav_walks SET failed = failed + 1 WHERE id = ?1", [&id]).map(drop).map_err(|error| storage(&error))
        })?)
    }

    /// Clears the staging mark of the folder `row`, which the roll back of a COPY keeps because it holds a row of the
    /// user. The folder takes the trash mark of its parent, else no mark (the parent of a kept folder below the copy root
    /// is kept too, and its mark is cleared after it). One write, as the copying user; a stale folder is read again one
    /// time. A refusal gives one `dav_walk_row_failed` line and counts as failed: the folder keeps the mark.
    fn unstage(&self, row: &Row) -> Result<(), Fault> {
        let Some(column) = self.entry.deleted_at.clone() else { return Ok(()) };
        let mut row = row.clone();
        for attempt in 0..2 {
            let Some(id) = text_of(&row, "id").map(str::to_string) else { return Ok(()) };
            let parent = match text_of(&row, &self.entry.parent) {
                Some(parent) => self.data.get(&self.entry.items, parent)?,
                None => None,
            };
            let mark = parent.as_ref().and_then(|parent| self.mark_of(parent)).filter(|mark| Some(*mark) != self.walk.staged);
            let set = Row::from([(column.clone(), mark.map_or(Value::Null, Value::Int))]);
            let op = DataOp::Update { collection: self.entry.items.clone(), id: id.clone(), set, version: crate::files::version_of(&row) };
            let error = match self.data.batch_also(vec![op], |_| Ok(Ok::<(), ()>(()))) {
                Ok(_) | Err(DataError::NotFound) => return Ok(()),
                Err(error) if is_fault(&error) => return Err(error.into()),
                Err(DataError::Stale | DataError::Conflict) if attempt == 0 => {
                    match self.data.get(&self.entry.items, &id)? {
                        // A folder that lost the staging mark is the user's now: it keeps its state.
                        Some(again) if self.mark_of(&again) == self.walk.staged => row = again,
                        _ => return Ok(()),
                    }
                    continue;
                }
                Err(error) => error.code().to_string(),
            };
            tracing::warn!(event = "dav_walk_row_failed", walk = %self.walk.id, row = %id, code = error, "a folder that the roll back of a COPY keeps cannot lose its staging mark");
            return self.count_failed();
        }
        tracing::warn!(event = "dav_walk_row_failed", walk = %self.walk.id, code = "stale", "a folder that the roll back of a COPY keeps cannot lose its staging mark");
        self.count_failed()
    }

    /// Ends the walk: one `dav_walk_done` line with the count of the rows that it could not write, and its rows go.
    fn end(&self) -> Result<Step, Fault> {
        let id = self.walk.id.clone();
        let failed: i64 = self
            .db
            .read(move |conn| conn.query_row("SELECT failed FROM _dav_walks WHERE id = ?1", [&id], |row| row.get(0)).optional())?
            .unwrap_or(0);
        let id = self.walk.id.clone();
        self.db.write(move |tx| finish(tx, &id))?;
        tracing::info!(event = "dav_walk_done", walk = %self.walk.id, failed, "a walk below a deleted folder is done");
        Ok(Step::Done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Task 8 fix round 1, M1: at most one task runs for each key, and another key runs beside it; `stop` ends a task
    /// that waits, and no task starts after it.
    #[tokio::test]
    async fn one_task_runs_for_each_walk() {
        let walks = Walks::default();
        let (ran_twice, twice) = tokio::sync::oneshot::channel::<()>();
        assert!(walks.start("walk:a", std::future::pending()));
        assert!(walks.running("walk:a"));
        assert!(
            !walks.start("walk:a", async move {
                let _ = ran_twice.send(());
            }),
            "a second task of a running walk"
        );
        assert!(twice.await.is_err(), "the second task never ran");
        let (done, ended) = tokio::sync::oneshot::channel::<()>();
        assert!(walks.start("walk:b", async move {
            let _ = done.send(());
        }));
        assert!(ended.await.is_ok(), "another walk runs beside it");
        walks.stop().await;
        assert!(!walks.running("walk:a"), "stop ends the waiting task");
        assert!(!walks.start("walk:c", async {}), "no task starts after stop");
    }

    /// Plan dav-4, Task 3e: a row write of a walk whose guarded row changed in each attempt of the server
    /// (`write_conflict`) is a fault: the step runs again, and the row is not refused. The twin: `conflict` is a fault of
    /// the row.
    #[test]
    fn a_write_conflict_of_a_row_is_a_fault_and_a_conflict_is_not() {
        assert!(is_fault(&DataError::WriteConflict));
        assert!(!is_fault(&DataError::Conflict));
    }
}
