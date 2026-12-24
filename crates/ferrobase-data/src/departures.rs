//! The departures of watched scopes and the watch set of the writer (spec 8.4; rulings 14, 15, 16 and 18 of plan dav-1b).
//!
//! A package watches a collection by a scope column (`Database::watch`): a calendar's events by `calendar`, for example.
//! For each live watch, the stamping pass of each commit writes a departure for each row that left a scope of that
//! column (the row was deleted, or its value of the column changed), in the transaction of the commit. A client that
//! reads a scope then learns that a row left it, also when the row is still there in another scope.
//!
//! The watches are stored in `_horizons`, not only held in memory: the writer loads them at open, so that a write between
//! a start and the first `watch` of a package still makes its departures.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::mpsc,
    time::Duration,
};

use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior};

use crate::{
    database::{Database, QueryError, ScopePage, WriterCommand, millis, newest_row_in_scope, scope_changes_on, scope_definition, storage},
    names::{CollectionName, PackageName, RowId},
    schema::{FieldType, Schema},
};

/// The core tables of the departures (ruling 14): one row for each (collection, scope column, scope, row id), with the
/// commit and the time of the last departure of that row from that scope. **\[hard\]**
pub(crate) const DEPARTURES_DDL: &str = "
    CREATE TABLE IF NOT EXISTS _departures (
        collection TEXT NOT NULL, scope_column TEXT NOT NULL, scope TEXT NOT NULL, id TEXT NOT NULL,
        seq INTEGER NOT NULL, at INTEGER NOT NULL,
        PRIMARY KEY (collection, scope_column, scope, id)
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS _departures_seq ON _departures (collection, scope_column, scope, seq);
    CREATE INDEX IF NOT EXISTS _departures_at ON _departures (at);";

/// The watches and their horizons (rulings 15 and 16): one row for each watched (collection, scope column). A row with
/// `live = 1` is a live watch; a row with `live = 0` is the horizon of a watch that ended.
pub(crate) const HORIZONS_DDL: &str = "
    CREATE TABLE IF NOT EXISTS _horizons (
        collection TEXT NOT NULL, scope_column TEXT NOT NULL, seq INTEGER NOT NULL, package TEXT NOT NULL,
        retention_ms INTEGER NOT NULL, live INTEGER NOT NULL,
        PRIMARY KEY (collection, scope_column)
    ) STRICT, WITHOUT ROWID;";

/// The upsert of one departure (ruling 14): a newer departure of a row from a scope replaces the older one.
pub(crate) const DEPARTURE_STATEMENT: &str =
    "INSERT INTO _departures (collection, scope_column, scope, id, seq, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
     ON CONFLICT (collection, scope_column, scope, id) DO UPDATE SET seq = excluded.seq, at = excluded.at";

/// The changes of one scope (ruling 19).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeChanges {
    /// The sequence number of the database when the read began; each row is at or below it.
    pub newest: u64,
    /// The ids of the live rows of the scope and their sequence numbers, in the order of the numbers.
    pub rows: Vec<(RowId, u64)>,
}

/// The most ids that one read of a scope gives, when its rows are of different commits. A page never splits one commit
/// (ruling T4-page): when the limit ends inside the rows of one commit, the page holds all of them, so it can pass the limit
/// by the rows of that one commit, and `after` = the last sequence number of a page loses no row.
pub const MAX_SCOPE_READ: usize = 1000;

/// The shortest retention of a watch (ruling 18).
const MIN_RETENTION: Duration = Duration::from_secs(24 * 3600);

/// The longest retention of a watch (ruling 18).
const MAX_RETENTION: Duration = Duration::from_secs(365 * 24 * 3600);

/// One watch of a package (ruling 18): the rows of `collection` are in scopes by their value of `scope_column`, and a
/// departure from a scope is kept for `retention` at least.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watch {
    /// The watched collection.
    pub collection: CollectionName,
    /// The field whose value is the scope of a row: a `relation` or a `text` field, not `id`.
    pub scope_column: String,
    /// How long a departure is kept: from 1 day to 365 days.
    pub retention: Duration,
}

