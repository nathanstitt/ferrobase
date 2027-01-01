//! The stamping pass of a write batch (spec section 7): after the last op, each collection row that
//! the batch changed gets the commit's sequence number in `_seq`, and each collection row that it
//! deleted gets a tombstone with that number, in the batch's transaction. Each row of a watched collection that left a
//! scope of a live watch gets a departure with that number, in the same transaction (`crate::departures`).
//!
//! The write path sets `_seq` in its own statements (an insert, an update, the statement of a delete that
//! nulls the rows of its set-null relations, the version raise of a row that a cascade nulled), so for
//! those rows the pass runs no statement. It finds the other rows in the
//! preupdate capture, which records every row change of the batch, the foreign-key actions of SQLite
//! and the rows that raw SQL changes included. A row that raw SQL made or changed also gets its `_version`
//! from the pass, whatever the statement wrote (spec sections 6.5 and 15.2). One exception: the audit writer
//! inserts its rows under the raw mark with the final `_seq` and `_version` (`audit::write_rows`), so the pass
//! runs no statement for an audit row that has the number of the commit, unless the batch deleted the same id
//! first. The capture ignores tables whose name starts with `_`, so the tombstone writes and the stamping
//! updates of this pass add nothing that it must read again. A stamping update is captured as a change of its
//! row, and `to_changes` merges it into that row's one change.
use std::collections::BTreeMap;

use rusqlite::{
    Connection, OptionalExtension as _,
    types::{ToSqlOutput, ValueRef},
};

use crate::{
    capture::{Stored, id_in},
    database::{Deadline, Feed, HookTimer, WriteError, deleted_version},
    departures::DEPARTURE_STATEMENT,
    names::CollectionName,
    progress::TxCpu,
    session::{Limit, OpKind},
};

/// The name of the system column that holds the sequence number of a row's last change.
pub(crate) const SEQ: &str = "_seq";

/// The name of the system column that holds the version of a row.
pub(crate) const VERSION: &str = "_version";

/// A collection row that exists after the batch.
struct Present {
    /// Its `_seq` after its last change.
    seq: Option<i64>,
    /// A raw statement made or changed it (spec section 6.5): the commit writes its `_seq` and its `_version`.
    raw: bool,
}

/// What the capture says about the rows of a batch.
#[derive(Default)]
struct Touched {
    /// Each collection row that the batch deleted, at least once, with the highest `_version` it had then.
    deleted: BTreeMap<(CollectionName, String), i64>,
    /// Each collection row that exists after the batch.
    present: BTreeMap<(CollectionName, String), Present>,
    /// The `_version` of each row before the batch, from the first change of its id; `None` when that change
    /// made the row.
    before: BTreeMap<(CollectionName, String), Option<i64>>,
    /// For each row of a watched collection: its scopes before the batch (from the first change of its id), one for each
    /// live watch of the collection, in the order of `Feed::watched`; each is `None` when the row was not there.
    first_scopes: BTreeMap<(CollectionName, String), Vec<Scope>>,
    /// For each row of a watched collection that exists after the batch: its scopes after its last change.
    last_scopes: BTreeMap<(CollectionName, String), Vec<Scope>>,
}

/// The value of a scope column of a row: the bytes of a text value; `None` for any other value. Raw SQL can write text
/// that is not UTF-8, so the bytes are kept as SQLite has them.
type Scope = Option<std::sync::Arc<[u8]>>;

/// One departure (ruling 14): a row that left a scope of a watched column.
struct Departure {
    collection: CollectionName,
    column: String,
    scope: std::sync::Arc<[u8]>,
    id: String,
}

/// The scopes of a row: its text value of each watched column of `watched`.
///
/// A watched column that the table does not have (a migration removed it after the watch) gives `None`, so no
/// departure and no error: no row change carries an old value of a column that does not exist, so no departure can be
/// due. The package's next `watch` call refuses the column (`watch_column`).
fn scopes_in(values: &[Stored], columns: &[String], watched: &[(String, std::time::Duration)]) -> Vec<Scope> {
    watched
        .iter()
        .map(|(column, _)| {
            columns.iter().position(|name| name == column).and_then(|index| match values.get(index) {
                Some(Stored::Text(bytes)) => Some(bytes.clone()),
                _ => None,
            })
        })
        .collect()
}

