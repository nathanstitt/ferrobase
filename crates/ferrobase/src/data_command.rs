//! The commands of `ferrobase data`: work on a data directory that no server holds.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, bail};
use ferrobase_data::{SearchIndex, connection};
use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::json;

use crate::migrate::{Outcome, database_file};

/// An id as the commands print it: its 8 bytes as 16 lower-case hex characters.
fn hex(id: u64) -> String {
    format!("{id:016x}")
}

/// `data new-id`: writes a new random database id into `_meta` (the code that makes the id at the first
/// open) and prints the old and the new id in hex, as two lines or with `json` as one document. Every
/// session fingerprint then changes, so every reconnect gets snapshots.
///
/// For an operator who restored the data directory from an older backup by hand: its sequence numbers
/// go back, and a client could get a delta that misses changes. It takes the data-directory lock, so it
/// is refused while a server holds the directory, and it never creates a database.
///
/// # Errors
///
/// A data directory with no database, one that a server holds, or a database that has no id.
pub fn new_id(data: &Path, json: bool) -> anyhow::Result<Outcome> {
    let file = database_file(data)?;
    let _lock = crate::lock_data_dir(data)?;
    let mut conn = connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| format!("cannot open {}", file.display()))?;
    conn.execute_batch(ferrobase_data::search::WRITER_PRAGMAS).with_context(|| format!("cannot set the pragmas of {}", file.display()))?;
    let (old, new) =
        ferrobase_data::replace_database_id(&mut conn).with_context(|| format!("cannot change the id of {}", file.display()))?;
    let stdout = if json {
        format!("{}\n", json!({"status": "changed", "old": hex(old), "new": hex(new)}))
    } else {
        format!("old id {}\nnew id {}\n", hex(old), hex(new))
    };
    Ok(Outcome { code: 0, stdout, stderr: String::new() })
}

/// The result of `data reindex` for one index. The order of the variants is the order of badness: the worst result of
/// a run gives its status and its exit code.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum IndexResult {
    Ok,
    Reindexed,
    /// What differs from the schema or from the rows.
    Differs(Vec<String>),
    /// Why the index could not be checked or made again.
    Error(String),
}

impl IndexResult {
    fn status(&self) -> &'static str {
        match self {
            IndexResult::Ok => "ok",
            IndexResult::Reindexed => "reindexed",
            IndexResult::Differs(_) => "differs",
            IndexResult::Error(_) => "error",
        }
    }

    fn line(&self, table: &str) -> String {
        match self {
            IndexResult::Ok | IndexResult::Reindexed => format!("{} {table}\n", self.status()),
            IndexResult::Differs(reasons) => format!("differs {table}: {}\n", reasons.join("; ")),
            IndexResult::Error(message) => format!("error {table}: {message}\n"),
        }
    }

    fn json(&self, table: &str) -> serde_json::Value {
        match self {
            IndexResult::Ok | IndexResult::Reindexed => json!({"table": table, "status": self.status()}),
            IndexResult::Differs(reasons) => json!({"table": table, "status": "differs", "reasons": reasons}),
            IndexResult::Error(message) => json!({"table": table, "status": "error", "message": message}),
        }
    }
}

/// True when the database has an object of `kind` (`table` or `trigger`) with this name.
fn has_object(conn: &Connection, kind: &str, name: &str) -> rusqlite::Result<bool> {
    conn.prepare_cached("SELECT 1 FROM sqlite_schema WHERE type = ?1 AND name = ?2")?.exists([kind, name])
}

/// The schema's index of `table`, or the result that keeps it from being checked or made again: the table does not
/// exist, or the schema declares no index on it.
fn usable<'a>(conn: &Connection, table: &str, index: Option<&'a SearchIndex>) -> rusqlite::Result<Result<&'a SearchIndex, IndexResult>> {
    if !has_object(conn, "table", table)? {
        return Ok(Err(IndexResult::Error(format!("the table {table} does not exist"))));
    }
    Ok(index.ok_or_else(|| IndexResult::Error(format!("the schema declares no search index on {table}"))))
}

/// True when the stored SQL of an object and the statement that makes it have the same normal form.
fn same_sql(stored: &str, wanted: &str) -> bool {
    let normal = |sql: &str| ferrobase_migrate::lex::normalize(sql.trim().trim_end_matches(';')).ok();
    matches!((normal(stored), normal(wanted)), (Some(a), Some(b)) if a == b)
}

/// Compares the index of `table` with the schema's `index` (the virtual table and the triggers by their normal SQL,
/// and the shadow tables of the engine), then with the rows. Writes nothing.
fn check_index(conn: &Connection, table: &str, index: Option<&SearchIndex>) -> rusqlite::Result<IndexResult> {
    let index = match usable(conn, table, index)? {
        Ok(index) => index,
        Err(result) => return Ok(result),
    };
    let engine = ferrobase_data::engine();
    let names = engine.names(table);
    let objects = engine.objects(table, index);
    // `objects.create` makes the virtual table, then the triggers in the order of `names.triggers`.
    let kinds =
        std::iter::once(("virtual table", "table", &names.index)).chain(names.triggers.iter().map(|name| ("trigger", "trigger", name)));
    let mut reasons = Vec::new();
    for ((what, kind, name), wanted) in kinds.zip(&objects.create) {
        let stored: Option<String> = conn
            .prepare_cached("SELECT sql FROM sqlite_schema WHERE type = ?1 AND name = ?2")?
            .query_row([kind, name.as_str()], |row| row.get(0))
            .optional()?;
        match stored {
            None => reasons.push(format!("the {what} {name} is missing")),
            Some(stored) if !same_sql(&stored, wanted) => reasons.push(format!("the {what} {name} differs from the schema")),
            Some(_) => {}
        }
    }
    if has_object(conn, "table", &names.index)? {
        for shadow in &names.shadow_tables {
            if !has_object(conn, "table", shadow)? {
                reasons.push(format!("the shadow table {shadow} is missing"));
            }
        }
    }
    if !reasons.is_empty() {
        return Ok(IndexResult::Differs(reasons));
    }
    Ok(match ferrobase_data::index_is_intact(conn, table) {
        Ok(true) => IndexResult::Ok,
        Ok(false) => IndexResult::Differs(vec!["the index differs from the rows".to_string()]),
        Err(error) => IndexResult::Error(error.to_string()),
    })
}