/// Why a watch is refused. No watch of the refused call is applied.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WatchError {
    /// The schema has no collection of this name.
    #[error("unknown collection \"{0}\"")]
    UnknownCollection(CollectionName),
    /// The package may not address the collection.
    #[error("the package may not address the collection \"{0}\"")]
    NotAddressable(CollectionName),
    /// The text is not the address of a collection (`<package>/<collection>` or `<collection>`), so it names no
    /// collection of the schema. Its code is `unknown_collection`.
    #[error("\"{0}\" is not the address of a collection")]
    BadAddress(String),
    /// The scope column is not a `relation` or a `text` field of the collection, or it is `id`.
    #[error("the field \"{column}\" of \"{collection}\" cannot be a scope: a scope is a relation or a text field, not id")]
    BadColumn {
        /// The collection of the watch.
        collection: CollectionName,
        /// The refused column.
        column: String,
    },
    /// The retention is not from 1 day to 365 days.
    #[error("the retention of the watch of \"{collection}\" must be from 1 day to 365 days")]
    BadRetention {
        /// The collection of the watch.
        collection: CollectionName,
    },
    /// The call holds the same (collection, column) two times.
    #[error("the watch of \"{collection}\" by \"{column}\" is in the call two times")]
    Duplicate {
        /// The collection of the watch.
        collection: CollectionName,
        /// The column of the watch.
        column: String,
    },
    /// The (collection, column) has a live watch of another package (ruling C1). A watch that ended (`live = 0`) can be
    /// taken; a live one cannot, so that no package ends or shortens the watch of another.
    #[error("the watch of \"{collection}\" by \"{column}\" is live for another package")]
    Taken {
        /// The collection of the watch.
        collection: CollectionName,
        /// The column of the watch.
        column: String,
    },
    /// The writer has stopped (ruling C4).
    #[error("the writer has stopped; try again later")]
    Busy,
    /// A failure of the database.
    #[error("storage: {0}")]
    Storage(String),
    /// The app is in read-only mode (plan 9-1, ruling 14): the writer did not store the watches.
    #[error("the app is read-only now; try again later")]
    ReadOnly,
}

impl WatchError {
    /// The stable code of the refusal: `collection_not_addressable` (a collection that the package may not address,
    /// whether it exists or not), `unknown_collection`, `watch_column`, `watch_retention`, `watch_duplicate`,
    /// `watch_taken`, `server_busy` (the writer has stopped), `read_only` or `storage`.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            WatchError::UnknownCollection(_) | WatchError::BadAddress(_) => "unknown_collection",
            WatchError::NotAddressable(_) => "collection_not_addressable",
            WatchError::BadColumn { .. } => "watch_column",
            WatchError::BadRetention { .. } => "watch_retention",
            WatchError::Duplicate { .. } => "watch_duplicate",
            WatchError::Taken { .. } => "watch_taken",
            WatchError::Busy => "server_busy",
            WatchError::Storage(_) => "storage",
            WatchError::ReadOnly => "read_only",
        }
    }
}

/// The live watches, as the writer holds them: each watched collection with each of its live scope columns and the
/// retention of that watch.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct WatchSet(BTreeMap<CollectionName, Vec<(String, Duration)>>);

impl WatchSet {
    /// The live scope columns of `collection`, with their retention; empty when it has no live watch.
    pub(crate) fn columns(&self, collection: &CollectionName) -> &[(String, Duration)] {
        self.0.get(collection).map_or(&[], Vec::as_slice)
    }

    /// Each live-watched collection, with its live scope columns and their retention.
    fn iter(&self) -> impl Iterator<Item = (&CollectionName, &[(String, Duration)])> {
        self.0.iter().map(|(collection, columns)| (collection, columns.as_slice()))
    }

    /// The live watches of `_horizons`.
    pub(crate) fn load(conn: &Connection) -> rusqlite::Result<WatchSet> {
        let mut set: BTreeMap<CollectionName, Vec<(String, Duration)>> = BTreeMap::new();
        for (_, watch) in live_watches(conn)? {
            set.entry(watch.collection).or_default().push((watch.scope_column, watch.retention));
        }
        Ok(WatchSet(set))
    }
}

/// The live watches of `_horizons`, with their packages, ordered by collection and column.
fn live_watches(conn: &Connection) -> rusqlite::Result<Vec<(PackageName, Watch)>> {
    let mut statement = conn.prepare_cached(
        "SELECT package, collection, scope_column, retention_ms FROM _horizons WHERE live = 1 ORDER BY collection, scope_column",
    )?;
    let rows =
        statement.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?)))?;
    let mut watches = Vec::new();
    for row in rows {
        let (package, collection, scope_column, retention_ms) = row?;
        let package = PackageName::parse(&package).map_err(|e| conversion(0, e))?;
        let collection = CollectionName::parse(&collection).map_err(|e| conversion(1, e))?;
        let retention = Duration::from_millis(u64::try_from(retention_ms).map_err(|e| conversion(3, e))?);
        watches.push((package, Watch { collection, scope_column, retention }));
    }
    Ok(watches)
}

