//! Records each row change that SQLite makes on the writer connection, with the old and the new values.
//!
//! The values of a row are an [`Image`]. Images share their values: a value of an image that is equal to the value in
//! the same column of the image before it (the old image of the same change, or the last image of the same row in the
//! transaction) is the same allocation, and an image that is equal in each column is the same image. So a row that a
//! transaction changes in a small column many times is held about once, and is counted once ([`Capture::counted`]).
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};

use rusqlite::{Connection, hooks::PreUpdateCase, types::ValueRef};

use crate::{
    database::{Change, Feed, OldRow, WriteError},
    names::{CollectionName, RowId},
    scalar::{Row, Value},
    schema::{Collection, Schema},
    session::{Operation, RecordChange},
};

/// One value as SQLite reported it. Text is kept as its bytes: SQLite does not check that text is
/// UTF-8 (raw SQL can write any bytes), and the hook must not fail. `to_changes` converts it, where
/// text that is not UTF-8 is a value that does not convert.
#[derive(Debug, Clone, PartialEq)]
pub enum Stored {
    Null,
    Integer(i64),
    Real(f64),
    Text(Arc<[u8]>),
    Blob(Arc<[u8]>),
}

/// The values of one table row, by column index. See the module for how images share their values.
pub type Image = Arc<[Stored]>;

impl From<ValueRef<'_>> for Stored {
    fn from(value: ValueRef<'_>) -> Stored {
        match value {
            ValueRef::Null => Stored::Null,
            ValueRef::Integer(int) => Stored::Integer(int),
            ValueRef::Real(real) => Stored::Real(real),
            ValueRef::Text(bytes) => Stored::Text(bytes.into()),
            ValueRef::Blob(bytes) => Stored::Blob(bytes.into()),
        }
    }
}

impl<'a> From<&'a Stored> for ValueRef<'a> {
    fn from(value: &'a Stored) -> ValueRef<'a> {
        match value {
            Stored::Null => ValueRef::Null,
            Stored::Integer(int) => ValueRef::Integer(*int),
            Stored::Real(real) => ValueRef::Real(*real),
            Stored::Text(bytes) => ValueRef::Text(bytes),
            Stored::Blob(bytes) => ValueRef::Blob(bytes),
        }
    }
}

/// The bytes of one value as the cap of a transaction counts it: the length of a text or a blob, 8 for a number, 0
/// for null.
fn stored_bytes(value: ValueRef<'_>) -> u64 {
    match value {
        ValueRef::Null => 0,
        ValueRef::Integer(_) | ValueRef::Real(_) => 8,
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => u64::try_from(bytes.len()).unwrap_or(u64::MAX),
    }
}

/// True when `stored` holds the value `value`: the same type and the same bytes. A real that is not a number is never
/// the same, so it is copied.
fn holds(stored: &Stored, value: ValueRef<'_>) -> bool {
    ValueRef::from(stored) == value
}

/// The counted bytes of an image with the values `value(0..count)` that is built on `base`: each value that `base`
/// does not hold in the same column. An image with no base of the same length counts each value.
fn image_bytes<'v>(count: i32, value: impl Fn(i32) -> ValueRef<'v>, base: Option<&[Stored]>) -> u64 {
    let base = base.filter(|base| i32::try_from(base.len()) == Ok(count));
    (0..count)
        .zip(0_usize..)
        .map(|(i, at)| {
            let value = value(i);
            if base.is_some_and(|base| holds(&base[at], value)) { 0 } else { stored_bytes(value) }
        })
        .sum()
}

/// The image with the values `value(0..count)`, built on `base`: `base` itself when it holds each value; else each
/// value that `base` holds is shared with it, and each other value is a copy.
fn image<'v>(count: i32, value: impl Fn(i32) -> ValueRef<'v>, base: Option<&Image>) -> Image {
    let Some(base) = base.filter(|base| i32::try_from(base.len()) == Ok(count)) else {
        return (0..count).map(|i| Stored::from(value(i))).collect();
    };
    if (0..count).zip(base.iter()).all(|(i, held)| holds(held, value(i))) {
        return base.clone();
    }
    (0..count)
        .zip(base.iter())
        .map(|(i, held)| {
            let value = value(i);
            if holds(held, value) { held.clone() } else { Stored::from(value) }
        })
        .collect()
}

/// One row change, with the values of the row before and after it as SQLite reported them.
#[derive(Debug, Clone, PartialEq)]
pub struct RawChange {
    pub table: String,
    pub old: Option<Image>,
    pub new: Option<Image>,
    /// True when a record write, or a foreign-key action of one, made the change; false for a change that only raw
    /// SQL made (spec section 10.4). `beforeCommit` and `after` hooks see only the rows that a record write touched.
    pub by_record: bool,
    /// What this change added to the count of the transaction ([`Capture::counted`]).
    pub bytes: u64,
    /// The rowid of the row after the change; of the deleted row for a delete. With `table` it is the key of the index.
    pub rowid: i64,
    /// The entry of the index that this change replaced: the change of the same row before it.
    pub prev: Option<usize>,
}

/// The changes of the transaction in order, and the last change of each row.
#[derive(Default)]
struct Log {
    changes: Vec<RawChange>,
    /// By table, then by rowid: the position in `changes` of the last change of the row. It is a hint: the hook compares
    /// each value before it shares it, so a stale or a missing entry costs a copy and never gives a wrong value. No
    /// entry names a position at or after the length of `changes`.
    last: HashMap<String, HashMap<i64, usize>>,
}

impl Log {
    /// The image of the row `rowid` of `table` after its last change; `None` when no change of it is known or the
    /// last one deleted it.
    fn prior(&self, table: &str, rowid: i64) -> Option<&Image> {
        let position = *self.last.get(table)?.get(&rowid)?;
        self.changes.get(position)?.new.as_ref()
    }

    fn push(&mut self, mut change: RawChange) {
        let position = self.changes.len();
        let rows = match self.last.get_mut(&change.table) {
            Some(rows) => rows,
            None => self.last.entry(change.table.clone()).or_default(),
        };
        change.prev = rows.insert(change.rowid, position);
        self.changes.push(change);
    }

    /// Removes the changes after the first `len`, and gives the bytes that they counted.
    fn truncate(&mut self, len: usize) -> u64 {
        let mut undone = 0_u64;
        while self.changes.len() > len {
            let Some(change) = self.changes.pop() else { break };
            undone = undone.saturating_add(change.bytes);
            let Some(rows) = self.last.get_mut(&change.table) else { continue };
            match change.prev.filter(|prev| *prev < len) {
                Some(prev) => {
                    rows.insert(change.rowid, prev);
                }
                None => {
                    rows.remove(&change.rowid);
                }
            }
        }
        undone
    }

    fn take(&mut self) -> Vec<RawChange> {
        self.last.clear();
        std::mem::take(&mut self.changes)
    }
}

