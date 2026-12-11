//! Records each row change that SQLite makes on the writer connection, with the old and the new values.
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use rusqlite::{Connection, hooks::PreUpdateCase, types::ValueRef};

use crate::{
    database::{Change, OldRow},
    names::{CollectionName, RowId},
    scalar::{Row, Value},
    schema::{Collection, Schema},
};

/// One value as SQLite reported it. Text is kept as its bytes: SQLite does not check that text is
/// UTF-8 (raw SQL can write any bytes), and the hook must not fail. `to_changes` converts it, where
/// text that is not UTF-8 is a value that does not convert.
#[derive(Debug, Clone, PartialEq)]
pub enum Stored {
    Null,
    Integer(i64),
    Real(f64),
    Text(Vec<u8>),
    Blob(Vec<u8>),
}

impl From<ValueRef<'_>> for Stored {
    fn from(value: ValueRef<'_>) -> Stored {
        match value {
            ValueRef::Null => Stored::Null,
            ValueRef::Integer(int) => Stored::Integer(int),
            ValueRef::Real(real) => Stored::Real(real),
            ValueRef::Text(bytes) => Stored::Text(bytes.to_vec()),
            ValueRef::Blob(bytes) => Stored::Blob(bytes.to_vec()),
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

/// The values of one table row, by column index, as SQLite reported them.
#[derive(Debug, Clone, PartialEq)]
pub struct RawChange {
    pub table: String,
    pub old: Option<Vec<Stored>>,
    pub new: Option<Vec<Stored>>,
}

/// The buffer that the preupdate hook fills. The writer thread takes it after a commit.
#[derive(Clone)]
pub struct Capture {
    buffer: Arc<Mutex<Vec<RawChange>>>,
    /// False while `Database::with_writer` runs its closure: the hook records nothing.
    enabled: Arc<AtomicBool>,
    /// The row changes of tables that are not bookkeeping (a name that does not start with `_`; the
    /// core collections such as `users` count) that the hook saw while recording was off.
    unrecorded: Arc<AtomicUsize>,
}

impl Default for Capture {
    fn default() -> Self {
        Capture { buffer: Arc::default(), enabled: Arc::new(AtomicBool::new(true)), unrecorded: Arc::new(AtomicUsize::new(0)) }
    }
}

fn lock(buffer: &Mutex<Vec<RawChange>>) -> MutexGuard<'_, Vec<RawChange>> {
    // A poisoned buffer holds plain values, so its content is still usable.
    buffer.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The hook copies the value as SQLite has it; `to_changes` converts it by the field type. A column
/// index that SQLite does not give (it never happens for an index below the column count) becomes null.
fn copy_value(value: rusqlite::Result<ValueRef<'_>>) -> Stored {
    value.map_or(Stored::Null, Stored::from)
}

impl Capture {
    /// Installs the hook on the writer connection. The hook only copies values: it runs no SQL.
    pub fn install(&self, conn: &Connection) {
        let buffer = self.buffer.clone();
        let enabled = self.enabled.clone();
        let unrecorded = self.unrecorded.clone();
        conn.preupdate_hook(Some(move |_action, _db: &str, table: &str, case: &PreUpdateCase| {
            if table.starts_with('_') {
                return;
            }
            if !enabled.load(Ordering::SeqCst) {
                unrecorded.fetch_add(1, Ordering::SeqCst);
                return;
            }
            let (old, new) = match case {
                PreUpdateCase::Insert(new) => {
                    (None, Some((0..new.get_column_count()).map(|i| copy_value(new.get_new_column_value(i))).collect()))
                }
                PreUpdateCase::Delete(old) => {
                    (Some((0..old.get_column_count()).map(|i| copy_value(old.get_old_column_value(i))).collect()), None)
                }
                PreUpdateCase::Update { old_value_accessor: old, new_value_accessor: new } => (
                    Some((0..old.get_column_count()).map(|i| copy_value(old.get_old_column_value(i))).collect()),
                    Some((0..new.get_column_count()).map(|i| copy_value(new.get_new_column_value(i))).collect()),
                ),
                PreUpdateCase::Unknown => return,
            };
            lock(&buffer).push(RawChange { table: table.to_string(), old, new });
        }));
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

    /// The number of changes recorded since the last `clear` or `take`.
    pub fn recorded(&self) -> usize {
        lock(&self.buffer).len()
    }

    /// Calls `visit` with each change recorded after the first `start`. The buffer is locked during
    /// the calls, so `visit` must run no SQL on the writer connection: the hook would wait for the lock.
    pub fn visit_since(&self, start: usize, visit: impl FnMut(&RawChange)) {
        lock(&self.buffer).iter().skip(start).for_each(visit);
    }

    pub fn clear(&self) {
        lock(&self.buffer).clear();
    }

    pub fn take(&self) -> Vec<RawChange> {
        std::mem::take(&mut *lock(&self.buffer))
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
fn to_row(values: Vec<Stored>, names: &[String], name: &CollectionName, collection: &Collection) -> Option<Row> {
    let mut row = Row::new();
    for (column, stored) in names.iter().zip(values) {
        let value = if column == "_version" {
            match stored {
                Stored::Integer(version) => Value::Int(version),
                _ => {
                    tracing::error!(collection = %name, field = "_version", "a change has a _version that is not an integer; its row is not sent");
                    return None;
                }
            }
        } else if let Some(field) = collection.fields.get(column) {
            match Value::from_stored(&field.field_type, ValueRef::from(&stored)) {
                Ok(value) => value,
                Err(error) => {
                    tracing::error!(collection = %name, field = %column, error = %error, "a change has a value that its field cannot hold; its row is not sent");
                    return None;
                }
            }
        } else {
            continue;
        };
        row.insert(column.clone(), value);
    }
    Some(row)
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

/// An update that changes the `id` (raw SQL or a trigger can do it) is the delete of the old id and the
/// insert of the new one: no client can follow a row to another id. Any other change stays as it is.
pub fn split_moved(change: RawChange, names: &[String]) -> Vec<RawChange> {
    let moved = match (&change.old, &change.new) {
        (Some(old), Some(new)) => matches!((id_in(old, names), id_in(new, names)), (Some(a), Some(b)) if a != b),
        _ => false,
    };
    if !moved {
        return vec![change];
    }
    let RawChange { table, old, new } = change;
    vec![RawChange { table: table.clone(), old, new: None }, RawChange { table, old: None, new }]
}

/// The changes of one row in a commit, merged: the values before the first change and after the last.
struct Merged {
    name: CollectionName,
    id: Option<String>,
    old: Option<Vec<Stored>>,
    new: Option<Vec<Stored>>,
}

/// Maps the captured value lists to rows, one change per row, in the order of each row's first
/// change. A table that is not a collection is skipped.
///
/// A row that SQLite changed more than once in the commit (a batch that inserts and then updates it,
/// a set-null update and the version raise of `Database::write`, or a delete then an insert of the same
/// `id`) gets one change: the row before its first change and the row after its last. So an insert
/// then an update is an insert of the last row, an update then a delete is a delete of the first old
/// row, an insert then a delete is no change, and a delete then an insert is an update. A row whose
/// `id` is not text is not merged; the write path never stores one.
pub fn to_changes(
    raw: Vec<RawChange>,
    schema: &Schema,
    tables: &BTreeMap<String, CollectionName>,
    columns: &BTreeMap<CollectionName, Vec<String>>,
) -> Vec<Change> {
    let mut merged: Vec<Merged> = Vec::new();
    let mut positions: BTreeMap<(CollectionName, String), usize> = BTreeMap::new();
    for change in raw {
        let Some(name) = tables.get(&change.table) else { continue };
        let Some(names) = columns.get(name) else { continue };
        for change in split_moved(change, names) {
            let id = raw_id(&change, names).map(str::to_string);
            let key = id.clone().map(|id| (name.clone(), id));
            if let Some(&position) = key.as_ref().and_then(|key| positions.get(key)) {
                merged[position].new = change.new;
                continue;
            }
            if let Some(key) = key {
                positions.insert(key, merged.len());
            }
            merged.push(Merged { name: name.clone(), id, old: change.old, new: change.new });
        }
    }
    merged
        .into_iter()
        .filter_map(|change| {
            let collection = schema.collections.get(&change.name)?;
            let names = columns.get(&change.name)?;
            let new = change.new.and_then(|values| to_row(values, names, &change.name, collection));
            let old = match change.old {
                None => OldRow::Absent,
                Some(values) => match (to_row(values, names, &change.name, collection), change.id) {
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
            (old != OldRow::Absent || new.is_some()).then(|| Change { old, new, collection: change.name })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names::PackageName;

    fn schema() -> Schema {
        let json = r#"{"formatVersion":5,"collections":{"items":{"fields":{"name":{"type":"text","required":false},"done":{"type":"bool","required":false}},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}}}}"#;
        Schema::from_compiled(&PackageName::parse("app").unwrap(), json).unwrap()
    }

    fn items() -> CollectionName {
        CollectionName::parse("app/items").unwrap()
    }

    /// The values of a row of `app_items`, in the column order `id, name, done, _version`. The id is
    /// `test_id(id)`.
    fn stored(id: &str, name: &str, done: i64, version: i64) -> Vec<Stored> {
        vec![
            Stored::Text(crate::test_id(id).into_bytes()),
            Stored::Text(name.as_bytes().to_vec()),
            Stored::Integer(done),
            Stored::Integer(version),
        ]
    }

    fn raw(old: Option<Vec<Stored>>, new: Option<Vec<Stored>>) -> RawChange {
        RawChange { table: "app_items".into(), old, new }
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
        Change { collection: items(), old, new }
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
            r#"CREATE TABLE "app_items" ("id" TEXT NOT NULL UNIQUE, "name" TEXT, "_doc" INTEGER PRIMARY KEY);
               CREATE TABLE "_app_items:fts_data" ("id" INTEGER PRIMARY KEY, "block" BLOB);
               CREATE TABLE "_app_items:fts_idx" ("segid" INTEGER, "term" TEXT, "pgno" INTEGER, PRIMARY KEY ("segid", "term"));
               CREATE TABLE "_app_items:fts_docsize" ("id" INTEGER PRIMARY KEY, "sz" BLOB);
               CREATE TRIGGER "_app_items:fts_ai" AFTER INSERT ON "app_items" BEGIN
                   INSERT INTO "_app_items:fts_data"("block") VALUES (new."name");
                   INSERT INTO "_app_items:fts_idx" VALUES (new."_doc", new."name", 1);
                   INSERT INTO "_app_items:fts_docsize" VALUES (new."_doc", NULL);
               END;
               CREATE TRIGGER "_app_items:fts_ad" AFTER DELETE ON "app_items" BEGIN
                   DELETE FROM "_app_items:fts_docsize" WHERE "id" = old."_doc";
               END;"#,
        )
        .unwrap();
        let capture = Capture::default();
        capture.install(&conn);
        conn.execute(r#"INSERT INTO "app_items"("id", "name") VALUES (?1, 'a')"#, [crate::test_id("i1")]).unwrap();
        conn.execute(r#"DELETE FROM "app_items""#, []).unwrap();
        let written: i64 = conn.query_row(r#"SELECT count(*) FROM "_app_items:fts_data""#, [], |r| r.get(0)).unwrap();
        assert_eq!(written, 1, "the trigger wrote to the shadow-named tables");
        let tables: Vec<String> = capture.take().into_iter().map(|change| change.table).collect();
        assert_eq!(tables, ["app_items", "app_items"]);
        // With recording off, only the change of `app_items` counts as unrecorded.
        capture.set_enabled(false);
        conn.execute(r#"INSERT INTO "app_items"("id", "name") VALUES (?1, 'b')"#, [crate::test_id("i2")]).unwrap();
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
        not_utf8[1] = Stored::Text(vec![0xff]);
        assert_eq!(convert(vec![raw(Some(not_utf8), None)]), vec![change(OldRow::Unreadable { id: crate::test_id("i1").into() }, None)]);
    }
}
