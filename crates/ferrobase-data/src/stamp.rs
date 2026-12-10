//! The stamping pass of a write batch (spec section 7): after the last op, each collection row that
//! the batch changed gets the commit's sequence number in `_seq`, and each collection row that it
//! deleted gets a tombstone with that number, in the batch's transaction.
//!
//! The write path sets `_seq` in its own statements (an insert, an update, the version raise of a
//! set-null row), so for those rows the pass runs no statement. It finds the other rows in the
//! preupdate capture, which records every row change of the batch, the foreign-key actions of SQLite
//! and the rows that raw SQL changes included. The capture ignores tables whose name starts with `_`,
//! so the tombstone writes and the stamping updates of this pass add nothing that it must read again.
//! A stamping update is captured as a change of its row, and `to_changes` merges it into that row's
//! one change.
use std::collections::BTreeMap;

use rusqlite::Connection;

use crate::{
    capture::{Stored, id_in},
    database::{Feed, WriteError, deleted_version},
    names::CollectionName,
};

/// The name of the system column that holds the sequence number of a row's last change.
pub(crate) const SEQ: &str = "_seq";

/// What the capture says about the rows of a batch.
#[derive(Default)]
struct Touched {
    /// Each collection row that the batch deleted, at least once, with the highest `_version` it had then.
    deleted: BTreeMap<(CollectionName, String), i64>,
    /// Each collection row that exists after the batch, with its `_seq` after its last change.
    present: BTreeMap<(CollectionName, String), Option<i64>>,
}

/// Reads the capture. The capture's lock is held only here, while no SQL runs.
///
/// An update that changed the `id` is the delete of the old id and a present row with the new id: the
/// row has no `_seq` under the old id to stamp, and a client that holds the old id must lose it.
fn collect(feed: &Feed<'_>) -> Result<Touched, WriteError> {
    let mut touched = Touched::default();
    let mut problem = None;
    feed.capture.visit_since(0, |change| {
        let Some(name) = feed.tables.get(&change.table) else { return };
        let Some(columns) = feed.columns.get(name) else {
            problem =
                Some(format!("collection \"{name}\": a row of this table changed, but its columns are not known; run its migrations"));
            return;
        };
        let no_id = || format!("collection \"{name}\": a changed row has no text id, so it cannot get its sequence number");
        let old_id = match change.old.as_deref() {
            Some(values) => match id_in(values, columns) {
                Some(id) => Some(id),
                None => {
                    problem = Some(no_id());
                    return;
                }
            },
            None => None,
        };
        let new_id = match change.new.as_deref() {
            Some(values) => match id_in(values, columns) {
                Some(id) => Some(id),
                None => {
                    problem = Some(no_id());
                    return;
                }
            },
            None => None,
        };
        if let Some(old_id) = old_id.filter(|old_id| Some(*old_id) != new_id) {
            let key = (name.clone(), old_id.to_string());
            touched.present.remove(&key);
            let version = change.old.as_deref().map_or(1, |values| deleted_version(values, columns));
            let entry = touched.deleted.entry(key).or_insert(version);
            *entry = (*entry).max(version);
        }
        if let (Some(id), Some(values)) = (new_id, change.new.as_deref()) {
            let seq = columns.iter().position(|column| column == SEQ).and_then(|index| match values.get(index) {
                Some(Stored::Integer(seq)) => Some(*seq),
                _ => None,
            });
            touched.present.insert((name.clone(), id.to_string()), seq);
        }
    });
    match problem {
        Some(message) => Err(WriteError::Storage(message)),
        None => Ok(touched),
    }
}

/// The counts of a stamping pass, for the log.
pub(crate) struct Stamped {
    /// The rows that the pass gave the commit's number with a statement of its own.
    pub stamped: usize,
    /// The tombstones that the pass wrote.
    pub tombstones: usize,
}

/// Runs the stamping pass for the commit `seq` at the time `at` (milliseconds). Cost: one pass over
/// the batch's captured changes in memory, one `UPDATE` by primary key for each row whose `_seq` is
/// not `seq` yet, and one upsert for each deleted row.
pub(crate) fn stamp(conn: &Connection, feed: &Feed<'_>, seq: i64, at: i64) -> Result<Stamped, WriteError> {
    let touched = collect(feed)?;
    let mut stamped = 0;
    for ((name, id), row_seq) in &touched.present {
        if *row_seq == Some(seq) {
            continue;
        }
        if feed.columns.get(name).is_none_or(|columns| !columns.iter().any(|column| column == SEQ)) {
            return Err(WriteError::Storage(format!("collection \"{name}\": the table has no {SEQ} column; run its migrations")));
        }
        // The table name comes from a validated schema name, so it is safe as a quoted identifier.
        let sql = format!("UPDATE \"{}\" SET \"{SEQ}\" = ?1 WHERE \"id\" = ?2", name.table());
        let changed = conn
            .prepare_cached(&sql)
            .and_then(|mut statement| statement.execute(rusqlite::params![seq, id]))
            .map_err(|e| WriteError::Storage(format!("collection \"{name}\": the sequence number of a changed row cannot be set: {e}")))?;
        // A row that the capture saw but the table no longer holds would be a silent gap for a client.
        if changed != 1 {
            return Err(WriteError::Storage(format!(
                "collection \"{name}\": the sequence number of a changed row was set on {changed} rows, not 1"
            )));
        }
        stamped += 1;
    }
    let mut tombstone = conn
        .prepare_cached(
            "INSERT INTO _tombstones (collection, id, seq, at, version) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (collection, id) DO UPDATE SET seq = excluded.seq, at = excluded.at, version = max(version, excluded.version)",
        )
        .map_err(|e| WriteError::Storage(format!("the tombstone statement cannot be prepared: {e}")))?;
    for ((name, id), version) in &touched.deleted {
        tombstone
            .execute(rusqlite::params![name.to_string(), id, seq, at, version])
            .map_err(|e| WriteError::Storage(format!("collection \"{name}\": a tombstone cannot be written: {e}")))?;
    }
    Ok(Stamped { stamped, tombstones: touched.deleted.len() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{Capture, table_names};
    use crate::{names::PackageName, schema::Schema};

    fn schema() -> Schema {
        let json = r#"{"formatVersion":5,"collections":{"items":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}}}}"#;
        Schema::from_compiled(&PackageName::parse("app").unwrap(), json).unwrap()
    }

    /// A change of a table that the schema names but whose columns the writer does not know is an
    /// error, not a row that silently gets no number.
    #[test]
    fn a_captured_change_of_a_table_without_known_columns_is_an_error() {
        let conn = crate::connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE app_items (id TEXT PRIMARY KEY, name TEXT, _seq INTEGER NOT NULL DEFAULT 0)").unwrap();
        let capture = Capture::default();
        capture.install(&conn);
        conn.execute("INSERT INTO app_items (id, name) VALUES (?1, 'a')", [crate::test_id("i1")]).unwrap();
        let schema = schema();
        let tables = table_names(&schema);
        let no_columns = BTreeMap::new();
        let feed = Feed { capture: &capture, tables: &tables, columns: &no_columns };
        let error = stamp(&conn, &feed, 1, 0).err().expect("the pass refuses a change it cannot map");
        assert_eq!(error.code(), "storage");
        assert!(error.to_string().contains("app/items"), "{error}");
    }
}