/// The buffer that the preupdate hook fills. The writer thread takes it after a commit.
#[derive(Clone)]
pub struct Capture {
    buffer: Arc<Mutex<Log>>,
    /// False while `Database::with_writer` runs its closure: the hook records nothing.
    enabled: Arc<AtomicBool>,
    /// True while a raw statement of server code (or the stamping pass of a commit) runs: the hook records each
    /// change with `by_record = false`.
    raw: Arc<AtomicBool>,
    /// The row changes of tables that are not bookkeeping (a name that does not start with `_`; the
    /// core collections such as `users` count) that the hook saw while recording was off.
    unrecorded: Arc<AtomicUsize>,
    /// The row changes of `_jobs` that the hook saw while recording was off: a closure that adds a job must wake the
    /// job runner, which finds a new row only after a wake.
    jobs_unrecorded: Arc<AtomicUsize>,
    /// The counted bytes of the changes of the transaction ([`Capture::counted`]).
    bytes: Arc<AtomicU64>,
    /// True once `bytes` passed `cap`: the hook then keeps no more values, so the transaction cannot commit
    /// ([`Capture::check`]). Only `clear` and `take` reset it.
    over: Arc<AtomicBool>,
    /// The most counted bytes of one transaction (`Options::max_change_bytes`).
    cap: u64,
}

/// The table of the jobs (`crate::jobs::JOBS_DDL`).
const JOBS_TABLE: &str = "_jobs";

impl Default for Capture {
    fn default() -> Self {
        Capture {
            buffer: Arc::default(),
            enabled: Arc::new(AtomicBool::new(true)),
            raw: Arc::new(AtomicBool::new(false)),
            unrecorded: Arc::new(AtomicUsize::new(0)),
            jobs_unrecorded: Arc::new(AtomicUsize::new(0)),
            bytes: Arc::new(AtomicU64::new(0)),
            over: Arc::new(AtomicBool::new(false)),
            cap: u64::MAX,
        }
    }
}

/// The raw mark of a [`Capture`] while it lives: each change that the hook records is not a record change. The drop
/// puts the mark back as it was, also when the owner panics.
pub struct RawMark {
    raw: Arc<AtomicBool>,
    before: bool,
}

impl Drop for RawMark {
    fn drop(&mut self) {
        self.raw.store(self.before, Ordering::SeqCst);
    }
}

fn lock(buffer: &Mutex<Log>) -> MutexGuard<'_, Log> {
    // A poisoned buffer holds plain values, so its content is still usable.
    buffer.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The hook takes the value as SQLite has it; `to_changes` converts it by the field type. A column
/// index that SQLite does not give (it never happens for an index below the column count) is null.
fn given(value: rusqlite::Result<ValueRef<'_>>) -> ValueRef<'_> {
    value.unwrap_or(ValueRef::Null)
}

impl Capture {
    /// A capture that takes at most `cap` counted bytes in one transaction.
    pub fn capped(cap: u64) -> Capture {
        Capture { cap, ..Capture::default() }
    }

    /// The refusal of a transaction whose changes are over the cap. The hook cannot fail a statement, so each writer
    /// path asks this after a statement and before its commit.
    pub fn check(&self) -> Result<(), WriteError> {
        if self.over.load(Ordering::SeqCst) {
            return Err(WriteError::TooLarge { bytes: self.counted(), cap: self.cap });
        }
        Ok(())
    }

    /// Installs the hook on the writer connection. The hook only copies values: it runs no SQL.
    pub fn install(&self, conn: &Connection) {
        let buffer = self.buffer.clone();
        let enabled = self.enabled.clone();
        let raw = self.raw.clone();
        let unrecorded = self.unrecorded.clone();
        let jobs_unrecorded = self.jobs_unrecorded.clone();
        let (bytes, over, cap) = (self.bytes.clone(), self.over.clone(), self.cap);
        conn.preupdate_hook(Some(move |_action, _db: &str, table: &str, case: &PreUpdateCase| {
            if table.starts_with('_') {
                if table == JOBS_TABLE && !enabled.load(Ordering::SeqCst) {
                    jobs_unrecorded.fetch_add(1, Ordering::SeqCst);
                }
                return;
            }
            if !enabled.load(Ordering::SeqCst) {
                unrecorded.fetch_add(1, Ordering::SeqCst);
                return;
            }
            // The lock is free here: a reader holds it only while no statement runs.
            let mut log = lock(&buffer);
            // Counted before any copy, so that the values past the cap take no memory. A value that the image before
            // it holds is not counted: it is shared, not copied.
            let (size, rowid) = {
                let prior = |rowid: i64| log.prior(table, rowid).map(|image| &image[..]);
                match case {
                    PreUpdateCase::Insert(new) => {
                        (image_bytes(new.get_column_count(), |i| given(new.get_new_column_value(i)), None), new.get_new_row_id())
                    }
                    PreUpdateCase::Delete(old) => {
                        let rowid = old.get_old_row_id();
                        (image_bytes(old.get_column_count(), |i| given(old.get_old_column_value(i)), prior(rowid)), rowid)
                    }
                    PreUpdateCase::Update { old_value_accessor: old, new_value_accessor: new } => {
                        let before =
                            image_bytes(old.get_column_count(), |i| given(old.get_old_column_value(i)), prior(old.get_old_row_id()));
                        // The new image is built on the old one: a new value counts when the old value is another one.
                        let same_length = old.get_column_count() == new.get_column_count();
                        let after: u64 = (0..new.get_column_count())
                            .map(|i| {
                                let value = given(new.get_new_column_value(i));
                                if same_length && given(old.get_old_column_value(i)) == value { 0 } else { stored_bytes(value) }
                            })
                            .sum();
                        (before.saturating_add(after), new.get_new_row_id())
                    }
                    PreUpdateCase::Unknown => return,
                }
            };
            if bytes.fetch_add(size, Ordering::SeqCst).saturating_add(size) > cap {
                over.store(true, Ordering::SeqCst);
            }
            if over.load(Ordering::SeqCst) {
                return;
            }
            let (old, new) = match case {
                PreUpdateCase::Insert(new) => (None, Some(image(new.get_column_count(), |i| given(new.get_new_column_value(i)), None))),
                PreUpdateCase::Delete(old) => {
                    let prior = log.prior(table, old.get_old_row_id());
                    (Some(image(old.get_column_count(), |i| given(old.get_old_column_value(i)), prior)), None)
                }
                PreUpdateCase::Update { old_value_accessor: old, new_value_accessor: new } => {
                    let prior = log.prior(table, old.get_old_row_id());
                    let before = image(old.get_column_count(), |i| given(old.get_old_column_value(i)), prior);
                    let after = image(new.get_column_count(), |i| given(new.get_new_column_value(i)), Some(&before));
                    (Some(before), Some(after))
                }
                PreUpdateCase::Unknown => return,
            };
            // A change while the raw mark is on comes from a raw statement (or a trigger or a foreign-key action
            // that it fired); any other change from a record write or a foreign-key action of one.
            let by_record = !raw.load(Ordering::SeqCst);
            log.push(RawChange { table: table.to_string(), old, new, by_record, bytes: size, rowid, prev: None });
        }));
    }

    /// Turns the raw mark on until the returned value is dropped.
    pub fn raw_mark(&self) -> RawMark {
        let before = self.raw.swap(true, Ordering::SeqCst);
        RawMark { raw: self.raw.clone(), before }
    }

    /// Turns recording on or off. The writer thread is the one caller, so the order is plain.
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }

    /// The number of row changes of non-bookkeeping tables that the hook saw while recording was off,
    /// since the last call; the count starts again at 0.
    pub fn take_unrecorded(&self) -> usize {
        self.unrecorded.swap(0, Ordering::SeqCst)
    }

    /// The number of row changes of `_jobs` that the hook saw while recording was off, since the last call; the count
    /// starts again at 0.
    pub fn take_jobs_unrecorded(&self) -> usize {
        self.jobs_unrecorded.swap(0, Ordering::SeqCst)
    }

    /// The number of changes recorded since the last `clear` or `take`.
    pub fn recorded(&self) -> usize {
        lock(&self.buffer).changes.len()
    }

    /// Calls `visit` with each change recorded after the first `start`. The buffer is locked during
    /// the calls, so `visit` must run no SQL on the writer connection: the hook would wait for the lock.
    pub fn visit_since(&self, start: usize, visit: impl FnMut(&RawChange)) {
        lock(&self.buffer).changes.iter().skip(start).for_each(visit);
    }

    /// Reads the changes recorded so far, in order, with no copy of them. As for `visit_since`, `read` must run no SQL
    /// on the writer connection, and must not call the capture.
    pub fn read<R>(&self, read: impl FnOnce(&[RawChange]) -> R) -> R {
        read(&lock(&self.buffer).changes)
    }

    /// The number of changes recorded so far of the table `table` that a record write made (`by_record`).
    pub fn count_by_record(&self, table: &str) -> usize {
        lock(&self.buffer).changes.iter().filter(|change| change.by_record && change.table == table).count()
    }

    /// Forgets the changes after the first `len`: a savepoint that rolled back undid them.
    pub fn truncate(&self, len: usize) {
        let undone = lock(&self.buffer).truncate(len);
        self.bytes.fetch_sub(undone, Ordering::SeqCst);
    }

    /// Starts the count of the next transaction at zero.
    fn reset_count(&self) {
        self.bytes.store(0, Ordering::SeqCst);
        self.over.store(false, Ordering::SeqCst);
    }

    /// The counted bytes of the transaction so far: the length of each text and blob that the hook copied, and 8 for
    /// each number that it copied. A value that an image shares with the image before it counts nothing.
    pub fn counted(&self) -> u64 {
        self.bytes.load(Ordering::SeqCst)
    }

    pub fn clear(&self) {
        lock(&self.buffer).take();
        self.reset_count();
    }

    pub fn take(&self) -> Vec<RawChange> {
        self.reset_count();
        lock(&self.buffer).take()
    }
}

