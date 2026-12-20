//! The durable walk below a folder that a DAV DELETE removed (plan ruling 13 and the coordinator rulings of Task 8). A
//! DELETE never refuses a large folder: the request writes the folder row (or, for a hard delete with no cascade, nothing
//! of the tree) and records the walk in `_dav_walks` in the same transaction; the walk then writes the rows below in
//! steps, each one transaction of at most [`PAGE`] rows, so that no commit comes near the limit of a commit.
//!
//! The server's job queue (`_jobs`) cannot hold the walk: its runner runs only the jobs that a JS bundle defines (a job of
//! a Rust package fails as `job_unknown`). So `dav` keeps its own: `_dav_walks` holds each walk that is not done, and
//! `_dav_walk_folders` the folders that it has still to read, each with the last id that it read there. `start` resumes
//! each walk of the table (`resume`), so a stop of the server in the middle of a walk does not leave rows unwritten.
//!
//! - A soft delete (the entry has `deletedAt`) gives the folder's mark to each row below it that has no mark, as the
//!   deleting user (the rules and the hooks of a client write). A row that has a mark keeps it, and a folder below with
//!   another mark is not read: it went to the trash on its own, and its rows have that mark (the `drive` example does the
//!   same). The walk ends when the folder no longer has the mark (a restore, or another trash). A step that runs at the
//!   same time as the app's own job (the `drive-mark` job of the example) finds the rows that the job marked and skips
//!   them, so both can run.
//! - A hard delete with no cascade on `parent` deletes the rows below, deepest first, then the folder. With a cascade the
//!   request deletes the folder and the schema deletes the rows below: no walk.
//!
//! The `_dav_props` rows of each row that a step marks or deletes go in the transaction of that step
//! (`PackageData::batch_also`). A row that the user cannot write stays as it is, with a `warn` line.

use std::sync::Arc;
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

/// The wait before a step that the server refused as busy (a swap of the pool) runs again.
const BUSY_WAIT: Duration = Duration::from_secs(1);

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
}