/// A stored value of `_horizons` that does not convert.
fn conversion(column: usize, error: impl std::error::Error + Send + Sync + 'static) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Text, Box::new(error))
}

/// Checks each watch of a call (ruling 18), in order: the first refusal names its watch. The address check comes before
/// the schema check, so that a package cannot learn if a collection that it may not address exists (ruling M1).
pub(crate) fn check(schema: &Schema, watches: &[Watch], can_address: &dyn Fn(&CollectionName) -> bool) -> Result<(), WatchError> {
    let mut seen = BTreeSet::new();
    for watch in watches {
        if !can_address(&watch.collection) {
            return Err(WatchError::NotAddressable(watch.collection.clone()));
        }
        let Some(collection) = schema.collections.get(&watch.collection) else {
            return Err(WatchError::UnknownCollection(watch.collection.clone()));
        };
        let scope = collection
            .fields
            .get(&watch.scope_column)
            .is_some_and(|field| matches!(field.field_type, FieldType::Text | FieldType::Relation { .. }));
        if !scope || watch.scope_column == "id" {
            return Err(WatchError::BadColumn { collection: watch.collection.clone(), column: watch.scope_column.clone() });
        }
        if watch.retention < MIN_RETENTION || watch.retention > MAX_RETENTION {
            return Err(WatchError::BadRetention { collection: watch.collection.clone() });
        }
        if !seen.insert((&watch.collection, &watch.scope_column)) {
            return Err(WatchError::Duplicate { collection: watch.collection.clone(), column: watch.scope_column.clone() });
        }
    }
    Ok(())
}

/// Replaces the live watches of `package` with `watches` in one transaction (rulings 15 and 16), and returns the watch set
/// of the database after it, read in the same transaction. The first watch of a (collection, column), and a watch that
/// comes back after it ended, gets the current `_meta.seq` as its horizon; a watch that stays live keeps it; a live watch
/// of the package that the call leaves out ends (`live = 0`) and keeps it. A watch that is live for another package is
/// `WatchError::Taken`, and the transaction rolls back before any change; a row of another package that ended is taken,
/// as a watch that comes back.
pub(crate) fn store(conn: &mut Connection, package: &PackageName, watches: &[Watch]) -> Result<WatchSet, WatchError> {
    let storage = |e: rusqlite::Error| WatchError::Storage(e.to_string());
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(storage)?;
    let live = live_watches(&tx).map_err(storage)?;
    // Before any change: a refusal leaves each row as it was (the drop of `tx` rolls back).
    if let Some(watch) = watches.iter().find(|watch| {
        live.iter().any(|(owner, held)| owner != package && held.collection == watch.collection && held.scope_column == watch.scope_column)
    }) {
        return Err(WatchError::Taken { collection: watch.collection.clone(), column: watch.scope_column.clone() });
    }
    let set = replace(&tx, package, watches, live).map_err(storage)?;
    tx.commit().map_err(storage)?;
    Ok(set)
}

/// The changes of [`store`], in its transaction, after its checks; `live` is the live watches before the call.
fn replace(
    tx: &rusqlite::Transaction<'_>,
    package: &PackageName,
    watches: &[Watch],
    live: Vec<(PackageName, Watch)>,
) -> rusqlite::Result<WatchSet> {
    let seq: i64 = tx.query_row("SELECT value FROM _meta WHERE key = 'seq'", [], |r| r.get(0))?;
    let ended: Vec<(CollectionName, String)> = live
        .into_iter()
        .filter(|(owner, watch)| {
            owner == package && !watches.iter().any(|kept| kept.collection == watch.collection && kept.scope_column == watch.scope_column)
        })
        .map(|(_, watch)| (watch.collection, watch.scope_column))
        .collect();
    for (collection, column) in ended {
        tx.execute(
            "UPDATE _horizons SET live = 0 WHERE collection = ?1 AND scope_column = ?2",
            rusqlite::params![collection.to_string(), column],
        )?;
    }
    for watch in watches {
        // `check` keeps the retention at 365 days or less, so it fits; the error is only a guard.
        let retention_ms = i64::try_from(watch.retention.as_millis()).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        tx.execute(
            "INSERT INTO _horizons (collection, scope_column, seq, package, retention_ms, live) VALUES (?1, ?2, ?3, ?4, ?5, 1)
             ON CONFLICT (collection, scope_column) DO UPDATE SET
                 seq = CASE WHEN live = 1 THEN seq ELSE excluded.seq END,
                 package = excluded.package, retention_ms = excluded.retention_ms, live = 1",
            rusqlite::params![watch.collection.to_string(), watch.scope_column, seq, package.as_str(), retention_ms],
        )?;
    }
    WatchSet::load(tx)
}