/// The collection of each table name. The preupdate hook names a table; this maps it back, with no string splitting.
pub fn table_names(schema: &Schema) -> BTreeMap<String, CollectionName> {
    schema.collections.keys().map(|name| (name.table(), name.clone())).collect()
}

/// The column names of each collection's table, in table order. A collection without a table (not migrated yet) is left out.
pub fn load_columns(conn: &Connection, schema: &Schema) -> rusqlite::Result<BTreeMap<CollectionName, Vec<String>>> {
    let mut columns = BTreeMap::new();
    for name in schema.collections.keys() {
        // The table name comes from a validated schema name, so it is safe as a quoted identifier.
        let mut statement = conn.prepare(&format!("PRAGMA table_info(\"{}\")", name.table()))?;
        let names = statement.query_map([], |r| r.get::<_, String>(1))?.collect::<rusqlite::Result<Vec<_>>>()?;
        if !names.is_empty() {
            columns.insert(name.clone(), names);
        }
    }
    Ok(columns)
}

/// A row with the same keys as a snapshot row: the schema's fields and `_version`, each value
/// converted by `Value::from_stored` as for a snapshot. A column that the migration has and the schema
/// does not declare stays on the server.
///
/// A value that does not convert (the table lacks a constraint, or raw SQL wrote it) makes the whole
/// row `None`, with an error in the log: the row is never sent with a wrong-typed value, and rules are
/// never evaluated on one. `to_changes` keeps the `id` of such an old row ([`OldRow::Unreadable`]); a
/// new row that does not convert leaves the clients' view, and its snapshot fails with a storage error.
fn to_row(values: &[Stored], names: &[String], name: &CollectionName, collection: &Collection) -> Option<Row> {
    match convert_row(values, names, collection) {
        Ok(row) => Some(row),
        Err(Unfit { field, reason }) => {
            tracing::error!(collection = %name, field = %field, error = %reason, "a change has a value that its field cannot hold; its row is not sent");
            None
        }
    }
}

/// The column of a row that does not convert, and why.
struct Unfit {
    field: String,
    reason: String,
}

/// The row of `to_row`, or the first column that does not convert.
fn convert_row(values: &[Stored], names: &[String], collection: &Collection) -> Result<Row, Unfit> {
    let mut row = Row::new();
    for (column, stored) in names.iter().zip(values) {
        let unfit = |reason: String| Unfit { field: column.clone(), reason };
        let value = if column == "_version" {
            match stored {
                Stored::Integer(version) => Value::Int(*version),
                _ => return Err(unfit("_version is not an integer".into())),
            }
        } else if let Some(field) = collection.fields.get(column) {
            Value::from_stored(&field.field_type, ValueRef::from(stored)).map_err(|error| unfit(error.to_string()))?
        } else {
            continue;
        };
        row.insert(column.clone(), value);
    }
    Ok(row)
}

/// Each row of a collection that the changes after the first `start` left (a new row of an insert or an update)
/// must be one that the change feed can send and that a snapshot can read: a text `id` that is a ULID, and a value
/// that its field can hold (a finite number for a `real`). A raw write runs no validation of the record path, so
/// this is the check that keeps a collection readable after it. Reads the capture only: no statement runs.
///
/// # Errors
///
/// `invalid_row` with the field of the first row that is not so.
pub(crate) fn check_new_rows(feed: &Feed<'_>, schema: &Schema, start: usize) -> Result<(), WriteError> {
    let mut problem = None;
    feed.capture.visit_since(start, |change| {
        if problem.is_some() {
            return;
        }
        let (Some(name), Some(values)) = (feed.tables.get(&change.table), change.new.as_ref()) else { return };
        let (Some(collection), Some(names)) = (schema.collections.get(name), feed.columns.get(name)) else { return };
        let invalid =
            |field: &str, message: String| WriteError::InvalidRow { collection: name.clone(), message, field: Some(field.into()) };
        if !id_in(values, names).is_some_and(crate::names::is_ulid) {
            problem = Some(invalid("id", "a raw write left a row whose id is not a ULID (26 characters, upper case)".into()));
            return;
        }
        match convert_row(values, names, collection) {
            Err(Unfit { field, reason }) => {
                problem = Some(invalid(&field, format!("a raw write left a value that the field \"{field}\" cannot hold: {reason}")));
            }
            Ok(row) => {
                if let Some((field, _)) = row.iter().find(|(_, value)| matches!(value, Value::Real(real) if !real.is_finite())) {
                    problem = Some(invalid(
                        field,
                        format!("a raw write left a value that the field \"{field}\" cannot hold: a real that is not finite"),
                    ));
                }
            }
        }
    });
    problem.map_or(Ok(()), Err)
}

