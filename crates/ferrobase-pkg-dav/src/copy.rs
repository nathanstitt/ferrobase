//! The COPY of a folder tree (spec 13.2; the coordinator correction of Task 9). A COPY of a large folder is never
//! refused for its size: the COPY writes the tree in steps, each one transaction of at most [`PAGE`] rows, so that no
//! commit comes near the limit of a commit, and the request answers when all steps are done (RFC 4918 wants the result
//! complete at the answer).
//!
//! The steps run in a task of [`crate::tree::Walks`] (key `copy:<id>`), and the request waits for its end: a client that
//! goes away does not cut a COPY in the middle. `_dav_copies` records each COPY that is not done, in the transaction of
//! its first row.
//!
//! - When the entry has `deletedAt`, each new row has the staging mark there ([`STAGING_MARK`]: 1 ms after the epoch),
//!   so the copy stays out of each view of live rows while it lands. An app tells it from a trash by its value: it does
//!   not list it in a trash and does not let a user clear it (Task 9 fix round 1, I1; the `drive` example does both).
//!   The rows of a COPY are found from the root that `_dav_copies` records, never by the value. A last pass clears the
//!   mark, the root
//!   first and then each folder down the tree: an app may give a new or restored row the mark of its folder (the `drive`
//!   example does), so a row below can lose its mark only after its folder did. The pass is short, but between its first
//!   and its last commit a client can see the copy root with some rows below it not yet there.
//! - When the entry has no `deletedAt`, each row is visible when its step commits (a logged ruling of Task 9).
//!
//! A COPY that fails in the middle (a refusal of a rule or a hook, a fault of the server) and a COPY that a stop of the
//! server cut before its last pass are rolled back: the walk of a hard delete ([`crate::tree`], `mark` empty, `staged`
//! the staging mark) deletes the rows that landed and still have the mark, deepest first. A row that lost the mark, and
//! each row below it, stays (fix round 1, I1). A folder that holds such a row stays, and loses the staging mark
//! (re-review N-a). A COPY that a stop cut in its last pass ends the pass at the next start
//! ([`resume`]): its rows are all there.

use std::collections::{BTreeSet, VecDeque};
use std::sync::Arc;

use ferrobase_data::files::FileRecord;
use ferrobase_data::{Direction, Expr, Nulls, OrderTerm, Row, Scalar, User, Value, WriteError};
use ferrobase_packages::package_data::{DataError, DataOp, PackageData};
use serde_json::json;
use tokio::sync::oneshot;
use tracing::Instrument as _;

use crate::auth::server_error;
use crate::dead_props::DeadProps;
use crate::error::DavError;
use crate::files::{new_row_id, props_key, write_refusal};
use crate::hooks::{HookEvent, KIND_FILES, call_hook};
use crate::mapping::{FileEntry, Mapping};
use crate::methods::delete::Removal;
use crate::resolve::{blocking, read_error, text_of};
use crate::state::DavState;
use crate::tree::{self, WalkRow};

/// The most rows that one step reads and writes: the page of [`crate::tree`].
pub const PAGE: usize = tree::PAGE;

/// The `deletedAt` value of each row of a COPY that is not done (Task 9 fix round 1, I1): 1970-01-01T00:00:00.001Z.
/// An app does not list a row with it in a trash, and does not let a user clear it.
pub const STAGING_MARK: i64 = 1;

/// The phase of a COPY that writes its rows.
const COPYING: &str = "copy";

/// The phase of a COPY that clears its staging mark.
const CLEARING: &str = "clear";

/// One COPY of `_dav_copies`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyRow {
    /// The id of the COPY.
    pub id: String,
    /// The id of the copying user: each step writes as this user.
    pub user: String,
    /// The name of the file entry.
    pub entry: String,
    /// The id of the new folder at the target.
    pub root: String,
    /// The staging mark of each new row; `None` for an entry with no `deletedAt`.
    pub mark: Option<i64>,
}