/// What [`trim`] removed.
pub(crate) struct Trimmed {
    /// The seq of each removed tombstone.
    pub(crate) tombstones: Vec<i64>,
    /// The number of removed departures.
    pub(crate) departures: usize,
}

/// The tombstones and departures of the trim (ruling 17), in the transaction `tx` of the trim. A tombstone of a
/// live-watched collection stays for the longest of the core retention and of the retentions of its live watches; a
/// departure of a live watch for the longer of the core retention and of its watch's retention; each other tombstone
/// and departure (of an unwatched collection, or of a watch that ended) for the core retention. Each removal raises its
/// horizons in the same transaction (ruling 16): a tombstone each horizon of its collection, a departure the horizon of
/// its column. `_meta.horizon` is the caller's.
pub(crate) fn trim(tx: &Connection, now: i64, core: Duration, watched: &WatchSet) -> rusqlite::Result<Trimmed> {
    let before = |retention: Duration| now.saturating_sub(millis(core.max(retention)));
    let mut trimmed = Trimmed { tombstones: Vec::new(), departures: 0 };
    let mut raised_collections: BTreeMap<String, i64> = BTreeMap::new();
    let mut raised_columns: BTreeMap<(String, String), i64> = BTreeMap::new();
    for (collection, columns) in watched.iter() {
        let address = collection.to_string();
        let longest = columns.iter().map(|(_, retention)| *retention).max().unwrap_or(Duration::ZERO);
        let removed: Vec<i64> = tx
            .prepare_cached("DELETE FROM _tombstones WHERE collection = ?1 AND at < ?2 RETURNING seq")?
            .query_map(rusqlite::params![address, before(longest)], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for seq in removed {
            raise(&mut raised_collections, address.clone(), seq);
            trimmed.tombstones.push(seq);
        }
        for (column, retention) in columns {
            let removed: Vec<i64> = tx
                .prepare_cached("DELETE FROM _departures WHERE collection = ?1 AND scope_column = ?2 AND at < ?3 RETURNING seq")?
                .query_map(rusqlite::params![address, column, before(*retention)], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            trimmed.departures += removed.len();
            for seq in removed {
                raise(&mut raised_columns, (address.clone(), column.clone()), seq);
            }
        }
        // A column of the collection whose watch ended, while another column stays live: the core retention.
        let live_columns = json_array(columns.iter().map(|(column, _)| column.as_str()))?;
        let removed: Vec<(String, i64)> = tx
            .prepare_cached(
                "DELETE FROM _departures WHERE collection = ?1 AND at < ?2
                 AND scope_column NOT IN (SELECT value FROM json_each(?3)) RETURNING scope_column, seq",
            )?
            .query_map(rusqlite::params![address, before(Duration::ZERO), live_columns], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        trimmed.departures += removed.len();
        for (column, seq) in removed {
            raise(&mut raised_columns, (address.clone(), column), seq);
        }
    }
    let watched_names = json_array(watched.iter().map(|(collection, _)| collection.to_string()))?;
    let removed: Vec<(String, i64)> = tx
        .prepare_cached(
            "DELETE FROM _tombstones WHERE at < ?1 AND collection NOT IN (SELECT value FROM json_each(?2)) RETURNING collection, seq",
        )?
        .query_map(rusqlite::params![before(Duration::ZERO), watched_names], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (collection, seq) in removed {
        raise(&mut raised_collections, collection, seq);
        trimmed.tombstones.push(seq);
    }
    let removed: Vec<(String, String, i64)> = tx
        .prepare_cached(
            "DELETE FROM _departures WHERE at < ?1 AND collection NOT IN (SELECT value FROM json_each(?2))
             RETURNING collection, scope_column, seq",
        )?
        .query_map(rusqlite::params![before(Duration::ZERO), watched_names], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    trimmed.departures += removed.len();
    for (collection, column, seq) in removed {
        raise(&mut raised_columns, (collection, column), seq);
    }
    for (collection, seq) in raised_collections {
        tx.prepare_cached("UPDATE _horizons SET seq = max(seq, ?2) WHERE collection = ?1")?.execute(rusqlite::params![collection, seq])?;
    }
    for ((collection, column), seq) in raised_columns {
        tx.prepare_cached("UPDATE _horizons SET seq = max(seq, ?2) WHERE collection = ?1 AND scope_column = ?3")?
            .execute(rusqlite::params![collection, seq, column])?;
    }
    Ok(trimmed)
}

/// Keeps the largest removed seq of `key`.
fn raise<K: Ord>(raised: &mut BTreeMap<K, i64>, key: K, seq: i64) {
    let largest = raised.entry(key).or_insert(seq);
    *largest = (*largest).max(seq);
}

/// The `(id, seq)` rows of a departures statement.
fn departure_rows(statement: &mut rusqlite::Statement<'_>, params: impl rusqlite::Params) -> Result<Vec<(RowId, u64)>, QueryError> {
    let rows = statement.query_map(params, |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).map_err(storage)?;
    rows.map(|row| {
        let (id, seq) = row.map_err(storage)?;
        let seq = u64::try_from(seq).map_err(|e| storage(format!("the sequence number {seq} is out of range: {e}")))?;
        Ok((RowId::from(id.as_str()), seq))
    })
    .collect()
}

/// A JSON array of texts, for a bound `json_each` (no name goes into the text of a statement).
fn json_array<T: serde::Serialize>(items: impl Iterator<Item = T>) -> rusqlite::Result<String> {
    serde_json::to_string(&items.collect::<Vec<_>>()).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

impl Database {
    /// Replaces the live watches of `package` (rulings 15, 16 and 18): one writer command, all or nothing. `can_address`
    /// is the package's address check (ruling 9), given by the caller. From the commit of the call on, each commit writes
    /// the departures of the watched collections.
    ///
    /// # Errors
    ///
    /// The refusal of the first watch that does not pass its checks, or `WatchError::Taken` for a watch that is live for
    /// another package (no watch of the call is applied); `WatchError::Busy` when the writer has stopped;
    /// `WatchError::Storage` when SQLite fails.
    pub fn watch(
        &self,
        package: &PackageName,
        watches: Vec<Watch>,
        can_address: &dyn Fn(&CollectionName) -> bool,
    ) -> Result<(), WatchError> {
        check(&self.schema(), &watches, can_address)?;
        let (reply, answer) = mpsc::channel();
        let command = WriterCommand::Watch { package: package.clone(), watches, span: crate::TraceContext::capture(), reply };
        self.writer.send(command).map_err(|_| WatchError::Busy)?;
        answer.recv().map_err(|_| WatchError::Busy)?
    }

    /// The live watches, with their packages, ordered by collection and column (a reader).
    ///
    /// # Errors
    ///
    /// A SQLite failure.
    pub fn watches(&self) -> Result<Vec<(PackageName, Watch)>, QueryError> {
        self.with_reader(|conn| live_watches(conn).map_err(storage))
    }

    /// The horizon of the live watch `(collection, scope_column)` (ruling 16). `None` when no watch named the pair, when an
    /// uninstall deleted the rows of the collection, and when the watch ended (ruling F-horizon): an ended watch writes no
    /// departure, so a token against its old horizon could miss departures. A watch again starts at the current seq.
    ///
    /// # Errors
    ///
    /// A SQLite failure.
    pub fn horizon_of(&self, collection: &CollectionName, scope_column: &str) -> Result<Option<u64>, QueryError> {
        let address = collection.to_string();
        self.with_reader(|conn| {
            let seq: Option<i64> = conn
                .query_row(
                    "SELECT seq FROM _horizons WHERE collection = ?1 AND scope_column = ?2 AND live = 1",
                    rusqlite::params![address, scope_column],
                    |r| r.get(0),
                )
                .optional()
                .map_err(storage)?;
            seq.map(|seq| u64::try_from(seq).map_err(|e| storage(format!("the horizon {seq} is out of range: {e}")))).transpose()
        })
    }

    /// The rows of one scope that changed after `after` (ruling 19), in the order of their sequence numbers. `None` reads
    /// from the start, and also lists the rows with `_seq` 0 (written by raw SQL, with no number).
    ///
    /// A page holds the rest of the commit of its last row. With `most`, it holds at most `most` + 1 rows in all: the
    /// rows with `_seq` 0 can be each row of the scope, so a caller with a bound gets more than `most` rows when the scope
    /// is over it, and never loads the whole scope.
    ///
    /// # Errors
    ///
    /// `QueryError::UnknownCollection`, or `QueryError::InvalidExpression` for a column that is not a field; a SQLite
    /// failure.
    pub fn scope_changes(
        &self,
        collection: &CollectionName,
        scope_column: &str,
        scope: &RowId,
        after: Option<u64>,
        limit: usize,
        most: Option<usize>,
    ) -> Result<ScopeChanges, QueryError> {
        let schema = self.schema();
        let page = ScopePage { after, limit: limit.min(MAX_SCOPE_READ), most };
        self.with_reader(|conn| scope_changes_on(conn, &schema, collection, scope_column, scope, page).map(|(changes, _)| changes))
    }

    /// The departures from one scope after `after` (ruling 19), in the order of their sequence numbers.
    ///
    /// # Errors
    ///
    /// As [`Database::scope_changes`].
    pub fn departed(
        &self,
        collection: &CollectionName,
        scope_column: &str,
        scope: &RowId,
        after: u64,
        limit: usize,
    ) -> Result<Vec<(RowId, u64)>, QueryError> {
        let schema = self.schema();
        scope_definition(&schema, collection, scope_column)?;
        let (address, scope) = (collection.to_string(), scope.to_string());
        let after = i64::try_from(after).map_err(storage)?;
        let limit = limit.min(MAX_SCOPE_READ);
        self.with_reader(|conn| {
            let mut statement = conn
                .prepare(
                    "SELECT id, seq FROM _departures WHERE collection = ?1 AND scope_column = ?2 AND scope = ?3 AND seq > ?4
                     ORDER BY seq, id LIMIT ?5",
                )
                .map_err(storage)?;
            let limit_value = i64::try_from(limit).map_err(storage)?;
            let mut rows = departure_rows(&mut statement, rusqlite::params![address, scope_column, scope, after, limit_value])?;
            // A full page may end inside one commit: the rest of that commit's departures follow (ruling T4-page).
            if let Some((last_id, last_seq)) = rows.last().filter(|_| rows.len() >= limit).cloned() {
                let mut rest = conn
                    .prepare(
                        "SELECT id, seq FROM _departures WHERE collection = ?1 AND scope_column = ?2 AND scope = ?3 AND seq = ?4
                         AND id > ?5 ORDER BY id",
                    )
                    .map_err(storage)?;
                let last_seq = i64::try_from(last_seq).map_err(storage)?;
                rows.extend(departure_rows(&mut rest, rusqlite::params![address, scope_column, scope, last_seq, last_id.to_string()])?);
            }
            Ok(rows)
        })
    }

    /// The largest sequence number of a row or a departure of one scope (ruling 19); 0 when it has none.
    ///
    /// # Errors
    ///
    /// As [`Database::scope_changes`].
    pub fn newest_in_scope(&self, collection: &CollectionName, scope_column: &str, scope: &RowId) -> Result<u64, QueryError> {
        let schema = self.schema();
        let (address, scope_text) = (collection.to_string(), scope.to_string());
        // One reader transaction, so that the rows and the departures are of one snapshot.
        self.with_reader(|conn| {
            let rows = newest_row_in_scope(conn, &schema, collection, scope_column, scope)?;
            let departed: Option<i64> = conn
                .query_row(
                    "SELECT max(seq) FROM _departures WHERE collection = ?1 AND scope_column = ?2 AND scope = ?3",
                    rusqlite::params![address, scope_column, scope_text],
                    |r| r.get(0),
                )
                .map_err(storage)?;
            let departed = departed
                .map_or(Ok(0), |seq| u64::try_from(seq).map_err(|e| storage(format!("the sequence number {seq} is out of range: {e}"))))?;
            Ok(rows.max(departed))
        })
    }

    /// The rows that `scope_changes` reads, and how many steps of full table scan its statement took.
    ///
    /// # Errors
    ///
    /// As [`Database::scope_changes`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn scope_changes_full_scans(
        &self,
        collection: &CollectionName,
        scope_column: &str,
        scope: &RowId,
    ) -> Result<(Vec<(RowId, u64)>, i32), QueryError> {
        let schema = self.schema();
        self.with_reader(|conn| {
            let page = ScopePage { after: None, limit: MAX_SCOPE_READ, most: None };
            scope_changes_on(conn, &schema, collection, scope_column, scope, page).map(|(changes, scans)| (changes.rows, scans))
        })
    }
}
