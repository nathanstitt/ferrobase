//! The one place that opens a SQLite connection for the product: the writer and the readers of a
//! [`crate::Database`], the connections of the migration commands, and the scratch connections that check a
//! shape.
//!
//! Each connection has double-quoted text off (`SQLITE_DBCONFIG_DQS_DML` and `SQLITE_DBCONFIG_DQS_DDL`), so
//! `"x"` is a name only. SQLite's default reads `"x"` as the text 'x' when no column `x` exists: a migration that
//! copies a missing column then copies its name as text and applies with no error. With the setting off, a
//! missing name is the error `no such column`. A text value is written with single quotes.
//!
//! Each connection also gets the chain of [`crate::authorizer`] as its one authorizer, with no layer, and the SQL
//! functions `fold` and `natural` of [`crate::text_keys`].
//!
//! `clippy.toml` disallows rusqlite's open functions everywhere else, so clippy finds any other open.
#![expect(clippy::disallowed_methods, reason = "the one module that may open a connection: it turns double-quoted text off")]
use std::path::Path;

use rusqlite::config::DbConfig;
use rusqlite::limits::Limit;
use rusqlite::{Connection, OpenFlags};

/// The most bytes of one value that the store holds, and of one row (SQLite's `SQLITE_LIMIT_LENGTH` bounds both).
/// Each connection that writes values of a row has this limit ([`limit_stored_values`]), and a read's limit is never
/// below it, so a read never raises on a stored value: an error would tell that a row which the read rule hides exists.
/// It does not follow the memory limit of a call. The bytes of a file are not in SQLite.
pub const MAX_STORED_VALUE_BYTES: usize = 16 * 1_048_576;

/// Sets [`MAX_STORED_VALUE_BYTES`] on a connection that writes values of a row.
///
/// # Errors
///
/// SQLite refuses the limit (it does not for a valid category).
pub fn limit_stored_values(conn: &Connection) -> rusqlite::Result<()> {
    conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, i32::try_from(MAX_STORED_VALUE_BYTES).unwrap_or(i32::MAX))?;
    Ok(())
}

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

/// A connection that reads `file` and changes nothing on disk (the rules of 1e-1 ruling 38). With no `-wal` file (a
/// database that closed cleanly) it is read-only and `immutable`: SQLite makes no `-wal` or `-shm` file. With a `-wal`
/// file the frames must be read: it is read-write with no create, `query_only`, no checkpoint at close, and, when there
/// is no `-shm` file, an exclusive lock with the index in the heap (so no `-shm` file is made). With a `-shm` file
/// (a server runs) the index is shared and a reader sees each new commit. It sets `trusted_schema = OFF` and
/// `SQLITE_DBCONFIG_DEFENSIVE`.
///
/// With `no_follow` the open refuses a path that holds a link (`SQLITE_OPEN_NOFOLLOW`), so a swap of the file for a link
/// after a check is not followed. A caller whose data directory may sit behind a link passes `false`, or resolves the
/// path first.
///
/// # Errors
///
/// The file cannot be opened, or a setting cannot be changed.
pub fn open_unchanged(file: &Path, no_follow: bool) -> rusqlite::Result<Connection> {
    let follow = if no_follow { OpenFlags::SQLITE_OPEN_NOFOLLOW } else { OpenFlags::empty() };
    let mut wal = file.as_os_str().to_os_string();
    wal.push("-wal");
    let conn = if std::fs::symlink_metadata(&wal).is_err() {
        let mut uri = String::from("file:");
        for byte in file.as_os_str().as_encoded_bytes() {
            if byte.is_ascii_alphanumeric() || b"/-_.".contains(byte) {
                uri.push(char::from(*byte));
            } else {
                uri.push_str(&format!("%{byte:02X}"));
            }
        }
        uri.push_str("?immutable=1");
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX | follow;
        open_with_flags(uri, flags)?
    } else {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | follow;
        let conn = open_with_flags(file, flags)?;
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
        let mut shm = file.as_os_str().to_os_string();
        shm.push("-shm");
        if std::fs::symlink_metadata(&shm).is_err() {
            conn.execute_batch("PRAGMA locking_mode = EXCLUSIVE")?;
        }
        conn.execute_batch("PRAGMA query_only = ON")?;
        conn
    };
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    Ok(conn)
}

/// Opens a new database in memory.
///
/// # Errors
///
/// SQLite cannot open it, or the setting cannot be changed.
pub fn open_in_memory() -> rusqlite::Result<Connection> {
    strict(Connection::open_in_memory()?)
}

/// Turns double-quoted text off for statements and for schema statements, installs the authorizer chain, and
/// registers the SQL functions `fold` and `natural` (`crate::text_keys`).
fn strict(conn: Connection) -> rusqlite::Result<Connection> {
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DML, false)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DDL, false)?;
    crate::authorizer::install(&conn, Vec::new());
    crate::text_keys::register_text_functions(&conn)?;
    Ok(conn)
}
