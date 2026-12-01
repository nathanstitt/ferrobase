//! Records each row change that SQLite makes on the writer connection, with the old and the new values.
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard},
};

use rusqlite::{Connection, hooks::PreUpdateCase, types::ValueRef};

use crate::{
    database::Change,
    names::CollectionName,
    scalar::{Row, Value},
    schema::{FieldType, Schema},
};

/// The values of one table row, by column index, as SQLite reported them.
#[derive(Debug, Clone, PartialEq)]
pub struct RawChange {
    pub table: String,
    pub old: Option<Vec<Value>>,
    pub new: Option<Vec<Value>>,
}

/// The buffer that the preupdate hook fills. The writer thread takes it after a commit.
#[derive(Clone, Default)]
pub struct Capture {
    buffer: Arc<Mutex<Vec<RawChange>>>,
}

fn lock(buffer: &Mutex<Vec<RawChange>>) -> MutexGuard<'_, Vec<RawChange>> {
    // A poisoned buffer holds plain values, so its content is still usable.
    buffer.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

// The hook can only be given a value that SQLite itself stored. The schema has no blob type, so a blob becomes null.
fn copy_value(value: rusqlite::Result<ValueRef<'_>>) -> Value {
    match value {
        Ok(ValueRef::Integer(i)) => Value::Int(i),
        Ok(ValueRef::Real(r)) => Value::Real(r),
        Ok(ValueRef::Text(t)) => Value::Text(String::from_utf8_lossy(t).into_owned()),
        Ok(ValueRef::Null | ValueRef::Blob(_)) | Err(_) => Value::Null,
    }
}

impl Capture {
    /// Installs the hook on the writer connection. The hook only copies values: it runs no SQL.
    pub fn install(&self, conn: &Connection) {
        let buffer = self.buffer.clone();
        conn.preupdate_hook(Some(move |_action, _db: &str, table: &str, case: &PreUpdateCase| {
            if table.starts_with('_') {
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

/// A row with the same keys as a snapshot row: the schema's fields and `_version`. A column that
/// the migration has and the schema does not declare stays on the server.
fn to_row(values: Vec<Value>, names: &[String], collection: &crate::schema::Collection) -> Row {
    names
        .iter()
        .zip(values)
        .filter(|(name, _)| collection.fields.contains_key(*name) || *name == "_version")
        .map(|(name, value)| {
            let value = match (collection.fields.get(name).map(|field| &field.field_type), value) {
                (Some(FieldType::Bool), Value::Int(i)) => Value::Bool(i != 0),
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "a real field holds an f64 like SQLite's REAL; an integer beyond 2^53 rounds, as SQLite rounds it"
                )]
                (Some(FieldType::Real), Value::Int(i)) => Value::Real(i as f64),
                // The column holds JSON text; text that does not parse stays text, as SQLite stored it.
                (Some(FieldType::Json), Value::Text(text)) => serde_json::from_str(&text).map_or(Value::Text(text), Value::Json),
                (_, value) => value,
            };
            (name.clone(), value)
        })
        .collect()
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
            Some(Change {
                old: change.old.map(|values| to_row(values, names, collection)),
                new: change.new.map(|values| to_row(values, names, collection)),
                collection: name.clone(),
            })
        })
        .collect()
}