/// The `id` in a list of values, when it is UTF-8 text.
pub fn id_in<'a>(values: &'a [Stored], names: &[String]) -> Option<&'a str> {
    let index = names.iter().position(|column| column == "id")?;
    match values.get(index)? {
        Stored::Text(id) => std::str::from_utf8(id).ok(),
        _ => None,
    }
}

/// The `id` of the row of a captured change, when its table is a collection and the `id` is UTF-8 text.
/// An update that changed the `id` gives the old one (see `split_moved`).
pub fn raw_id<'a>(change: &'a RawChange, names: &[String]) -> Option<&'a str> {
    id_in(change.old.as_ref().or(change.new.as_ref())?, names)
}

/// One captured change, with its images owned (`Image`) or borrowed from the capture (`&Image`).
struct Edit<'t, V> {
    table: Cow<'t, str>,
    old: Option<V>,
    new: Option<V>,
    by_record: bool,
}

impl<'t> Edit<'t, &'t Image> {
    fn of(change: &'t RawChange) -> Self {
        let table = Cow::Borrowed(change.table.as_str());
        Edit { table, old: change.old.as_ref(), new: change.new.as_ref(), by_record: change.by_record }
    }
}

/// The old and new values of a change, in one or two parts. An update that changes the `id` (raw SQL or a trigger can
/// do it) is the delete of the old id and the insert of the new one: no client can follow a row to another id. Any
/// other change stays as it is.
fn split_moved<V: AsRef<[Stored]>>(old: Option<V>, new: Option<V>, names: &[String]) -> [Option<(Option<V>, Option<V>)>; 2] {
    let moved = match (&old, &new) {
        (Some(old), Some(new)) => {
            matches!((id_in(old.as_ref(), names), id_in(new.as_ref(), names)), (Some(a), Some(b)) if a != b)
        }
        _ => false,
    };
    if moved { [Some((old, None)), Some((None, new))] } else { [Some((old, new)), None] }
}

/// The changes of one row in a commit, merged: the values before the first change and after the last.
struct Merged<V> {
    name: CollectionName,
    id: Option<String>,
    old: Option<V>,
    new: Option<V>,
    /// True when a record write touched the row in one of its changes at least.
    by_record: bool,
}

/// One change for each row, in the order of each row's first change: the values before its first change and after
/// its last. A table that is not a collection is skipped. A row whose `id` is not text is not merged; the write
/// path never stores one.
fn merge<'t, V: AsRef<[Stored]>>(
    edits: impl IntoIterator<Item = Edit<'t, V>>,
    tables: &BTreeMap<String, CollectionName>,
    columns: &BTreeMap<CollectionName, Vec<String>>,
) -> Vec<Merged<V>> {
    let mut merged: Vec<Merged<V>> = Vec::new();
    let mut positions: BTreeMap<(CollectionName, String), usize> = BTreeMap::new();
    for Edit { table, old, new, by_record } in edits {
        let Some(name) = tables.get(table.as_ref()) else { continue };
        let Some(names) = columns.get(name) else { continue };
        for (old, new) in split_moved(old, new, names).into_iter().flatten() {
            let id = old.as_ref().or(new.as_ref()).and_then(|values| id_in(values.as_ref(), names)).map(str::to_string);
            let key = id.clone().map(|id| (name.clone(), id));
            if let Some(&position) = key.as_ref().and_then(|key| positions.get(key)) {
                merged[position].new = new;
                merged[position].by_record |= by_record;
                continue;
            }
            if let Some(key) = key {
                positions.insert(key, merged.len());
            }
            merged.push(Merged { name: name.clone(), id, old, new, by_record });
        }
    }
    merged
}

/// Maps the captured value lists to rows, one change per row, in the order of each row's first
/// change. A table that is not a collection is skipped.
///
/// A row that SQLite changed more than once in the commit (a batch that inserts and then updates it,
/// a set-null update and the version raise of `Database::write`, or a delete then an insert of the same
/// `id`) gets one change: the row before its first change and the row after its last. So an insert
/// then an update is an insert of the last row, an update then a delete is a delete of the first old
/// row, an insert then a delete is no change, and a delete then an insert is an update. A row whose
/// `id` is not text is not merged; the write path never stores one. The change is `by_record` when a record
/// write touched the row in one of its changes.
pub fn to_changes(
    raw: Vec<RawChange>,
    schema: &Schema,
    tables: &BTreeMap<String, CollectionName>,
    columns: &BTreeMap<CollectionName, Vec<String>>,
) -> Vec<Change> {
    // The images move: each is dropped once its row is converted, so a change is not held twice.
    let edits = raw.into_iter().map(|RawChange { table, old, new, by_record, .. }| Edit { table: table.into(), old, new, by_record });
    merge(edits, tables, columns)
        .into_iter()
        .filter_map(|change| {
            let collection = schema.collections.get(&change.name)?;
            let names = columns.get(&change.name)?;
            let new = change.new.and_then(|values| to_row(&values, names, &change.name, collection));
            let old = match change.old {
                None => OldRow::Absent,
                Some(values) => match (to_row(&values, names, &change.name, collection), change.id) {
                    (Some(row), _) => OldRow::Row(row),
                    // The clients that held the row must still lose it or get its new row.
                    (None, Some(id)) => OldRow::Unreadable { id: RowId::from(id.as_str()) },
                    (None, None) => {
                        tracing::error!(collection = %change.name, "a changed row has no text id; its change is not sent");
                        return None;
                    }
                },
            };
            // No row before and none to send after: no client holds it.
            (old != OldRow::Absent || new.is_some()).then(|| Change { old, new, collection: change.name, by_record: change.by_record })
        })
        .collect()
}

/// Whether the changes recorded so far leave a row other than it was at the start of the transaction. A row that the
/// transaction made and removed is no change, and so is a row whose values at the end are its values at the start,
/// apart from the bookkeeping columns (a name that starts with `_`: `_version` and `_seq`, which only the write path
/// sets). A transaction with no net change makes no commit, as an empty one: its rollback leaves every row as it was,
/// with its `_version` and `_seq`. A change of a table that is not a collection (or whose columns are not known)
/// counts as a change. Reads the capture only: no statement runs.
pub(crate) fn has_net_change(feed: &Feed<'_>) -> bool {
    let known = |table: &str| feed.tables.get(table).and_then(|name| feed.columns.get(name)).is_some();
    feed.capture.read(|raw| {
        raw.iter().any(|change| !known(&change.table))
            || merge(raw.iter().map(Edit::of), feed.tables, feed.columns).iter().any(|merged| match (merged.old, merged.new) {
                (None, None) => false,
                (Some(old), Some(new)) => feed.columns.get(&merged.name).is_none_or(|names| !same_values(old, new, names)),
                _ => true,
            })
    })
}