/// Why a COPY did not end with all its rows.
#[derive(Debug)]
pub(crate) enum Ended {
    /// The row at the target changed between the read and the write of the first step: the request reads it again.
    Stale,
    /// A refusal, or a fault of the server, with its answer. The rows that landed are rolled back.
    Refused(DavError),
}

/// A tree COPY that a request starts: the new folder row (with the hook's columns), its target removal, and the source
/// folder whose rows go below it.
pub(crate) struct TreeCopy {
    /// The state of the package instance.
    pub(crate) state: Arc<DavState>,
    /// The mapping of the request.
    pub(crate) mapping: Arc<Mapping>,
    /// The copying user.
    pub(crate) user: User,
    /// The file entry.
    pub(crate) entry: FileEntry,
    /// The record of the COPY.
    pub(crate) record: CopyRow,
    /// The id of the source folder.
    pub(crate) source: String,
    /// The new folder row.
    pub(crate) root_row: Row,
    /// The removal of the row that the COPY replaces (`Overwrite: T`), in the transaction of the new folder row.
    pub(crate) removal: Option<Removal>,
}

/// The key of the task of the COPY `id` in [`crate::tree::Walks`].
fn copy_key(id: &str) -> String {
    format!("copy:{id}")
}

/// The most committed steps of one COPY, from the test seam of the binary (feature `test-support`): a COPY that ends after
/// them stands for a stop of the server in the middle of the COPY. With no seam: no limit.
fn step_limit() -> Option<usize> {
    #[cfg(feature = "test-support")]
    {
        std::env::var("FERROBASE_TEST_DAV_COPY_STEPS").ok().and_then(|steps| steps.parse().ok())
    }
    #[cfg(not(feature = "test-support"))]
    {
        None
    }
}

/// The count of the committed steps of one COPY, against [`step_limit`].
struct Steps {
    limit: Option<usize>,
    taken: usize,
}

impl Steps {
    /// Counts one committed step; `false` when the seam ends the COPY here.
    fn take(&mut self) -> bool {
        self.taken = self.taken.saturating_add(1);
        self.limit.is_none_or(|limit| self.taken < limit)
    }
}

fn storage(error: &rusqlite::Error) -> WriteError {
    WriteError::Storage(error.to_string())
}

/// The `beforeWrite` hook of the entry's package for a new row `name` (a folder when `folder`) in the folder `parent`
/// (`None`: the root folder of the entry), as `user` (spec 9.5): the columns that it adds, or its refusal.
///
/// # Errors
/// The status of a refusing hook; 500 for a failed hook.
pub(crate) async fn create_hook(
    state: &DavState,
    mapping: &Mapping,
    entry: &FileEntry,
    user: &User,
    parent: Option<&str>,
    name: &str,
    folder: bool,
) -> Result<Row, DavError> {
    let input = json!({
        "kind": KIND_FILES,
        "entry": entry.name,
        "user": user.id.as_str(),
        "resource": parent,
        "create": true,
        "index": {},
        "set": { entry.name_field.clone(): name, entry.parent.clone(): parent, entry.folder.clone(): folder },
    });
    let answer = call_hook(state, mapping, &entry.package, HookEvent::BeforeWrite, input, user).await?;
    Ok(answer.set.into_iter().map(|(key, value)| (key, Value::from_json(value))).collect())
}

/// A new stored file of `user` of the blob of the file of `row`, which `user` read (spec 13.2: a COPY shares the blob; the
/// write as the user attaches only a file of the user). `None` for a row with no file, or whose file is gone.
///
/// # Errors
/// 500 when the files service fails.
pub(crate) async fn duplicate_of(state: &DavState, entry: &FileEntry, row: &Row, user: &User) -> Result<Option<FileRecord>, DavError> {
    let Some(id) = text_of(row, &entry.file).map(str::to_string) else { return Ok(None) };
    let owner = user.id.clone();
    let Some(files) = state.cx.files() else {
        tracing::error!(event = "dav_no_data", "the binary gave the package no files service");
        return Err(server_error());
    };
    blocking(move || {
        let failed = |_| {
            tracing::error!(event = "dav_copy_failed", "the files service cannot copy the file of a row");
            server_error()
        };
        let Some(record) = files.get(&id).map_err(failed)? else { return Ok(None) };
        files.duplicate_for(&record, &owner).map(Some).map_err(failed)
    })
    .await
}

