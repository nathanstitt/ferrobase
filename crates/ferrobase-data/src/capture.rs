//! Records each row change that SQLite makes on the writer connection, with the old and the new values.
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
};

use rusqlite::{
    Connection,
    hooks::PreUpdateCase,
    types::{Value as Stored, ValueRef},
};

use crate::{
    database::Change,
    names::CollectionName,
    scalar::{Row, Value},
    schema::{Collection, Schema},
};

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
}

impl Default for Capture {
    fn default() -> Self {
        Capture { buffer: Arc::default(), enabled: Arc::new(AtomicBool::new(true)) }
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
        conn.preupdate_hook(Some(move |_action, _db: &str, table: &str, case: &PreUpdateCase| {
            if table.starts_with('_') || !enabled.load(Ordering::SeqCst) {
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
/// A value that does not convert (the table lacks a constraint, or a trigger or raw SQL wrote it) makes
/// the whole row `None`, with an error in the log: the row is never sent with a wrong-typed value, and
/// rules are never evaluated on one. A change with no new row is a delete for a subscription that saw
/// the old row, so the row leaves the clients' view; its snapshot fails with a storage error too.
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

/// Maps the captured value lists to rows, in the order SQLite made the changes. A table that is not a collection is skipped.
pub fn to_changes(
    raw: Vec<RawChange>,
    schema: &Schema,
    tables: &BTreeMap<String, CollectionName>,
    columns: &BTreeMap<CollectionName, Vec<String>>,
) -> Vec<Change> {
    raw.into_iter()
        .filter_map(|change| {
            let name = tables.get(&change.table)?;
            let collection = schema.collections.get(name)?;
            let names = columns.get(name)?;
            let old = change.old.and_then(|values| to_row(values, names, name, collection));
            let new = change.new.and_then(|values| to_row(values, names, name, collection));
            // Neither row converts: there is nothing that can be sent.
            (old.is_some() || new.is_some()).then(|| Change { old, new, collection: name.clone() })
        })
        .collect()
}
