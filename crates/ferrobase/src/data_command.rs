//! The commands of `ferrobase data`: work on a data directory that no server holds.
use std::path::Path;

use anyhow::{Context, bail};
use ferrobase_data::connection;
use rusqlite::OpenFlags;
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

/// `data reindex`: checks or makes again the search indexes of the database (spec section 7.4), for an operator who
/// changed the database with another tool. It takes the data-directory lock, so it is refused while a server holds the
/// directory, and it never creates a database.
///
/// Without `check`, each index (or the index of `collection`) is made again from its rows, all in one transaction, and
/// stdout has `reindexed <table>` for each. With `check`, nothing is written; stdout has `ok <table>` or
/// `differs <table>`, and the exit code is 1 when one differs. `json` prints one document instead.
///
/// # Errors
///
/// A data directory with no database, one that a server holds, an address that does not parse, a collection with no
/// search index, or a failed statement.
pub fn reindex(data: &Path, collection: Option<&str>, check: bool, json: bool) -> anyhow::Result<Outcome> {
    let file = database_file(data)?;
    let _lock = crate::lock_data_dir(data)?;
    let wanted = collection
        .map(|address| {
            let name = ferrobase_data::CollectionName::parse(address)
                .with_context(|| format!("the collection address {address} does not parse"))?;
            anyhow::Ok((address, name.table()))
        })
        .transpose()?;
    let mut conn = connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| format!("cannot open {}", file.display()))?;
    conn.execute_batch(ferrobase_data::search::WRITER_PRAGMAS).with_context(|| format!("cannot set the pragmas of {}", file.display()))?;
    let indexed = ferrobase_data::indexed_tables(&conn).with_context(|| format!("cannot read the tables of {}", file.display()))?;
    let tables = match wanted {
        Some((address, table)) if !indexed.contains(&table) => bail!("the collection {address} has no search index"),
        Some((_, table)) => vec![table],
        None => indexed,
    };
    let statuses: Vec<(String, &str)> = if check {
        let mut statuses = Vec::new();
        for table in tables {
            let intact = ferrobase_data::index_is_intact(&conn, &table).with_context(|| format!("cannot check the index of {table}"))?;
            statuses.push((table, if intact { "ok" } else { "differs" }));
        }
        statuses
    } else {
        ferrobase_data::rebuild_indexes(&mut conn, &tables).context("cannot make the search indexes again")?;
        tables.into_iter().map(|table| (table, "reindexed")).collect()
    };
    let differs = statuses.iter().any(|(_, status)| *status == "differs");
    let stdout = if json {
        let status = match (check, differs) {
            (false, _) => "reindexed",
            (true, false) => "ok",
            (true, true) => "differs",
        };
        let indexes: Vec<_> = statuses.iter().map(|(table, status)| json!({"table": table, "status": status})).collect();
        format!("{}\n", json!({"status": status, "indexes": indexes}))
    } else {
        statuses.iter().map(|(table, status)| format!("{status} {table}\n")).collect()
    };
    Ok(Outcome { code: u8::from(differs), stdout, stderr: String::new() })
}