/// Starts `copy` in a task of the state's walks and gives the receiver of its end. A client that goes away does not stop
/// the task.
///
/// # Errors
/// 503 when the package stops (no task starts).
pub(crate) fn start(copy: TreeCopy) -> Result<oneshot::Receiver<Result<(), Ended>>, DavError> {
    let (done, ended) = oneshot::channel();
    let state = copy.state.clone();
    let key = copy_key(&copy.record.id);
    let span = state.cx.span();
    if state.walks.start(&key, run(copy, done).instrument(span)) { Ok(ended) } else { Err(DavError::Busy { retry_after: 1 }) }
}

/// The steps of a COPY: the new folder with the record, the rows below it, then the last pass. Its end goes to `done`; a
/// COPY that the seam ends sends nothing, as a stop of the server does.
async fn run(copy: TreeCopy, done: oneshot::Sender<Result<(), Ended>>) {
    let mut steps = Steps { limit: step_limit(), taken: 0 };
    let Some(data) = copy.state.cx.as_user(copy.user.clone()) else {
        tracing::error!(event = "dav_no_data", "the binary gave the package no data parts");
        let _ = done.send(Err(Ended::Refused(server_error())));
        return;
    };
    match copy.write_root(&data).await {
        Ok(()) => {}
        Err(ended) => {
            let _ = done.send(Err(ended));
            return;
        }
    }
    if !steps.take() {
        return;
    }
    match copy.copy_rows(&data, &mut steps).await {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            roll_back(&copy.state, &copy.entry, &copy.record).await;
            let _ = done.send(Err(Ended::Refused(error)));
            return;
        }
    }
    let ended = match copy.record.mark {
        Some(mark) => match clear(&copy.state, &data, &copy.entry, &copy.record, mark, &mut steps).await {
            Ok(true) => Ok(()),
            Ok(false) => return,
            Err(error) => Err(Ended::Refused(error)),
        },
        None => finish(&copy.state, &copy.record.id).await.map_err(Ended::Refused),
    };
    let _ = done.send(ended);
}

/// The folders that a tree COPY reads, in order: each source folder with the id of its copy.
///
/// The check `dav_into_itself` is by path only. A concurrent MOVE can put the target below the source after that check,
/// so a page of the source can hold the copy root, or a folder that this COPY made below it. Such a folder is not copied
/// and not read (final review M1): else each level makes a new copy root, and a COPY with no `deletedAt` does not end.
/// A file that this COPY made is below a made folder, so no source page holds it: only the folder ids are kept, and the
/// set grows with the folders of the COPY, not with its files (re-review N-b).
struct Folders {
    queue: VecDeque<(String, String)>,
    seen: BTreeSet<String>,
    /// The ids of the folders that this COPY made, the copy root first.
    made: BTreeSet<String>,
}

impl Folders {
    /// The queue of a COPY of the folder `source` to the new folder `root`.
    fn new(source: &str, root: &str) -> Folders {
        Folders {
            queue: VecDeque::from([(source.to_string(), root.to_string())]),
            seen: BTreeSet::from([source.to_string()]),
            made: BTreeSet::from([root.to_string()]),
        }
    }

    /// False for a folder `id` of a page that this COPY made: it is not copied.
    fn copies(&self, id: &str) -> bool {
        !self.made.contains(id)
    }

    /// Records the copy `new_id` of the folder `id` of a page (a file needs no record). A folder is read one time; a
    /// folder that this COPY made is not read.
    fn add(&mut self, id: &str, new_id: &str, folder: bool) {
        if !folder {
            return;
        }
        self.made.insert(new_id.to_string());
        if self.copies(id) && self.seen.insert(id.to_string()) {
            self.queue.push_back((id.to_string(), new_id.to_string()));
        }
    }

    /// The next source folder and the id of its copy.
    fn next(&mut self) -> Option<(String, String)> {
        self.queue.pop_front()
    }
}

