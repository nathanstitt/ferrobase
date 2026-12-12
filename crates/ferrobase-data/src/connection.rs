//! The one place that opens a SQLite connection for the product: the writer and the readers of a
//! [`crate::Database`], the connections of the migration commands, and the scratch connections that check a
//! shape.
//!
//! Each connection has double-quoted text off (`SQLITE_DBCONFIG_DQS_DML` and `SQLITE_DBCONFIG_DQS_DDL`), so
//! `"x"` is a name only. SQLite's default reads `"x"` as the text 'x' when no column `x` exists: a migration that
//! copies a missing column then copies its name as text and applies with no error. With the setting off, a
//! missing name is the error `no such column`. A text value is written with single quotes.
//!
//! Each connection also gets the chain of [`crate::authorizer`] as its one authorizer, with no layer.
//!
//! `clippy.toml` disallows rusqlite's open functions everywhere else, so clippy finds any other open.
#![expect(clippy::disallowed_methods, reason = "the one module that may open a connection: it turns double-quoted text off")]
use std::path::Path;

use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags};

/// Opens or makes the database file at `path` for reads and writes (rusqlite's default flags).
///
/// # Errors
///
/// The file cannot be opened, or the setting cannot be changed.
pub fn open(path: impl AsRef<Path>) -> rusqlite::Result<Connection> {
    strict(Connection::open(path)?)
}

/// Opens the database file at `path` with `flags`.
///
/// # Errors
///
/// The file cannot be opened with these flags, or the setting cannot be changed.
pub fn open_with_flags(path: impl AsRef<Path>, flags: OpenFlags) -> rusqlite::Result<Connection> {
    strict(Connection::open_with_flags(path, flags)?)
}

/// Opens a new database in memory.
///
/// # Errors
///
/// SQLite cannot open it, or the setting cannot be changed.
pub fn open_in_memory() -> rusqlite::Result<Connection> {
    strict(Connection::open_in_memory()?)
}

/// Turns double-quoted text off for statements and for schema statements, and installs the authorizer chain.
fn strict(conn: Connection) -> rusqlite::Result<Connection> {
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DML, false)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DDL, false)?;
    crate::authorizer::install(&conn, Vec::new());
    Ok(conn)
}