/// The departures of a batch: for each watched column of each row, one when the row's scope before the batch is a
/// non-empty text and the row is deleted at the end of the batch or its last scope differs. A row that leaves a scope
/// and comes back in one batch makes none; A → B → C makes one, of A.
fn departures(touched: &Touched, feed: &Feed<'_>) -> Vec<Departure> {
    let mut departures = Vec::new();
    for (key, first) in &touched.first_scopes {
        let (collection, id) = key;
        let last = touched.last_scopes.get(key);
        for (index, ((column, _), scope)) in feed.watched.columns(collection).iter().zip(first).enumerate() {
            let Some(scope) = scope.as_ref().filter(|scope| !scope.is_empty()) else { continue };
            let stays = last.and_then(|last| last.get(index)).is_some_and(|now| now.as_ref() == Some(scope));
            if !stays {
                departures.push(Departure { collection: collection.clone(), column: column.clone(), scope: scope.clone(), id: id.clone() });
            }
        }
    }
    departures
}

/// The value of the integer column `column` in `values`.
fn int_column(values: &[Stored], columns: &[String], column: &str) -> Option<i64> {
    columns.iter().position(|name| name == column).and_then(|index| match values.get(index) {
        Some(Stored::Integer(value)) => Some(*value),
        _ => None,
    })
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
        if let (Some(id), Some(values)) = (old_id, change.old.as_deref()) {
            touched.before.entry((name.clone(), id.to_string())).or_insert_with(|| int_column(values, columns, VERSION));
        }
        if let Some(id) = new_id {
            touched.before.entry((name.clone(), id.to_string())).or_insert(None);
        }
        let watched = feed.watched.columns(name);
        if !watched.is_empty() {
            if let (Some(id), Some(values)) = (old_id, change.old.as_deref()) {
                touched.first_scopes.entry((name.clone(), id.to_string())).or_insert_with(|| scopes_in(values, columns, watched));
            }
            if let Some(id) = new_id {
                touched.first_scopes.entry((name.clone(), id.to_string())).or_insert_with(|| vec![None; watched.len()]);
            }
            // A delete, or the old id of a changed id: the row is gone, unless a later change makes it again.
            if let Some(old_id) = old_id.filter(|old_id| Some(*old_id) != new_id) {
                touched.last_scopes.remove(&(name.clone(), old_id.to_string()));
            }
            if let (Some(id), Some(values)) = (new_id, change.new.as_deref()) {
                touched.last_scopes.insert((name.clone(), id.to_string()), scopes_in(values, columns, watched));
            }
        }
        let mut raw = !change.by_record;
        if let Some(old_id) = old_id.filter(|old_id| Some(*old_id) != new_id) {
            let key = (name.clone(), old_id.to_string());
            touched.present.remove(&key);
            let version = change.old.as_deref().map_or(1, |values| deleted_version(values, columns));
            let entry = touched.deleted.entry(key).or_insert(version);
            *entry = (*entry).max(version);
        } else if let Some(id) = old_id {
            // An earlier raw change of the row still counts after a later change by a record write.
            raw |= touched.present.get(&(name.clone(), id.to_string())).is_some_and(|present| present.raw);
        }
        if let (Some(id), Some(values)) = (new_id, change.new.as_deref()) {
            let present = Present { seq: int_column(values, columns, SEQ), raw };
            touched.present.insert((name.clone(), id.to_string()), present);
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
    /// The departures that the pass wrote.
    pub departures: usize,
}

/// The `_version` that a row that raw SQL made or changed gets, whatever the statement wrote (raw SQL cannot reach
/// `_version`, spec section 15.2; an `INSERT` can name it): one above the highest version that the server knew for its
/// id: the version before the batch, a delete of the batch, and for a row that the batch made, the tombstone of an
/// earlier commit; 1 when it knew none. A client applies "the higher `_version` wins", so the row then wins over each
/// version that a client can hold.
fn stamped_version(conn: &Connection, touched: &Touched, key: &(CollectionName, String)) -> Result<i64, WriteError> {
    let before = touched.before.get(key).copied().flatten();
    let tombstone: Option<i64> = match before {
        Some(_) => None,
        None => conn
            .prepare_cached("SELECT version FROM _tombstones WHERE collection = ?1 AND id = ?2")
            .and_then(|mut statement| statement.query_row(rusqlite::params![key.0.to_string(), key.1], |r| r.get(0)).optional())
            .map_err(|e| WriteError::Storage(format!("collection \"{}\": the tombstone of a changed row cannot be read: {e}", key.0)))?,
    };
    let known = [before, touched.deleted.get(key).copied(), tombstone].into_iter().flatten().max();
    Ok(known.map_or(1, |known| known.saturating_add(1)))
}

/// The end of the time of the commit, the timer that reads it, and the CPU limit of an explicit transaction: the stamp
/// of many rows that a raw statement changed stops there, as the statement does.
pub(crate) type StampEnd<'e> = Option<(Deadline, &'e dyn HookTimer, Option<&'e TxCpu>)>;

/// `hook_timeout` when the time of the commit is over.
fn past(end: StampEnd<'_>) -> Result<(), WriteError> {
    let Some((end, timer, cpu)) = end else { return Ok(()) };
    let limit = if cpu.is_some_and(|cpu| cpu.over(timer)) {
        Limit::DbTransaction
    } else if timer.now() >= end.at {
        end.limit
    } else {
        return Ok(());
    };
    tracing::error!(event = "hook_timeout", limit = limit.as_str(), "the stamp of a commit did not end in time; it is stopped");
    Err(WriteError::HookTimeout { limit, op: OpKind::Write })
}

/// Runs the stamping pass for the commit `seq` at the time `at` (milliseconds). With `end`, each statement of the
/// pass runs only before the end of the time (`hook_timeout` after it). Cost: one pass over the batch's captured
/// changes in memory, one `UPDATE` by primary key for each row whose `_seq` is not `seq` yet and for each row that
/// raw SQL made or changed, one tombstone read for each row that raw SQL made, and one upsert for each deleted row. An
/// audit row that the audit writer inserted with `seq` costs nothing, unless the batch deleted its id first.
pub(crate) fn stamp(conn: &Connection, feed: &Feed<'_>, seq: i64, at: i64, end: StampEnd<'_>) -> Result<Stamped, WriteError> {
    let touched = collect(feed)?;
    // The pass's own updates are bookkeeping, not record writes: a row that only raw SQL changed stays a raw change.
    let _mark = feed.capture.raw_mark();
    let mut stamped = 0;
    for (key, present) in &touched.present {
        let (name, id) = key;
        // An audit row with the number of the commit is one that the audit writer inserted in this commit with its final
        // `_seq` and `_version` (`audit::write_rows`): only the core writes that table, and no core path inserts or updates
        // an audit row with the commit's seq except `write_rows`. Its insert reads only `_tombstones`, which this pass
        // writes later, so when the batch deleted the same id first, the pass gives the row its version as for a raw row.
        let audit_final = crate::audit::is_audit(name) && !touched.deleted.contains_key(key);
        if present.seq == Some(seq) && (!present.raw || audit_final) {
            continue;
        }
        past(end)?;
        let version = if present.raw { Some(stamped_version(conn, &touched, key)?) } else { None };
        if feed.columns.get(name).is_none_or(|columns| !columns.iter().any(|column| column == SEQ)) {
            return Err(WriteError::Storage(format!("collection \"{name}\": the table has no {SEQ} column; run its migrations")));
        }
        // The rows of the audit log that this commit wrote: only the core writes that table, and only this fixed statement
        // runs while the pass lives.
        let audit = crate::audit::is_audit(name);
        let _pass = audit.then(crate::audit::AuditPass::enter);
        // The statement of `audit` is not cached: a cached statement keeps the pass that it was prepared with, and later
        // code that prepares the same text would find it and pass the authorizer.
        let run = |sql: &str, params: &[&dyn rusqlite::ToSql]| {
            if audit {
                conn.prepare(sql).and_then(|mut statement| statement.execute(params))
            } else {
                conn.prepare_cached(sql).and_then(|mut statement| statement.execute(params))
            }
        };
        // The table name comes from a validated schema name, so it is safe as a quoted identifier.
        let changed = match version {
            None => run(&format!("UPDATE \"{}\" SET \"{SEQ}\" = ?1 WHERE \"id\" = ?2", name.table()), rusqlite::params![seq, id]),
            Some(version) => run(
                &format!("UPDATE \"{}\" SET \"{SEQ}\" = ?1, \"{VERSION}\" = ?2 WHERE \"id\" = ?3", name.table()),
                rusqlite::params![seq, version, id],
            ),
        }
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
        past(end)?;
        tombstone
            .execute(rusqlite::params![name.to_string(), id, seq, at, version])
            .map_err(|e| WriteError::Storage(format!("collection \"{name}\": a tombstone cannot be written: {e}")))?;
    }
    // In the transaction of the commit: a departure exists with its cause or not at all.
    let departed = departures(&touched, feed);
    let mut departure = conn
        .prepare_cached(DEPARTURE_STATEMENT)
        .map_err(|e| WriteError::Storage(format!("the departure statement cannot be prepared: {e}")))?;
    for Departure { collection, column, scope, id } in &departed {
        past(end)?;
        departure
            .execute(rusqlite::params![collection.to_string(), column, ToSqlOutput::Borrowed(ValueRef::Text(scope)), id, seq, at])
            .map_err(|e| WriteError::Storage(format!("collection \"{collection}\": a departure cannot be written: {e}")))?;
    }
    Ok(Stamped { stamped, tombstones: touched.deleted.len(), departures: departed.len() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{Capture, table_names};
    use crate::{names::PackageName, schema::Schema};

    fn schema() -> Schema {
        let json = r#"{"formatVersion":7,"collections":{"items":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}}}}"#;
        Schema::from_compiled(&PackageName::parse("demo").unwrap(), json).unwrap()
    }

    /// A change of a table that the schema names but whose columns the writer does not know is an
    /// error, not a row that silently gets no number.
    #[test]
    fn a_captured_change_of_a_table_without_known_columns_is_an_error() {
        let conn = crate::connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE demo_items (id TEXT PRIMARY KEY, name TEXT, _seq INTEGER NOT NULL DEFAULT 0)").unwrap();
        let capture = Capture::default();
        capture.install(&conn);
        conn.execute("INSERT INTO demo_items (id, name) VALUES (?1, 'a')", [crate::test_id("i1")]).unwrap();
        let schema = schema();
        let tables = table_names(&schema);
        let no_columns = BTreeMap::new();
        let no_files = BTreeMap::new();
        let triggers = crate::raw_sql::TriggerMap::default();
        let watched = crate::departures::WatchSet::default();
        let feed = Feed {
            capture: &capture,
            tables: &tables,
            columns: &no_columns,
            file_fields: &no_files,
            yjs_fields: &no_files,
            auth_triggers: &[],
            access: None,
            triggers: &triggers,
            watched: &watched,
            audit: schema.audit(),
            after: &crate::after_rows::AfterSet::default(),
        };
        let error = stamp(&conn, &feed, 1, 0, None).err().expect("the pass refuses a change it cannot map");
        assert_eq!(error.code(), "storage");
        assert!(error.to_string().contains("demo/items"), "{error}");
    }

    /// The number of the commit in the audit tests.
    const SEQ_NOW: i64 = 9;

    /// A connection with the core `audit` table and `_tombstones`, and the capture that records it.
    fn audit_db() -> (Connection, Capture, Schema) {
        let conn = crate::connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE audit (id TEXT PRIMARY KEY, op TEXT, _seq INTEGER NOT NULL DEFAULT 0, _version INTEGER NOT NULL DEFAULT 1);
             CREATE TABLE _tombstones (collection TEXT NOT NULL, id TEXT NOT NULL, seq INTEGER NOT NULL, at INTEGER NOT NULL,
                 version INTEGER NOT NULL, PRIMARY KEY (collection, id)) STRICT, WITHOUT ROWID;",
        )
        .unwrap();
        conn.execute_batch(crate::departures::DEPARTURES_DDL).unwrap();
        let capture = Capture::default();
        capture.install(&conn);
        let json = r#"{"formatVersion":7,"collections":{"audit":{"fields":{"op":{"type":"text","required":false}},"indexes":[],"rules":{"read":{"_or":[]},"create":null,"update":null,"delete":null}}}}"#;
        let schema = Schema::from_compiled(&PackageName::builtin(), json).unwrap();
        (conn, capture, schema)
    }

    /// Runs `statements` as the core audit writer runs its insert: under the raw mark and an audit pass.
    fn as_writer(conn: &Connection, capture: &Capture, statements: &str) {
        let _raw = capture.raw_mark();
        let _pass = crate::audit::AuditPass::enter();
        conn.execute_batch(statements).unwrap();
    }

    /// Runs the stamp of the commit [`SEQ_NOW`]: the count of stamped rows and the `(_seq, _version)` of the audit row `a1`.
    fn stamp_audit(conn: &Connection, capture: &Capture, schema: &Schema) -> (usize, (i64, i64)) {
        let audit = CollectionName::parse("audit").unwrap();
        let tables = table_names(schema);
        let columns = BTreeMap::from([(audit, ["id", "op", SEQ, VERSION].map(String::from).to_vec())]);
        let no_files = BTreeMap::new();
        let triggers = crate::raw_sql::TriggerMap::default();
        let watched = crate::departures::WatchSet::default();
        let feed = Feed {
            capture,
            tables: &tables,
            columns: &columns,
            file_fields: &no_files,
            yjs_fields: &no_files,
            auth_triggers: &[],
            access: None,
            triggers: &triggers,
            watched: &watched,
            audit: schema.audit(),
            after: &crate::after_rows::AfterSet::default(),
        };
        let stamped = stamp(conn, &feed, SEQ_NOW, 0, None).unwrap().stamped;
        let row = conn.query_row("SELECT _seq, _version FROM audit WHERE id = 'a1'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        (stamped, row)
    }

    /// The audit writer inserts its row with the `_seq` of the commit and its final `_version`: the stamp runs no
    /// statement for it.
    #[test]
    fn the_stamp_leaves_an_audit_row_that_has_the_number_of_the_commit() {
        let (conn, capture, schema) = audit_db();
        as_writer(&conn, &capture, "INSERT INTO audit (id, op, _seq, _version) VALUES ('a1', 'create', 9, 1)");
        assert_eq!(stamp_audit(&conn, &capture, &schema), (0, (SEQ_NOW, 1)));
    }

    /// An audit row without the number of the commit gets the `_seq` and the `_version` of a row that a raw insert made:
    /// one above a tombstone of its id.
    #[test]
    fn the_stamp_gives_an_audit_row_without_the_number_of_the_commit_the_version_of_a_raw_row() {
        let (conn, capture, schema) = audit_db();
        conn.execute("INSERT INTO _tombstones (collection, id, seq, at, version) VALUES ('audit', 'a1', 1, 0, 7)", []).unwrap();
        as_writer(&conn, &capture, "INSERT INTO audit (id, op, _seq, _version) VALUES ('a1', 'create', 3, 1)");
        assert_eq!(stamp_audit(&conn, &capture, &schema), (1, (SEQ_NOW, 8)));
    }

    /// When the batch deleted the id of an audit row before the writer inserted it again, the insert saw no tombstone
    /// (the stamp writes it later): the stamp gives the row a version above the deleted one.
    #[test]
    fn an_audit_row_of_an_id_that_the_batch_deleted_gets_a_version_above_the_delete() {
        let (conn, capture, schema) = audit_db();
        {
            let _pass = crate::audit::AuditPass::enter();
            capture.set_enabled(false);
            conn.execute("INSERT INTO audit (id, op, _seq, _version) VALUES ('a1', 'create', 2, 5)", []).unwrap();
            capture.set_enabled(true);
        }
        as_writer(
            &conn,
            &capture,
            "DELETE FROM audit WHERE id = 'a1'; INSERT INTO audit (id, op, _seq, _version) VALUES ('a1', 'create', 9, 1)",
        );
        assert_eq!(stamp_audit(&conn, &capture, &schema), (1, (SEQ_NOW, 6)));
    }
}