impl TreeCopy {
    /// The first step: the removal of the target row, the new folder row and the record of the COPY, in one transaction as
    /// the user. Then the walk below a removed folder starts.
    async fn write_root(&self, data: &PackageData) -> Result<(), Ended> {
        let mut ops = self.removal.as_ref().map_or_default(|removal| removal.ops.clone());
        ops.push(DataOp::Insert { collection: self.entry.items.clone(), row: self.root_row.clone() });
        let (data, removal, record, now) = (data.clone(), self.removal.clone(), self.record.clone(), self.state.clock.now_ms());
        let (user, from, to) = (self.record.user.clone(), props_key(&self.entry, &self.source), props_key(&self.entry, &self.record.root));
        let written = blocking(move || {
            Ok(data.batch_also(ops, move |tx| {
                if let Some(removal) = &removal {
                    removal.also_in(tx)?;
                }
                record_in(tx, &record, now)?;
                DeadProps::copy_resource_in(tx, &user, &from, &to, now)?;
                Ok(Ok::<(), ()>(()))
            }))
        })
        .await
        .map_err(Ended::Refused)?;
        match written {
            Ok(_) => {}
            Err(DataError::Stale) => return Err(Ended::Stale),
            Err(error) => return Err(Ended::Refused(write_refusal(&error))),
        }
        if let Some(walk) = self.removal.as_ref().and_then(|removal| removal.walk.clone()) {
            tree::spawn(&self.state, self.entry.clone(), walk);
        }
        Ok(())
    }

    /// The rows below the source folder, as the user reads them (a row that the user cannot read, and a row in the trash,
    /// is not copied), one page of one folder in each step, each folder one time. `false` when the seam ends the COPY.
    async fn copy_rows(&self, data: &PackageData, steps: &mut Steps) -> Result<bool, DavError> {
        let mut folders = Folders::new(&self.source, &self.record.root);
        while let Some((source, target)) = folders.next() {
            let mut after: Option<String> = None;
            loop {
                let page = self.page(data, &source, after.as_deref()).await?;
                let Some(last) = page.last().and_then(|row| text_of(row, "id")).map(str::to_string) else { break };
                let mut inserts = Vec::with_capacity(page.len());
                let mut keys = Vec::with_capacity(page.len());
                for row in &page {
                    let Some((id, name)) = text_of(row, "id").zip(text_of(row, &self.entry.name_field)) else { continue };
                    if !folders.copies(id) {
                        continue;
                    }
                    let folder = matches!(row.get(&self.entry.folder), Some(Value::Bool(true)));
                    let new_id = new_row_id(&self.state)?;
                    let hooked = create_hook(&self.state, &self.mapping, &self.entry, &self.user, Some(&target), name, folder).await?;
                    let mut new = self.new_row(&new_id, &target, name, folder);
                    if !folder && let Some(record) = duplicate_of(&self.state, &self.entry, row, &self.user).await? {
                        new.insert(self.entry.file.clone(), Value::Text(record.id));
                    }
                    new.extend(hooked);
                    folders.add(id, &new_id, folder);
                    keys.push((props_key(&self.entry, id), props_key(&self.entry, &new_id)));
                    inserts.push(DataOp::Insert { collection: self.entry.items.clone(), row: new });
                }
                let (data, user, now) = (data.clone(), self.record.user.clone(), self.state.clock.now_ms());
                let written = blocking(move || {
                    Ok(data.batch_also(inserts, move |tx| {
                        for (from, to) in &keys {
                            DeadProps::copy_resource_in(tx, &user, from, to, now)?;
                        }
                        Ok(Ok::<(), ()>(()))
                    }))
                })
                .await?;
                if let Err(error) = written {
                    return Err(write_refusal(&error));
                }
                if !steps.take() {
                    return Ok(false);
                }
                if page.len() < PAGE {
                    break;
                }
                after = Some(last);
            }
        }
        Ok(true)
    }