/// The changes of the table of `collection` so far, merged, with the values borrowed from the capture; `read` gets them
/// while the capture is locked (see `Capture::read`).
fn read_changes_of<R>(feed: &Feed<'_>, collection: &CollectionName, read: impl for<'c> FnOnce(Vec<Merged<&'c Image>>) -> R) -> R {
    let table = collection.table();
    feed.capture.read(|raw| read(merge(raw.iter().filter(|change| change.table == table).map(Edit::of), feed.tables, feed.columns)))
}

/// Whether two value lists of one table hold the same values in each column whose name does not start with `_`.
fn same_values(old: &[Stored], new: &[Stored], names: &[String]) -> bool {
    old.len() == names.len()
        && new.len() == names.len()
        && names.iter().zip(old.iter().zip(new)).all(|(name, (old, new))| name.starts_with('_') || old == new)
}

/// The changes of `collection` so far, as a `beforeCommit` hook gets them (spec section 9.3): the capture's view
/// (the merge of `to_changes`), one entry for each record that a record write or a foreign-key action of one
/// touched, in the order of each record's first change. A record that the transaction made and removed is no
/// change. A row that only raw SQL changed is left out before its values are read. Reads the capture only: no
/// statement runs.
///
/// A row with a value that its field cannot hold can only come from outside server code (`Database::with_writer`,
/// a migration, an edit of the file): a raw statement that leaves such a value is refused with `invalid_row`
/// (`check_new_rows`). For such a row:
/// - A record update or delete of it fails before this function, when `read_row` reads it (`storage`).
/// - A foreign-key action of a record write (a cascade delete, a set-null) on it gets here when its collection has a
///   `beforeCommit` hook: the hook input cannot be built, so the write fails with `ServerError` and rolls back. With
///   no hook the commit stands, and its change has the old row as `OldRow::Unreadable`.
/// - A raw statement can repair it: a raw change is left out here, so its unreadable old row is never read. A record
///   write of the same row in the same transaction merges with the raw change and fails as above.
///
/// # Errors
///
/// `ServerError` when a row that a record write touched has no text id, or a value that its field cannot hold: the
/// hook must not get a record that is not the stored one.
pub(crate) fn record_changes(feed: &Feed<'_>, schema: &Schema, collection: &CollectionName) -> Result<Vec<RecordChange>, WriteError> {
    let (Some(spec), Some(names)) = (schema.collections.get(collection), feed.columns.get(collection)) else { return Ok(Vec::new()) };
    let unreadable =
        || WriteError::ServerError(format!("collection \"{collection}\": a changed row cannot be read for its beforeCommit hook"));
    read_changes_of(feed, collection, |merged| {
        let mut changes = Vec::new();
        for merged in merged {
            if !merged.by_record {
                continue;
            }
            let row = |values: Option<&Image>| match values {
                None => Ok(None),
                Some(values) => to_row(values, names, collection, spec).map(Some).ok_or_else(unreadable),
            };
            let (old, record) = (row(merged.old)?, row(merged.new)?);
            let operation = match (&old, &record) {
                (None, None) => continue,
                (None, Some(_)) => Operation::Create,
                (Some(_), Some(_)) => Operation::Update,
                (Some(_), None) => Operation::Delete,
            };
            let id = merged.id.ok_or_else(unreadable)?;
            changes.push(RecordChange { operation, id: RowId::from(id.as_str()), record, old });
        }
        Ok(changes)
    })
}

/// The changes of `collection` so far, as the audit log records them: as [`record_changes`], but with each change, also
/// one that only raw SQL made (a raw statement writes records too). A record that the transaction made and removed is
/// no change. Reads the capture only: no statement runs.
///
/// A row with a value that its field cannot hold, or with no text id, comes only from outside server code (see
/// [`record_changes`]). The audit log fails closed: such a change fails the commit, so no change of a registered
/// collection commits with no audit row. The cost: a raw statement that repairs such a row is refused too.
///
/// # Errors
///
/// `storage` (`audit_unrecordable` in its message and in the log, with the collection and the record) for a changed row
/// that cannot be read.
pub(crate) fn audit_changes(feed: &Feed<'_>, schema: &Schema, collection: &CollectionName) -> Result<Vec<RecordChange>, WriteError> {
    let (Some(spec), Some(names)) = (schema.collections.get(collection), feed.columns.get(collection)) else { return Ok(Vec::new()) };
    let unrecordable = |record: Option<&str>| {
        tracing::error!(
            code = "audit_unrecordable",
            collection = %collection,
            record = record.unwrap_or_default(),
            "a changed row of a registered collection cannot be read for the audit log; the commit is refused"
        );
        WriteError::Storage(format!(
            "audit_unrecordable: a changed row of the collection \"{collection}\" cannot be read for the audit log"
        ))
    };
    read_changes_of(feed, collection, |merged| {
        let mut changes = Vec::new();
        for merged in merged {
            let id = merged.id.as_deref();
            let row = |values: Option<&Image>| match values {
                None => Ok(None),
                Some(values) => to_row(values, names, collection, spec).map(Some).ok_or_else(|| unrecordable(id)),
            };
            let (old, record) = (row(merged.old)?, row(merged.new)?);
            let operation = match (&old, &record) {
                (None, None) => continue,
                (None, Some(_)) => Operation::Create,
                (Some(_), Some(_)) => Operation::Update,
                (Some(_), None) => Operation::Delete,
            };
            let id = id.ok_or_else(|| unrecordable(None))?;
            changes.push(RecordChange { operation, id: RowId::from(id), record, old });
        }
        Ok(changes)
    })
}

/// One change of a collection with `after` hooks, for the rows of its runs (`crate::after_rows`).
pub(crate) enum HookedChange {
    /// The change, with its rows as their fields hold them. An old row that does not convert is its id only.
    Read { collection: CollectionName, change: RecordChange },
    /// A change with no text id, with a new row that does not convert, or of a collection that the schema or the
    /// columns do not know.
    Unreadable { collection: CollectionName, operation: Operation },
}

/// The changes so far that a record write touched (`by_record`) of each collection for which `hooked` is true, as the
/// `after` hooks get them: the capture's view (the merge of `to_changes`), in the order of each record's first change
/// over all tables. A record that the transaction made and removed is no change. A row of another collection, and a
/// row that only raw SQL changed, is left out before its values are read. Reads the capture only: no statement runs.
///
/// A row that cannot be read is no error here (as it is for [`record_changes`]). An old row that does not convert gives
/// its id only, as `after::parts` of the JS runtime does; each other case is a [`HookedChange::Unreadable`], so that the
/// commit can stay with no run of its hooks.
pub(crate) fn hooked_changes(feed: &Feed<'_>, schema: &Schema, hooked: impl Fn(&CollectionName) -> bool) -> Vec<HookedChange> {
    feed.capture.read(|raw| hooked_of(merge(raw.iter().map(Edit::of), feed.tables, feed.columns), feed, schema, hooked))
}

/// The body of [`hooked_changes`] over the merged changes, borrowed from the capture (one copy of each row: `to_row`).
fn hooked_of(merged: Vec<Merged<&Image>>, feed: &Feed<'_>, schema: &Schema, hooked: impl Fn(&CollectionName) -> bool) -> Vec<HookedChange> {
    let mut changes = Vec::new();
    for merged in merged {
        if !merged.by_record || !hooked(&merged.name) {
            continue;
        }
        let operation = match (&merged.old, &merged.new) {
            (None, None) => continue,
            (None, Some(_)) => Operation::Create,
            (Some(_), Some(_)) => Operation::Update,
            (Some(_), None) => Operation::Delete,
        };
        let Merged { name, id, old, new, .. } = merged;
        let (Some(spec), Some(names), Some(id)) = (schema.collections.get(&name), feed.columns.get(&name), id) else {
            changes.push(HookedChange::Unreadable { collection: name, operation });
            continue;
        };
        // An old row that does not convert gives its id only, as the listener of the JS runtime gives it (`after::parts`):
        // the hooks still run for the change.
        let only_id = || -> Row { [("id".to_string(), Value::Text(id.clone()))].into() };
        let old = old.map(|values| to_row(values, names, &name, spec).unwrap_or_else(only_id));
        // `Some(None)`: a new row that does not convert. Its hooks do not run.
        let new = new.map(|values| to_row(values, names, &name, spec));
        if matches!(new, Some(None)) {
            changes.push(HookedChange::Unreadable { collection: name, operation });
            continue;
        }
        // The record of a delete is its last row; `write_rows` reads it from `old`.
        let change = RecordChange { operation, id: RowId::from(id.as_str()), record: new.flatten(), old };
        changes.push(HookedChange::Read { collection: name, change });
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names::PackageName;

    fn schema() -> Schema {
        let json = r#"{"formatVersion":7,"collections":{"items":{"fields":{"name":{"type":"text","required":false},"done":{"type":"bool","required":false}},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}}}}"#;
        Schema::from_compiled(&PackageName::parse("demo").unwrap(), json).unwrap()
    }

    fn items() -> CollectionName {
        CollectionName::parse("demo/items").unwrap()
    }

    /// The values of a row of `demo_items`, in the column order `id, name, done, _version`. The id is
    /// `test_id(id)`.
    fn stored(id: &str, name: &str, done: i64, version: i64) -> Vec<Stored> {
        vec![
            Stored::Text(crate::test_id(id).into_bytes().into()),
            Stored::Text(name.as_bytes().into()),
            Stored::Integer(done),
            Stored::Integer(version),
        ]
    }

    fn raw(old: Option<Vec<Stored>>, new: Option<Vec<Stored>>) -> RawChange {
        let (old, new) = (old.map(Image::from), new.map(Image::from));
        RawChange { table: "demo_items".into(), old, new, by_record: true, bytes: 0, rowid: 0, prev: None }
    }

    fn convert(raw: Vec<RawChange>) -> Vec<Change> {
        let schema = schema();
        let columns = BTreeMap::from([(items(), vec!["id".into(), "name".into(), "done".into(), "_version".into()])]);
        to_changes(raw, &schema, &table_names(&schema), &columns)
    }

    /// A row whose id is `test_id(id)`.
    fn row(id: &str, name: &str, version: i64) -> Row {
        [
            ("id".to_string(), Value::Text(crate::test_id(id))),
            ("name".to_string(), Value::Text(name.into())),
            ("done".to_string(), Value::Bool(false)),
            ("_version".to_string(), Value::Int(version)),
        ]
        .into()
    }

    fn change(old: OldRow, new: Option<Row>) -> Change {
        Change { collection: items(), old, new, by_record: true }
    }

    #[test]
    fn a_merged_change_is_by_record_when_one_of_its_changes_is() {
        let raw_sql = |old, new| RawChange { by_record: false, ..raw(old, new) };
        let a1 = || stored("i1", "a", 0, 1);
        let b2 = || stored("i1", "b", 0, 2);
        let only_raw = convert(vec![raw_sql(None, Some(a1())), raw_sql(Some(a1()), Some(b2()))]);
        assert_eq!(only_raw, vec![Change { by_record: false, ..change(OldRow::Absent, Some(row("i1", "b", 2))) }]);
        for mixed in
            [vec![raw(None, Some(a1())), raw_sql(Some(a1()), Some(b2()))], vec![raw_sql(None, Some(a1())), raw(Some(a1()), Some(b2()))]]
        {
            assert_eq!(convert(mixed), vec![change(OldRow::Absent, Some(row("i1", "b", 2)))]);
        }
    }

    #[test]
    fn the_changes_of_one_row_merge_into_one_with_the_first_old_row_and_the_last_new_row() {
        let a1 = || stored("i1", "a", 0, 1);
        let b2 = || stored("i1", "b", 0, 2);
        let c3 = || stored("i1", "c", 0, 3);
        let cases: Vec<(&str, Vec<RawChange>, Vec<Change>)> = vec![
            (
                "insert then update",
                vec![raw(None, Some(a1())), raw(Some(a1()), Some(b2()))],
                vec![change(OldRow::Absent, Some(row("i1", "b", 2)))],
            ),
            (
                "update then update",
                vec![raw(Some(a1()), Some(b2())), raw(Some(b2()), Some(c3()))],
                vec![change(OldRow::Row(row("i1", "a", 1)), Some(row("i1", "c", 3)))],
            ),
            (
                "update then delete",
                vec![raw(Some(a1()), Some(b2())), raw(Some(b2()), None)],
                vec![change(OldRow::Row(row("i1", "a", 1)), None)],
            ),
            ("insert then delete", vec![raw(None, Some(a1())), raw(Some(a1()), None)], vec![]),
            (
                "delete then insert",
                vec![raw(Some(b2()), None), raw(None, Some(a1()))],
                vec![change(OldRow::Row(row("i1", "b", 2)), Some(row("i1", "a", 1)))],
            ),
            (
                "another row between keeps the position of the first change",
                vec![raw(None, Some(a1())), raw(None, Some(stored("i2", "x", 0, 1))), raw(Some(a1()), Some(b2()))],
                vec![change(OldRow::Absent, Some(row("i1", "b", 2))), change(OldRow::Absent, Some(row("i2", "x", 1)))],
            ),
        ];
        for (case, raw, expected) in cases {
            assert_eq!(convert(raw), expected, "{case}");
        }
    }

    /// The hook reports each write of FTS5 to its shadow tables `_<table>:fts_*` (fact F2 of the part 1d spec,
    /// `tests/fts_facts.rs`), and the capture keeps none of them. The FTS5 SQL may stand only in the engine
    /// file, so this test writes to tables with the names of the shadow tables from a trigger, as FTS5 does.
    #[test]
    fn the_capture_ignores_the_shadow_tables_of_a_search_index() {
        let conn = crate::connection::open_in_memory().unwrap();
        conn.execute_batch(
            r#"CREATE TABLE "demo_items" ("id" TEXT NOT NULL UNIQUE, "name" TEXT, "_doc" INTEGER PRIMARY KEY);
               CREATE TABLE "_demo_items:fts_data" ("id" INTEGER PRIMARY KEY, "block" BLOB);
               CREATE TABLE "_demo_items:fts_idx" ("segid" INTEGER, "term" TEXT, "pgno" INTEGER, PRIMARY KEY ("segid", "term"));
               CREATE TABLE "_demo_items:fts_docsize" ("id" INTEGER PRIMARY KEY, "sz" BLOB);
               CREATE TRIGGER "_demo_items:fts_ai" AFTER INSERT ON "demo_items" BEGIN
                   INSERT INTO "_demo_items:fts_data"("block") VALUES (new."name");
                   INSERT INTO "_demo_items:fts_idx" VALUES (new."_doc", new."name", 1);
                   INSERT INTO "_demo_items:fts_docsize" VALUES (new."_doc", NULL);
               END;
               CREATE TRIGGER "_demo_items:fts_ad" AFTER DELETE ON "demo_items" BEGIN
                   DELETE FROM "_demo_items:fts_docsize" WHERE "id" = old."_doc";
               END;"#,
        )
        .unwrap();
        let capture = Capture::default();
        capture.install(&conn);
        conn.execute(r#"INSERT INTO "demo_items"("id", "name") VALUES (?1, 'a')"#, [crate::test_id("i1")]).unwrap();
        conn.execute(r#"DELETE FROM "demo_items""#, []).unwrap();
        let written: i64 = conn.query_row(r#"SELECT count(*) FROM "_demo_items:fts_data""#, [], |r| r.get(0)).unwrap();
        assert_eq!(written, 1, "the trigger wrote to the shadow-named tables");
        let tables: Vec<String> = capture.take().into_iter().map(|change| change.table).collect();
        assert_eq!(tables, ["demo_items", "demo_items"]);
        // With recording off, only the change of `demo_items` counts as unrecorded.
        capture.set_enabled(false);
        conn.execute(r#"INSERT INTO "demo_items"("id", "name") VALUES (?1, 'b')"#, [crate::test_id("i2")]).unwrap();
        assert_eq!(capture.take_unrecorded(), 1);
    }

    #[test]
    fn an_old_row_that_does_not_convert_keeps_its_id() {
        let bad = || stored("i1", "a", 2, 1);
        let deleted = convert(vec![raw(Some(bad()), None)]);
        assert_eq!(deleted, vec![change(OldRow::Unreadable { id: crate::test_id("i1").into() }, None)]);
        let repaired = convert(vec![raw(Some(bad()), Some(stored("i1", "a", 0, 2)))]);
        assert_eq!(repaired, vec![change(OldRow::Unreadable { id: crate::test_id("i1").into() }, Some(row("i1", "a", 2)))]);
        // An insert whose row does not convert was never sent: there is nothing to send.
        assert_eq!(convert(vec![raw(None, Some(bad()))]), vec![]);
        // Text that is not UTF-8 does not convert either.
        let mut not_utf8 = stored("i1", "a", 0, 1);
        not_utf8[1] = Stored::Text([0xff].into());
        assert_eq!(convert(vec![raw(Some(not_utf8), None)]), vec![change(OldRow::Unreadable { id: crate::test_id("i1").into() }, None)]);
    }

    /// A stored json text with a token key of serde_json does not convert: its row is unreadable.
    #[test]
    fn an_old_row_with_a_token_key_in_its_json_is_unreadable() {
        let json = r#"{"formatVersion":7,"collections":{"items":{"fields":{"data":{"type":"json","required":false}},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}}}}"#;
        let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), json).unwrap();
        let columns = BTreeMap::from([(items(), vec!["id".into(), "data".into(), "_version".into()])]);
        for marker in ["$serde_json::private::Number", "$serde_json::private::RawValue"] {
            let old = vec![
                Stored::Text(crate::test_id("i1").into_bytes().into()),
                Stored::Text(format!(r#"{{"{marker}":"1"}}"#).into_bytes().into()),
                Stored::Integer(1),
            ];
            let changes = to_changes(vec![raw(Some(old), None)], &schema, &table_names(&schema), &columns);
            assert_eq!(changes, vec![change(OldRow::Unreadable { id: crate::test_id("i1").into() }, None)], "{marker}");
        }
    }

    /// The operations of the hooked changes of `raw`, read with `schema`; `None` for an unreadable change. The tables and
    /// the columns come from [`schema()`].
    fn hooked(raw: Vec<RawChange>, schema: &Schema) -> Vec<(Operation, Option<RecordChange>)> {
        let capture = Capture::default();
        raw.into_iter().for_each(|change| lock(&capture.buffer).push(change));
        let known = self::schema();
        let tables = table_names(&known);
        let columns = BTreeMap::from([(items(), vec!["id".into(), "name".into(), "done".into(), "_version".into()])]);
        let (no_files, triggers, watched) =
            (BTreeMap::new(), crate::raw_sql::TriggerMap::default(), crate::departures::WatchSet::default());
        let feed = Feed {
            capture: &capture,
            tables: &tables,
            columns: &columns,
            file_fields: &no_files,
            auth_triggers: &[],
            access: None,
            triggers: &triggers,
            watched: &watched,
            audit: known.audit(),
            after: &crate::after_rows::AfterSet::default(),
            yjs_fields: &BTreeMap::new(),
        };
        hooked_changes(&feed, schema, |_| true)
            .into_iter()
            .map(|change| match change {
                HookedChange::Read { change, .. } => (change.operation, Some(change)),
                HookedChange::Unreadable { operation, .. } => (operation, None),
            })
            .collect()
    }

    /// A connection with the table `demo_items` and the row `i1` (a `name` of 10,000 bytes, `done` 0, `_version` 1),
    /// made before the capture is installed.
    fn wide() -> (Connection, Capture) {
        let conn = crate::connection::open_in_memory().unwrap();
        conn.execute_batch(r#"CREATE TABLE "demo_items" ("id" TEXT NOT NULL UNIQUE, "name" TEXT, "done" INTEGER, "_version" INTEGER)"#)
            .unwrap();
        conn.execute(r#"INSERT INTO "demo_items" VALUES (?1, ?2, 0, 1)"#, rusqlite::params![crate::test_id("i1"), "x".repeat(10_000)])
            .unwrap();
        let capture = Capture::default();
        capture.install(&conn);
        (conn, capture)
    }

    fn run(conn: &Connection, sql: &str) {
        conn.execute(sql, []).unwrap();
    }

    fn events(capture: &Capture) -> Vec<RawChange> {
        capture.read(<[RawChange]>::to_vec)
    }

    /// The bytes of the old image of the row of [`wide`]: the id, the name and two integers.
    const WIDE_ROW: u64 = 26 + 10_000 + 8 + 8;

    fn same_image(a: Option<&Image>, b: Option<&Image>) -> bool {
        matches!((a, b), (Some(a), Some(b)) if Arc::ptr_eq(a, b))
    }

    fn text_of(image: Option<&Image>, column: usize) -> Arc<[u8]> {
        match &image.unwrap()[column] {
            Stored::Text(bytes) => bytes.clone(),
            other => panic!("not a text: {other:?}"),
        }
    }

    #[test]
    fn an_update_counts_the_row_once_and_its_changed_values() {
        let (conn, capture) = wide();
        run(&conn, r#"UPDATE "demo_items" SET "done" = 1"#);
        assert_eq!(capture.counted(), WIDE_ROW + 8);
        run(&conn, r#"UPDATE "demo_items" SET "_version" = 2"#);
        assert_eq!(capture.counted(), WIDE_ROW + 8 + 8);
        let events = events(&capture);
        assert!(Arc::ptr_eq(&text_of(events[0].old.as_ref(), 1), &text_of(events[0].new.as_ref(), 1)), "the name is one allocation");
        assert!(same_image(events[1].old.as_ref(), events[0].new.as_ref()), "the old image of the second change is shared");
        assert_eq!(events[1].new.as_ref().unwrap()[3], Stored::Integer(2));
        assert_eq!(events[1].new.as_ref().unwrap()[2], Stored::Integer(1));
    }

    #[test]
    fn a_delete_after_an_update_shares_the_image() {
        let (conn, capture) = wide();
        run(&conn, r#"UPDATE "demo_items" SET "done" = 1"#);
        let before = capture.counted();
        run(&conn, r#"DELETE FROM "demo_items""#);
        assert_eq!(capture.counted(), before, "the delete copies nothing");
        let events = events(&capture);
        assert!(same_image(events[1].old.as_ref(), events[0].new.as_ref()));
        assert_eq!(events[1].new, None);
    }

    #[test]
    fn an_insert_then_an_update_counts_the_row_once() {
        let (conn, capture) = wide();
        conn.execute(r#"INSERT INTO "demo_items" VALUES (?1, ?2, 0, 1)"#, rusqlite::params![crate::test_id("i2"), "y".repeat(5_000)])
            .unwrap();
        assert_eq!(capture.counted(), 26 + 5_000 + 8 + 8);
        conn.execute(r#"UPDATE "demo_items" SET "done" = 1 WHERE "id" = ?1"#, [crate::test_id("i2")]).unwrap();
        assert_eq!(capture.counted(), 26 + 5_000 + 8 + 8 + 8);
        let events = events(&capture);
        assert!(same_image(events[1].old.as_ref(), events[0].new.as_ref()));
    }

    #[test]
    fn a_truncate_puts_the_count_and_the_index_back() {
        let (conn, capture) = wide();
        run(&conn, r#"UPDATE "demo_items" SET "done" = 1"#);
        let (mark, counted) = (capture.recorded(), capture.counted());
        conn.execute_batch("SAVEPOINT s").unwrap();
        run(&conn, r#"UPDATE "demo_items" SET "done" = 2"#);
        conn.execute_batch("ROLLBACK TO s").unwrap();
        capture.truncate(mark);
        assert_eq!(capture.counted(), counted);
        run(&conn, r#"UPDATE "demo_items" SET "done" = 3"#);
        let events = events(&capture);
        assert_eq!(events.len(), 2);
        assert!(same_image(events[1].old.as_ref(), events[0].new.as_ref()), "the image before the savepoint is shared");
        assert_eq!(capture.counted(), counted + 8);
    }

    #[test]
    fn a_change_while_recording_is_off_is_not_shared() {
        let (conn, capture) = wide();
        run(&conn, r#"UPDATE "demo_items" SET "done" = 1"#);
        capture.set_enabled(false);
        run(&conn, r#"UPDATE "demo_items" SET "name" = 'b'"#);
        capture.set_enabled(true);
        run(&conn, r#"UPDATE "demo_items" SET "done" = 2"#);
        let events = events(&capture);
        assert_eq!(events.len(), 2);
        assert_eq!(&*text_of(events[1].old.as_ref(), 1), b"b", "the old image holds the stored name");
        assert_eq!(events[1].old.as_ref().unwrap()[2], Stored::Integer(1));
    }

    #[test]
    fn to_changes_of_shared_images_gives_the_first_old_row_and_the_last_new_row() {
        let conn = crate::connection::open_in_memory().unwrap();
        conn.execute_batch(r#"CREATE TABLE "demo_items" ("id" TEXT NOT NULL UNIQUE, "name" TEXT, "done" INTEGER, "_version" INTEGER)"#)
            .unwrap();
        conn.execute(r#"INSERT INTO "demo_items" VALUES (?1, 'a', 0, 1)"#, [crate::test_id("i1")]).unwrap();
        let capture = Capture::default();
        capture.install(&conn);
        run(&conn, r#"UPDATE "demo_items" SET "name" = NULL"#);
        run(&conn, r#"UPDATE "demo_items" SET "_version" = 2"#);
        let mut after = row("i1", "a", 2);
        after.insert("name".into(), Value::Null);
        assert_eq!(convert(capture.take()), vec![change(OldRow::Row(row("i1", "a", 1)), Some(after))]);
        assert_eq!(capture.counted(), 0);
    }

    /// An old row that does not convert gives its id (as the listener of the JS runtime): the old row of a delete (its
    /// record in the context) and of an update. A new row that does not convert is unreadable, and an update stays an
    /// update.
    #[test]
    fn a_hooked_change_with_an_unreadable_old_row_keeps_its_id() {
        let mut not_utf8 = stored("i1", "a", 0, 1);
        not_utf8[1] = Stored::Text([0xff].into());
        let only_id: Row = [("id".to_string(), Value::Text(crate::test_id("i1")))].into();
        let id = RowId::from(crate::test_id("i1").as_str());
        let deleted = hooked(vec![raw(Some(not_utf8.clone()), None)], &schema());
        let delete = RecordChange { operation: Operation::Delete, id: id.clone(), record: None, old: Some(only_id.clone()) };
        assert_eq!(deleted, vec![(Operation::Delete, Some(delete))]);
        let updated = hooked(vec![raw(Some(not_utf8.clone()), Some(stored("i1", "b", 0, 2)))], &schema());
        let update = RecordChange { operation: Operation::Update, id, record: Some(row("i1", "b", 2)), old: Some(only_id) };
        assert_eq!(updated, vec![(Operation::Update, Some(update))]);
        let broken_new = hooked(vec![raw(Some(stored("i1", "a", 0, 1)), Some(not_utf8))], &schema());
        assert_eq!(broken_new, vec![(Operation::Update, None)]);
    }

    /// A hooked collection that the schema of the commit does not know is unreadable (its hooks log `after_hook_skipped`),
    /// never left out with no word.
    #[test]
    fn a_hooked_change_of_a_collection_that_the_schema_does_not_know_is_unreadable() {
        let other = r#"{"formatVersion":7,"collections":{"labels":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}}}}"#;
        let other = Schema::from_compiled(&PackageName::parse("demo").unwrap(), other).unwrap();
        let change = || vec![raw(None, Some(stored("i1", "a", 0, 1)))];
        assert_eq!(hooked(change(), &other), vec![(Operation::Create, None)]);
        // The twin: with the schema that knows it, the change is read.
        assert!(matches!(hooked(change(), &schema()).as_slice(), [(Operation::Create, Some(_))]));
    }
}
