//! The commands of `ferrobase data`: work on a data directory that no server holds.
use std::path::Path;

use anyhow::Context;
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