    /// A new row `name` below `parent` of the user, with the staging mark.
    fn new_row(&self, id: &str, parent: &str, name: &str, folder: bool) -> Row {
        let entry = &self.entry;
        let mut row = Row::from([
            ("id".to_string(), Value::Text(id.to_string())),
            (entry.name_field.clone(), Value::Text(name.to_string())),
            (entry.parent.clone(), Value::Text(parent.to_string())),
            (entry.folder.clone(), Value::Bool(folder)),
            (entry.owner.clone(), Value::Text(self.record.user.clone())),
        ]);
        if let (Some(column), Some(mark)) = (&entry.deleted_at, self.record.mark) {
            row.insert(column.clone(), Value::Int(mark));
        }
        row
    }

    /// One page of the live rows of the folder `folder` after the id `after`, in id order, as the user reads them.
    async fn page(&self, data: &PackageData, folder: &str, after: Option<&str>) -> Result<Vec<Row>, DavError> {
        let mut filter = vec![eq(&self.entry.parent, folder)];
        filter.extend(after.map(|after| Expr::Gt(field("id"), text(after))));
        filter.extend(self.entry.deleted_at.as_ref().map(|column| Expr::IsNull(field(column))));
        let (data, items) = (data.clone(), self.entry.items.clone());
        blocking(move || data.find(&items, Some(&Expr::And(filter)), &by_id(), Some(PAGE)).map_err(|error| read_error(&error))).await
    }
}

fn field(name: &str) -> Box<Expr> {
    Box::new(Expr::Field(name.to_string()))
}

fn text(value: &str) -> Box<Expr> {
    Box::new(Expr::Value(Scalar::Text(value.to_string())))
}

fn eq(name: &str, value: &str) -> Expr {
    Expr::Eq(field(name), text(value))
}

fn by_id() -> [OrderTerm; 1] {
    [OrderTerm { field: "id".to_string(), direction: Direction::Asc, nulls: Nulls::First }]
}

/// Records `copy` in the open transaction `tx` (in the scope of the package), in the phase that writes its rows.
///
/// # Errors
/// A storage error of the statement.
pub fn record_in(tx: &rusqlite::Transaction<'_>, copy: &CopyRow, now: i64) -> Result<(), WriteError> {
    tx.execute(
        "INSERT INTO _dav_copies (id, user, entry, root, mark, phase, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![copy.id, copy.user, copy.entry, copy.root, copy.mark, COPYING, now],
    )
    .map(drop)
    .map_err(|error| storage(&error))
}

/// Deletes the record of the COPY `id`: it is done.
async fn finish(state: &DavState, id: &str) -> Result<(), DavError> {
    let (db, id) = (state.cx.db().clone(), id.to_string());
    blocking(move || {
        db.write(move |tx| tx.execute("DELETE FROM _dav_copies WHERE id = ?1", [&id]).map(drop).map_err(|error| storage(&error))).map_err(
            |_| {
                tracing::error!(event = "dav_copy_failed", "the record of a COPY cannot be deleted");
                server_error()
            },
        )
    })
    .await
}

/// The walk `id` that rolls `copy` back: a hard delete of its new folder that takes only the rows that still have the
/// staging mark of the COPY (with no `deletedAt`: each row).
fn roll_back_walk(id: String, copy: &CopyRow) -> WalkRow {
    WalkRow { id, user: copy.user.clone(), entry: copy.entry.clone(), root: copy.root.clone(), mark: None, staged: copy.mark }
}

/// Rolls `copy` back: its record becomes the walk of a hard delete of its new folder, in one transaction, and the walk
/// starts. When the record cannot be written it stays, and the next start rolls the COPY back.
async fn roll_back(state: &Arc<DavState>, entry: &FileEntry, copy: &CopyRow) {
    let Ok(id) = new_row_id(state) else { return };
    let walk = roll_back_walk(id, copy);
    if record_roll_back(state, copy, &walk).await {
        tree::spawn(state, entry.clone(), walk);
    }
}

