//! Full-text search (part 1d).
//!
//! A collection with a search index has an FTS5 table and three triggers that keep it equal to the rows.
//! An `INSERT OR REPLACE` that removes a row runs the delete trigger only when `recursive_triggers` is on, so
//! each connection that writes rows sets [`WRITER_PRAGMAS`].
use rusqlite::Connection;

/// The pragmas of each connection that writes rows: an `INSERT OR REPLACE` that removes a row then runs the delete trigger.
pub const WRITER_PRAGMAS: &str = "PRAGMA recursive_triggers = ON;";

/// Sets the pragmas again after a `with_writer` closure. `Err` says what could not be set.
pub(crate) fn restore_write_pragmas(conn: &Connection) -> Result<(), String> {
    let read = || {
        conn.query_row("PRAGMA recursive_triggers", [], |r| r.get::<_, i64>(0))
            .map_err(|e| format!("PRAGMA recursive_triggers cannot be read: {e}"))
    };
    if read()? == 1 {
        return Ok(());
    }
    tracing::warn!("a closure on the writer thread turned recursive triggers off; they are turned on again");
    conn.execute_batch(WRITER_PRAGMAS).map_err(|e| format!("recursive triggers cannot be turned on: {e}"))?;
    match read()? {
        1 => Ok(()),
        found => Err(format!("recursive triggers do not turn on (PRAGMA recursive_triggers reads {found})")),
    }
}