/// Records `walk` in the open transaction `tx` (in the scope of the package), with the folder as its first folder to read.
///
/// # Errors
/// A storage error of a statement.
pub fn record(tx: &rusqlite::Transaction<'_>, walk: &WalkRow, now: i64) -> Result<(), WriteError> {
    tx.execute(
        "INSERT INTO _dav_walks (id, user, entry, root, mark, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![walk.id, walk.user, walk.entry, walk.root, walk.mark, now],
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

/// Runs `walk` of `entry` in a task of its own: the request that recorded it answers at once.
pub fn spawn(cx: Arc<PackageContext>, entry: FileEntry, walk: WalkRow) {
    let span = cx.span();
    tokio::spawn(run(cx, entry, walk).instrument(span));
}

/// Runs each walk of `_dav_walks` to its end, one after the other: the walks that a stop of the server left in the middle.
/// A walk whose entry the mapping no longer has is dropped, with a `warn` line.
pub async fn resume(cx: Arc<PackageContext>) {
    let db = cx.db().clone();
    let read = tokio::task::spawn_blocking(move || {
        db.read(|conn| {
            let mut statement = conn.prepare("SELECT id, user, entry, root, mark FROM _dav_walks ORDER BY id")?;
            let rows = statement.query_map([], |row| {
                Ok(WalkRow { id: row.get(0)?, user: row.get(1)?, entry: row.get(2)?, root: row.get(3)?, mark: row.get(4)? })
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
    let state = DavState::new(&cx);
    let mapping = match state.mapping.current(&state).await {
        Ok(mapping) => mapping,
        Err(error) => {
            tracing::error!(event = "dav_walk_failed", error = %error, "no mapping for the walks below deleted folders; they run at the next start");
            return;
        }
    };
    for walk in walks {
        match mapping.file(&walk.entry) {
            Some(entry) => run(cx.clone(), entry.clone(), walk).await,
            None => {
                tracing::warn!(event = "dav_walk_dropped", entry = %walk.entry, "the entry of a walk is gone: the walk is dropped");
                let db = cx.db().clone();
                let _ = tokio::task::spawn_blocking(move || db.write(move |tx| finish(tx, &walk.id))).await;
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

/// Why a step did not run.
#[derive(Debug)]
enum Fault {
    /// The server is busy: the step runs again after a wait.
    Busy,
    /// A fault of the storage: the walk stops and runs again at the next start.
    Storage(String),
}

impl From<DataError> for Fault {
    fn from(error: DataError) -> Fault {
        match error {
            DataError::Busy => Fault::Busy,
            error => Fault::Storage(error.code().to_string()),
        }
    }
}

impl From<WriteError> for Fault {
    fn from(error: WriteError) -> Fault {
        match error {
            WriteError::Busy => Fault::Busy,
            error => Fault::Storage(error.code().to_string()),
        }
    }
}

impl From<ferrobase_data::QueryError> for Fault {
    fn from(error: ferrobase_data::QueryError) -> Fault {
        match error {
            ferrobase_data::QueryError::Stopped => Fault::Busy,
            error => Fault::Storage(error.to_string()),
        }
    }
}

/// Runs the steps of `walk` until it is done, the server stops it, or a fault of the storage stops it (the next start
/// runs it again).
async fn run(cx: Arc<PackageContext>, entry: FileEntry, walk: WalkRow) {
    let limit = step_limit();
    let data = match user_handle(&cx, &walk).await {
        Ok(Some(data)) => data,
        Ok(None) => {
            let (db, id) = (cx.db().clone(), walk.id.clone());
            let _ = tokio::task::spawn_blocking(move || db.write(move |tx| finish(tx, &id))).await;
            return;
        }
        Err(()) => return,
    };
    let walker = Arc::new(Walker { data, db: cx.db().clone(), entry, walk });
    let mut steps = 0_usize;
    loop {
        if limit.is_some_and(|limit| steps >= limit) {
            return;
        }
        steps = steps.saturating_add(1);
        let step = walker.clone();
        match tokio::task::spawn_blocking(move || step.step()).await {
            Ok(Ok(Step::More)) => {}
            Ok(Ok(Step::Done)) => return,
            Ok(Err(Fault::Busy)) => tokio::time::sleep(BUSY_WAIT).await,
            Ok(Err(Fault::Storage(cause))) => {
                tracing::error!(event = "dav_walk_failed", walk = %walker.walk.id, cause, "a step of a walk below a deleted folder failed; it runs again at the next start");
                return;
            }
            Err(_) => return,
        }
    }
}

/// The data handle of the deleting user of `walk`, with the role of the user now. `Ok(None)` (with a `warn` line) for a
/// user that is gone or disabled: the walk is dropped. `Err` when the user cannot be read now (no data parts, a stopped
/// read): the walk stays for the next start.
async fn user_handle(cx: &Arc<PackageContext>, walk: &WalkRow) -> Result<Option<PackageData>, ()> {
    let unread = || tracing::error!(event = "dav_walk_failed", walk = %walk.id, "the user of a walk cannot be read; it runs again at the next start");
    let Some(system) = cx.system() else {
        unread();
        return Err(());
    };
    let id = walk.user.clone();
    let Ok(Ok(row)) = tokio::task::spawn_blocking(move || system.get("users", &id)).await else {
        unread();
        return Err(());
    };
    let Some(row) = row.filter(|row| !matches!(row.get("disabled"), Some(Value::Bool(true)))) else {
        tracing::warn!(event = "dav_walk_dropped", walk = %walk.id, "the user of a walk is gone or disabled: the walk is dropped");
        return Ok(None);
    };
    let role = text_of(&row, "role").unwrap_or_default().to_string();
    cx.as_user(User::server(UserId::from(walk.user.as_str()), role)).map(Some).ok_or_else(unread)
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

/// The parts of one walk.
struct Walker {
    data: PackageData,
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

    /// The rows of the folder `folder` after the id `after`, in id order, at most [`PAGE`], as the user reads them.
    fn page(&self, folder: &str, after: Option<&str>) -> Result<Vec<Row>, Fault> {
        let mut filter = vec![Expr::Eq(self.field(&self.entry.parent), Box::new(Expr::Value(Scalar::Text(folder.to_string()))))];
        if let Some(after) = after {
            filter.push(Expr::Gt(self.field("id"), Box::new(Expr::Value(Scalar::Text(after.to_string())))));
        }
        let order = [OrderTerm { field: "id".to_string(), direction: Direction::Asc, nulls: Nulls::First }];
        Ok(self.data.find(&self.entry.items, Some(&Expr::And(filter)), &order, Some(PAGE))?)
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

    /// Writes `ops` (each the write of the row of the same index of `ids`) and the queue changes `queue` in one transaction.
    /// A rule or a hook that refuses one op makes the step write each op in its own transaction: a refused row stays as
    /// it is, with a `warn` line, and the queue changes go after them. A stale row makes the step run again. The second
    /// value is true when the user could not write a row.
    fn write(&self, ops: Vec<DataOp>, ids: Vec<String>, queue: Vec<QueueChange>) -> Result<(Step, bool), Fault> {
        let (walk, entry) = (self.walk.id.clone(), self.entry.name.clone());
        let done = if queue.iter().any(|change| matches!(change, QueueChange::Finish)) { Step::Done } else { Step::More };
        let all = (walk.clone(), entry.clone(), ids.clone(), queue.clone());
        let written = self.data.batch_also(ops.clone(), move |tx| {
            let (walk, entry, ids, queue) = all;
            Walker::changes_in(tx, &walk, &entry, &ids, &queue).map(Ok::<(), ()>)
        });
        match written {
            Ok(_) => return Ok((done, false)),
            Err(DataError::Stale) => return Ok((Step::More, false)),
            Err(DataError::Rule | DataError::Hook { .. }) => {}
            Err(error) => return Err(error.into()),
        }
        let mut refused = false;
        for (op, id) in ops.into_iter().zip(ids) {
            let (walk, entry, one) = (walk.clone(), entry.clone(), vec![id.clone()]);
            let written = self.data.batch_also(vec![op], move |tx| Walker::changes_in(tx, &walk, &entry, &one, &[]).map(Ok::<(), ()>));
            match written {
                Ok(_) => {}
                Err(DataError::Stale) => return Ok((Step::More, refused)),
                Err(DataError::Rule | DataError::Hook { .. }) => {
                    refused = true;
                    tracing::warn!(event = "dav_walk_refused", walk = %self.walk.id, row = %id, "the user cannot write a row below a deleted folder: it stays as it is");
                }
                Err(error) => return Err(error.into()),
            }
        }
        self.db.write(move |tx| Walker::changes_in(tx, &walk, &entry, &[], &queue))?;
        Ok((done, refused))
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
        let Some(column) = self.entry.deleted_at.clone() else { return self.end() };
        // A restore of the folder, or another trash of it, ends the walk: the rows below take the folder's new state from
        // the app.
        let root = self.data.get(&self.entry.items, &self.walk.root)?;
        if root.as_ref().and_then(|root| self.mark_of(root)) != Some(mark) {
            return self.end();
        }
        let Some(queued) = self.next_folder()? else { return self.end() };
        let page = self.page(&queued.folder, queued.after.as_deref())?;
        let (mut ops, mut ids, mut queue) = (Vec::new(), Vec::new(), Vec::new());
        for row in &page {
            let Some(id) = text_of(row, "id").map(str::to_string) else { continue };
            let own = self.mark_of(row);
            if own.is_none() {
                let set = Row::from([(column.clone(), Value::Int(mark))]);
                ops.push(DataOp::Update {
                    collection: self.entry.items.clone(),
                    id: id.clone(),
                    set,
                    version: crate::files::version_of(row),
                });
                ids.push(id.clone());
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
        Ok(self.write(ops, ids, queue)?.0)
    }

    /// A step of a hard delete with no cascade: the files of the deepest folder in the queue go, its folders go into the
    /// queue (deeper, so they come first), and a folder with no rows left goes; the walk ends with the folder of the
    /// DELETE. A row that the user cannot delete ends the walk with a `warn` line: its folders stay, as they must hold it.
    fn delete_step(&self) -> Result<Step, Fault> {
        let Some(queued) = self.next_folder()? else { return self.end() };
        let page = self.page(&queued.folder, None)?;
        let (mut ops, mut ids, mut queue) = (Vec::new(), Vec::new(), Vec::new());
        if page.is_empty() {
            let version = self.data.get(&self.entry.items, &queued.folder)?.as_ref().and_then(crate::files::version_of);
            ops.push(DataOp::Delete { collection: self.entry.items.clone(), id: queued.folder.clone(), version });
            ids.push(queued.folder.clone());
            queue.push(if queued.folder == self.walk.root { QueueChange::Finish } else { QueueChange::Drop { folder: queued.folder } });
        } else {
            for row in &page {
                let Some(id) = text_of(row, "id").map(str::to_string) else { continue };
                if self.is_folder(row) {
                    queue.push(QueueChange::Add { folder: id, depth: queued.depth.saturating_add(1) });
                } else {
                    ops.push(DataOp::Delete {
                        collection: self.entry.items.clone(),
                        id: id.clone(),
                        version: crate::files::version_of(row),
                    });
                    ids.push(id);
                }
            }
        }
        let (step, refused) = self.write(ops, ids, queue)?;
        if refused {
            return self.end();
        }
        Ok(step)
    }

    /// Ends the walk: its rows go.
    fn end(&self) -> Result<Step, Fault> {
        let id = self.walk.id.clone();
        self.db.write(move |tx| finish(tx, &id))?;
        Ok(Step::Done)
    }
}