/// Writes the roll-back walk `walk` of `copy` and deletes its record, in one transaction. `true` when it is written.
async fn record_roll_back(state: &DavState, copy: &CopyRow, walk: &WalkRow) -> bool {
    let (db, id, walk, now) = (state.cx.db().clone(), copy.id.clone(), walk.clone(), state.clock.now_ms());
    let written = ferrobase_spawn::spawn_blocking(move || {
        db.write(move |tx| {
            tree::record(tx, &walk, now)?;
            tx.execute("DELETE FROM _dav_copies WHERE id = ?1", [&id]).map(drop).map_err(|error| storage(&error))
        })
    })
    .await;
    let done = matches!(written, Ok(Ok(())));
    if done {
        tracing::info!(event = "dav_copy_rolled_back", copy = %copy.id, "the rows of a COPY that did not end are deleted");
    } else {
        tracing::error!(event = "dav_copy_failed", copy = %copy.id, "the roll back of a COPY cannot be recorded; it runs at the next start");
    }
    done
}

/// The last pass of a COPY with the staging mark `mark`: the mark goes from the new folder, then, one page of one folder
/// in each step, from each row below it that has it, down the tree. A row with another mark keeps it (it went to the trash
/// on its own). `false` when the seam ends the COPY.
///
/// # Errors
/// 503 or 500 for a fault of the server: the record stays in the phase of the pass, and the next start ends it.
async fn clear(
    state: &DavState,
    data: &PackageData,
    entry: &FileEntry,
    copy: &CopyRow,
    mark: i64,
    steps: &mut Steps,
) -> Result<bool, DavError> {
    let Some(column) = entry.deleted_at.clone() else { return finish(state, &copy.id).await.map(|()| true) };
    // The version of the read (fix round 1, M2): a row that changed since the read (a trash in that window) is stale, and
    // `unmark_page` reads it again.
    let unmark = |row: &Row| -> Option<DataOp> {
        Some(DataOp::Update {
            collection: entry.items.clone(),
            id: text_of(row, "id")?.to_string(),
            set: Row::from([(column.clone(), Value::Null)]),
            version: crate::files::version_of(row),
        })
    };
    // The root and the phase in one transaction; a root that changed since the read is read again one time.
    let mut written = Err(DataError::Stale);
    for _ in 0..2 {
        let (reader, items, root) = (data.clone(), entry.items.clone(), copy.root.clone());
        let root_row = blocking(move || reader.get(&items, &root).map_err(|error| read_error(&error))).await?;
        let ops: Vec<DataOp> = root_row.as_ref().filter(|row| mark_of(row, &column) == Some(mark)).and_then(unmark).into_iter().collect();
        let (writer, id) = (data.clone(), copy.id.clone());
        written = blocking(move || {
            Ok(writer.batch_also(ops, move |tx| {
                tx.execute("UPDATE _dav_copies SET phase = ?2 WHERE id = ?1", rusqlite::params![id, CLEARING])
                    .map(|_| Ok::<(), ()>(()))
                    .map_err(|error| storage(&error))
            }))
        })
        .await?
        .map(drop);
        if !matches!(written, Err(DataError::Stale)) {
            break;
        }
    }
    if let Err(error) = written {
        return Err(write_refusal(&error));
    }
    if !steps.take() {
        return Ok(false);
    }
    let mut queue = VecDeque::from([copy.root.clone()]);
    let mut seen = BTreeSet::from([copy.root.clone()]);
    while let Some(folder) = queue.pop_front() {
        let mut after: Option<String> = None;
        loop {
            let mut filter = vec![eq(&entry.parent, &folder)];
            filter.extend(after.as_deref().map(|after| Expr::Gt(field("id"), text(after))));
            let (reader, items) = (data.clone(), entry.items.clone());
            let page =
                blocking(move || reader.find(&items, Some(&Expr::And(filter)), &by_id(), Some(PAGE)).map_err(|error| read_error(&error)))
                    .await?;
            let Some(last) = page.last().and_then(|row| text_of(row, "id")).map(str::to_string) else { break };
            let mut ops = Vec::new();
            for row in &page {
                let Some(id) = text_of(row, "id") else { continue };
                let own = mark_of(row, &column);
                if own == Some(mark) {
                    ops.extend(unmark(row));
                }
                let folder = matches!(row.get(&entry.folder), Some(Value::Bool(true)));
                if folder && (own.is_none() || own == Some(mark)) && seen.insert(id.to_string()) {
                    queue.push_back(id.to_string());
                }
            }
            unmark_page(data, entry, &copy.id, mark, ops).await?;
            if !steps.take() {
                return Ok(false);
            }
            if page.len() < PAGE {
                break;
            }
            after = Some(last);
        }
    }
    finish(state, &copy.id).await.map(|()| true)
}