/// Makes the index of `table` again from the schema's `index`, in a savepoint of `tx`: a failure rolls back this table
/// only.
fn repair_index(tx: &mut rusqlite::Transaction<'_>, table: &str, index: Option<&SearchIndex>) -> rusqlite::Result<IndexResult> {
    let index = match usable(tx, table, index)? {
        Ok(index) => index,
        Err(result) => return Ok(result),
    };
    let savepoint = tx.savepoint()?;
    match ferrobase_data::rebuild_index(&savepoint, table, index) {
        Ok(()) => {
            savepoint.commit()?;
            Ok(IndexResult::Reindexed)
        }
        // Dropping the savepoint rolls it back.
        Err(error) => Ok(IndexResult::Error(error.to_string())),
    }
}

/// `data reindex`: checks or makes again the search indexes of the database (spec section 7.4), for an operator who
/// changed the database with another tool. It takes the data-directory lock, so it is refused while a server holds the
/// directory, and it never creates a database.
///
/// The indexes are those that the compiled schema of `app` declares and those that the database has. Without `check`,
/// each index (or the index of `collection`) is made again from the schema and its rows: every object of the index is
/// removed and made again, and the index is filled. All indexes are in one transaction, each in its own savepoint, so
/// one that fails does not stop the others. With `check`, nothing is written, also beside a WAL that a crash left: each
/// index is compared with the schema (virtual table, shadow tables, triggers) and then with its rows. Each index gets a
/// line (`ok`, `differs` with the reasons, `reindexed`, `error` with the message), or with `json` an entry of one
/// document. The exit code is 1 when one index differs or has an error.
///
/// # Errors
///
/// A data directory with no database, one that a server holds, a schema that does not load, an address that does not
/// parse, a collection with no search index, or a database that cannot be opened or read.
pub async fn reindex(app: &Path, data: &Path, collection: Option<&str>, check: bool, json: bool) -> anyhow::Result<Outcome> {
    let file = database_file(data)?;
    let _lock = crate::lock_data_dir(data)?;
    let wanted = collection
        .map(|address| {
            let name = ferrobase_data::CollectionName::parse(address)
                .with_context(|| format!("the collection address {address} does not parse"))?;
            anyhow::Ok((address, name.table()))
        })
        .transpose()?;
    let schema = crate::load_schema(app).await?;
    let declared: BTreeMap<String, SearchIndex> =
        schema.collections.iter().filter_map(|(name, collection)| collection.search.clone().map(|index| (name.table(), index))).collect();
    let mut conn = connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| format!("cannot open {}", file.display()))?;
    if check {
        // The check must not write. On close SQLite checkpoints a WAL (a crash can leave one) and deletes it; and a
        // connection makes the shared-memory file of a WAL at its first read unless its locking mode is exclusive
        // (the command holds the data-directory lock, so no other process reads the file).
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
            .with_context(|| format!("cannot keep {} from a checkpoint", file.display()))?;
        conn.execute_batch("PRAGMA locking_mode = EXCLUSIVE").with_context(|| format!("cannot lock {}", file.display()))?;
    }
    conn.execute_batch(ferrobase_data::search::WRITER_PRAGMAS).with_context(|| format!("cannot set the pragmas of {}", file.display()))?;
    let indexed = ferrobase_data::indexed_tables(&conn).with_context(|| format!("cannot read the tables of {}", file.display()))?;
    let all: BTreeSet<String> = declared.keys().cloned().chain(indexed).collect();
    let tables: Vec<String> = match wanted {
        Some((address, table)) if !all.contains(&table) => bail!("the collection {address} has no search index"),
        Some((_, table)) => vec![table],
        None => all.into_iter().collect(),
    };
    let mut results = Vec::new();
    if check {
        for table in tables {
            let result = check_index(&conn, &table, declared.get(&table)).with_context(|| format!("cannot check the index of {table}"))?;
            results.push((table, result));
        }
    } else {
        let mut tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).context("cannot start the transaction")?;
        for table in tables {
            let result =
                repair_index(&mut tx, &table, declared.get(&table)).with_context(|| format!("cannot make the index of {table} again"))?;
            results.push((table, result));
        }
        tx.commit().context("cannot commit the search indexes")?;
    }
    let worst = results.iter().map(|(_, result)| result).max();
    let failed = matches!(worst, Some(IndexResult::Differs(_) | IndexResult::Error(_)));
    let stdout = if json {
        let status = worst.map_or(if check { "ok" } else { "reindexed" }, IndexResult::status);
        let indexes: Vec<_> = results.iter().map(|(table, result)| result.json(table)).collect();
        format!("{}\n", json!({"status": status, "indexes": indexes}))
    } else {
        results.iter().map(|(table, result)| result.line(table)).collect()
    };
    Ok(Outcome { code: u8::from(failed), stdout, stderr: String::new() })
}
