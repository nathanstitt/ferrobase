//! The record of an operation on the database file of a data directory with no server (plan 4c, rulings 28 and 29): the
//! rows of `_packages` that a start loads, and the rows of `_package_ops`.
use std::path::{Path, PathBuf};

use anyhow::Context;
use ferrobase_data::{PackageRow, connection, package_ops::OpRow};
use rusqlite::{Connection, OpenFlags};

use crate::app::Origin;

/// The database file of `data`, or `None` when the directory has none yet.
///
/// # Errors
/// The file cannot be read.
pub(crate) fn database_file(data: &Path) -> anyhow::Result<Option<PathBuf>> {
    let file = data.join("db").join("data.sqlite");
    match std::fs::symlink_metadata(&file) {
        Ok(_) => Ok(Some(file)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", file.display())),
    }
}

/// A read-only connection to the database of `data`, or `None` when the directory has no database. No byte changes.
///
/// # Errors
/// The database cannot be opened.
pub(crate) fn read_only(data: &Path) -> anyhow::Result<Option<Connection>> {
    let Some(file) = database_file(data)? else { return Ok(None) };
    let conn = connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| format!("cannot open {} to read", file.display()))?;
    Ok(Some(conn))
}

/// True when the database of `conn` has the table `name`. A static text with a bound name.
pub(crate) fn has_table(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)", [name], |row| row.get(0))
}

/// The rows of `_packages` of origin `operator` in the database of `data`, read-only (rulings 4 and 36): a start loads
/// these packages with the base set. A directory with no database (or a database with no `_packages`) has none.
///
/// # Errors
/// The database cannot be opened or read.
pub fn operator_rows(data: &Path) -> anyhow::Result<Vec<PackageRow>> {
    let Some(conn) = read_only(data)? else { return Ok(Vec::new()) };
    let read = || -> rusqlite::Result<Vec<PackageRow>> {
        if !has_table(&conn, "_packages")? {
            return Ok(Vec::new());
        }
        let rows = ferrobase_data::packages::rows_on(&conn)?;
        Ok(rows.into_iter().filter(|row| row.origin == Origin::Operator.as_str()).collect())
    };
    read().with_context(|| format!("cannot read the installed packages of {}", data.display()))
}

/// [`operator_rows`] through a connection that makes and changes no file of the data directory (no `-wal` or `-shm` file
/// either; `connection::open_unchanged`), for a command that must write nothing (`config secret list`, `config show`).
///
/// # Errors
/// The database cannot be opened or read.
pub(crate) fn operator_rows_unchanged(data: &Path) -> anyhow::Result<Vec<PackageRow>> {
    let Some(file) = database_file(data)? else { return Ok(Vec::new()) };
    let conn = connection::open_unchanged(&file, false).with_context(|| format!("cannot open {} to read", file.display()))?;
    let read = || -> rusqlite::Result<Vec<PackageRow>> {
        if !has_table(&conn, "_packages")? {
            return Ok(Vec::new());
        }
        let rows = ferrobase_data::packages::rows_on(&conn)?;
        Ok(rows.into_iter().filter(|row| row.origin == Origin::Operator.as_str()).collect())
    };
    read().with_context(|| format!("cannot read the installed packages of {}", data.display()))
}

/// True when the database of `data` has a `planned` or `running` operation, read-only (no byte changes).
///
/// # Errors
/// The database cannot be opened or read.
pub(crate) fn has_active_op(data: &Path) -> anyhow::Result<bool> {
    let Some(conn) = read_only(data)? else { return Ok(false) };
    let read = || -> rusqlite::Result<bool> {
        if !has_table(&conn, "_package_ops")? {
            return Ok(false);
        }
        conn.query_row("SELECT EXISTS (SELECT 1 FROM _package_ops WHERE state IN ('planned', 'running'))", [], |row| row.get(0))
    };
    read().with_context(|| format!("cannot read the operations of {}", data.display()))
}

/// The operations of the database of `data`, read-only: the newest `limit`, newest first, or the one of `id`.
///
/// # Errors
/// A directory with no database, or a database that cannot be read.
pub(crate) fn ops_offline(data: &Path, id: Option<&str>, limit: u32) -> anyhow::Result<Vec<OpRow>> {
    let conn = read_only(data)?.with_context(|| format!("the data directory {} has no database", data.display()))?;
    let read = || -> rusqlite::Result<Vec<OpRow>> {
        if !has_table(&conn, "_package_ops")? {
            return Ok(Vec::new());
        }
        match id {
            Some(id) => Ok(ferrobase_data::package_ops::op_on(&conn, id)?.into_iter().collect()),
            None => ferrobase_data::package_ops::ops_on(&conn, limit),
        }
    };
    read().with_context(|| format!("cannot read the operations of {}", data.display()))
}