/// The mark of `row` in `column`.
fn mark_of(row: &Row, column: &str) -> Option<i64> {
    match row.get(column) {
        Some(Value::Int(mark)) => Some(*mark),
        _ => None,
    }
}

/// Clears the staging mark of the rows of `ops` (each with the version of the page read) in one transaction. When the
/// batch fails for a reason that is not a fault of the server, each row is written in its own transaction: a row that is
/// gone is skipped; a stale row is read again and, when it still has the staging mark `mark`, written one more time with
/// its new version, else skipped (a user's trash in that window stays, fix round 1, M2); a row that a rule or a hook
/// refuses gets one `dav_copy_row_failed` line (the COPY, the row id, the code) and keeps the mark. A `write_conflict`
/// (plan dav-4, Task 3e) is a fault of the server too: the COPY answers 503 with `Retry-After`.
async fn unmark_page(data: &PackageData, entry: &FileEntry, copy: &str, mark: i64, ops: Vec<DataOp>) -> Result<(), DavError> {
    if ops.is_empty() {
        return Ok(());
    }
    let (writer, all) = (data.clone(), ops.clone());
    match blocking(move || Ok(writer.batch(all))).await? {
        Ok(_) => return Ok(()),
        Err(error @ (DataError::Busy | DataError::Storage(_) | DataError::ReadOnly | DataError::WriteConflict)) => {
            return Err(write_refusal(&error));
        }
        Err(_) => {}
    }
    for op in ops {
        let DataOp::Update { id, set, collection, mut version } = op else { continue };
        for attempt in 0..2 {
            let (writer, one) =
                (data.clone(), DataOp::Update { collection: collection.clone(), id: id.clone(), set: set.clone(), version });
            match blocking(move || Ok(writer.batch(vec![one]))).await? {
                Ok(_) | Err(DataError::NotFound) => break,
                Err(error @ (DataError::Busy | DataError::Storage(_) | DataError::ReadOnly | DataError::WriteConflict)) => {
                    return Err(write_refusal(&error));
                }
                Err(DataError::Stale) if attempt == 0 => {
                    let (reader, items, row_id) = (data.clone(), collection.clone(), id.clone());
                    let again = blocking(move || reader.get(&items, &row_id).map_err(|error| read_error(&error))).await?;
                    let column = entry.deleted_at.as_deref().unwrap_or_default();
                    let Some(again) = again.filter(|row| mark_of(row, column) == Some(mark)) else {
                        tracing::debug!(event = "dav_copy_row_changed", copy = %copy, row = %id, "a row of a COPY lost its staging mark in the last pass: it keeps its state");
                        break;
                    };
                    version = crate::files::version_of(&again);
                }
                Err(error) => {
                    tracing::warn!(event = "dav_copy_row_failed", copy = %copy, row = %id, code = error.code(), "a row of a COPY keeps its staging mark");
                    break;
                }
            }
        }
    }
    Ok(())
}

/// Ends each COPY of `_dav_copies` that does not run in `state`: the COPYs that a stop of the server left in the middle.
/// A COPY in the phase that writes its rows is rolled back (its record becomes a walk, which [`tree::resume`] starts); a
/// COPY in its last pass ends the pass in a task. A COPY whose entry the mapping no longer has is dropped, with a `warn`
/// line.
pub async fn resume(state: &Arc<DavState>) {
    let db = state.cx.db().clone();
    let read = ferrobase_spawn::spawn_blocking(move || {
        db.read(|conn| {
            let mut statement = conn.prepare("SELECT id, user, entry, root, mark, phase FROM _dav_copies ORDER BY id")?;
            let rows = statement.query_map([], |row| {
                let copy = CopyRow { id: row.get(0)?, user: row.get(1)?, entry: row.get(2)?, root: row.get(3)?, mark: row.get(4)? };
                Ok((copy, row.get::<_, String>(5)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
    })
    .await;
    let Ok(Ok(copies)) = read else {
        tracing::error!(event = "dav_copy_failed", "the COPYs that did not end cannot be read; they end at the next start");
        return;
    };
    if copies.is_empty() {
        return;
    }
    let mapping = match state.mapping.current(state).await {
        Ok(mapping) => mapping,
        Err(error) => {
            tracing::error!(event = "dav_copy_failed", error = %error, "no mapping for the COPYs that did not end; they end at the next start");
            return;
        }
    };
    for (copy, phase) in copies {
        if state.walks.running(&copy_key(&copy.id)) {
            continue;
        }
        let Some(entry) = mapping.file(&copy.entry).cloned() else {
            tracing::warn!(event = "dav_copy_dropped", copy = %copy.id, "the entry of a COPY is gone: the COPY is dropped, and its staged rows stay hidden with the staging mark");
            let _ = finish(state, &copy.id).await;
            continue;
        };
        match (phase.as_str(), copy.mark) {
            (CLEARING, Some(mark)) => {
                let key = copy_key(&copy.id);
                let span = state.cx.span();
                state.walks.start(&key, end_clear(state.clone(), entry, copy, mark).instrument(span));
            }
            _ => {
                let Ok(id) = new_row_id(state) else { continue };
                record_roll_back(state, &copy, &roll_back_walk(id, &copy)).await;
            }
        }
    }
}

/// The last pass of a COPY that a stop of the server cut in that pass, as the copying user.
async fn end_clear(state: Arc<DavState>, entry: FileEntry, copy: CopyRow, mark: i64) {
    let data = match tree::user_handle(&state.cx, &copy.id, &copy.user).await {
        Ok(Some(data)) => data,
        Ok(None) => {
            let _ = finish(&state, &copy.id).await;
            return;
        }
        Err(()) => return,
    };
    let mut steps = Steps { limit: step_limit(), taken: 0 };
    if let Err(error) = clear(&state, &data, &entry, &copy, mark, &mut steps).await {
        tracing::error!(event = "dav_copy_failed", copy = %copy.id, error = %error, "the last pass of a COPY stops; it runs again at the next start");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The seam counts each committed step; with no limit each step goes on.
    #[test]
    fn the_steps_stop_at_the_limit() {
        let mut steps = Steps { limit: Some(2), taken: 0 };
        assert!(steps.take());
        assert!(!steps.take());
        let mut free = Steps { limit: None, taken: 0 };
        assert!((0..1000).all(|_| free.take()));
    }

    fn pair(source: &str, target: &str) -> Option<(String, String)> {
        Some((source.to_string(), target.to_string()))
    }

    /// Final review M1: a concurrent MOVE can put the copy root below the source after the `dav_into_itself` check. Then
    /// a page holds the copy root, and later a folder that this COPY made. No row that this COPY made is read as a
    /// source, so the COPY ends.
    #[test]
    fn a_copy_reads_no_folder_that_it_made() {
        let mut folders = Folders::new("source", "root");
        assert_eq!(folders.next(), pair("source", "root"));
        folders.add("sub", "sub-copy", true);
        folders.add("root", "root-copy", true);
        assert_eq!(folders.next(), pair("sub", "sub-copy"));
        folders.add("sub-copy", "sub-copy-copy", true);
        assert_eq!(folders.next(), None, "no folder that this COPY made is read");
        for made in ["root", "sub-copy", "root-copy"] {
            assert!(!folders.copies(made), "{made} is not copied");
        }
        assert!(folders.copies("sub"), "a source row is copied");
        // Re-review N-b: only a made folder can come back as a source, so the set holds only folder ids.
        folders.add("file", "file-copy", false);
        assert_eq!(folders.made.len(), 4, "the made folders only: {:?}", folders.made);
    }
}
