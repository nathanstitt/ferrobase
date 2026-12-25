//! The lockfile of the npm packages (plan 4g, ruling 15): the table `_package_lock`. **\[hard\]**
//!
//! The columns `dependencies` and `peers` hold edge JSON that this module stores and compares as text, byte for byte,
//! and never parses. The columns `os`, `cpu` and `libc` hold the platform lists of the version as JSON arrays of
//! strings, so a reused row is checked against the platform with no fetch.
use std::{collections::BTreeMap, fmt};

use rusqlite::{Connection, params};

/// The table of the lockfile.
pub const PACKAGE_LOCK_DDL: &str = "CREATE TABLE IF NOT EXISTS _package_lock (name TEXT NOT NULL, version TEXT NOT NULL, \
  integrity TEXT NOT NULL, resolved TEXT NOT NULL, package TEXT, dependencies TEXT NOT NULL, peers TEXT NOT NULL, \
  optional INTEGER NOT NULL CHECK (optional IN (0, 1)), os TEXT NOT NULL, cpu TEXT NOT NULL, libc TEXT NOT NULL, \
  PRIMARY KEY (name, version)) STRICT";

/// A platform list as its column text: a JSON array of strings.
fn list_text(list: &[String]) -> rusqlite::Result<String> {
    serde_json::to_string(list).map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

/// The platform list of a column.
fn list_of(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Vec<String>> {
    let text: String = row.get(index)?;
    ferrobase_json::from_str(&text)
        .map_err(|error| rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, Box::new(error)))
}

/// One row of the lockfile. `resolved` is never printed: a URL query can hold a short-lived secret.
#[derive(Clone, PartialEq, Eq)]
pub struct LockRow {
    /// The npm name of the package.
    pub name: String,
    /// The version.
    pub version: String,
    /// The integrity (SRI) of the tarball.
    pub integrity: String,
    /// The URL of the tarball, as the registry gave it.
    pub resolved: String,
    /// The Ferrobase package that this row is the root of, or `None` for a dependency.
    pub package: Option<String>,
    /// The edges of the dependencies, as JSON text.
    pub dependencies: String,
    /// The edges of the peers, as JSON text.
    pub peers: String,
    /// Only optional edges reach the row.
    pub optional: bool,
    /// The `os` list of the version (npm's names; `!x` excludes), so a reused row is checked with no fetch.
    pub os: Vec<String>,
    /// The `cpu` list of the version.
    pub cpu: Vec<String>,
    /// The `libc` list of the version.
    pub libc: Vec<String>,
}

impl fmt::Debug for LockRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LockRow")
            .field("name", &self.name)
            .field("version", &self.version)
            .field("integrity", &self.integrity)
            .field("resolved", &format_args!("<url>"))
            .field("package", &self.package)
            .field("dependencies", &self.dependencies)
            .field("peers", &self.peers)
            .field("optional", &self.optional)
            .field("os", &self.os)
            .field("cpu", &self.cpu)
            .field("libc", &self.libc)
            .finish()
    }
}

/// What `replace_lock_on` changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LockChange {
    /// The `(name, version)` of each inserted row.
    pub added: Vec<(String, String)>,
    /// The `(name, version)` of each deleted row.
    pub removed: Vec<(String, String)>,
}

fn row_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<LockRow> {
    Ok(LockRow {
        name: row.get(0)?,
        version: row.get(1)?,
        integrity: row.get(2)?,
        resolved: row.get(3)?,
        package: row.get(4)?,
        dependencies: row.get(5)?,
        peers: row.get(6)?,
        optional: row.get::<_, i64>(7)? != 0,
        os: list_of(row, 8)?,
        cpu: list_of(row, 9)?,
        libc: list_of(row, 10)?,
    })
}

/// Each row, ordered by name and version.
///
/// # Errors
/// The error of SQLite.
pub fn lock_rows_on(conn: &Connection) -> rusqlite::Result<Vec<LockRow>> {
    let mut statement = conn.prepare(
        "SELECT name, version, integrity, resolved, package, dependencies, peers, optional, os, cpu, libc FROM _package_lock \
         ORDER BY name, version",
    )?;
    statement.query_map([], row_of)?.collect()
}

/// Makes the table hold exactly `rows`: deletes the rows that `rows` lacks, inserts the new ones, updates a row whose
/// columns differ. It takes the connection of the caller's open transaction (a `Transaction` derefs to it; the migration
/// transaction of an operation is `BEGIN IMMEDIATE` on the connection), so a failure rolls the whole set back.
/// `LockChange.added` and `removed` are both in key order (name, then version).
///
/// # Errors
/// `SQLITE_MISUSE` when the connection has no open transaction (the write would commit alone); a constraint error
/// (`SQLITE_CONSTRAINT_PRIMARYKEY`) before any write when two rows of `rows` have one `(name, version)`; else the error of
/// SQLite.
pub fn replace_lock_on(conn: &Connection, rows: &[LockRow]) -> rusqlite::Result<LockChange> {
    if conn.is_autocommit() {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_MISUSE),
            Some("the lockfile is written inside a transaction".to_string()),
        ));
    }
    let mut wanted_by_key: BTreeMap<(&str, &str), &LockRow> = BTreeMap::new();
    for row in rows {
        if wanted_by_key.insert((row.name.as_str(), row.version.as_str()), row).is_some() {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY),
                Some(format!("two lock rows for {}@{}", row.name, row.version)),
            ));
        }
    }
    let stored: BTreeMap<(String, String), LockRow> =
        lock_rows_on(conn)?.into_iter().map(|row| ((row.name.clone(), row.version.clone()), row)).collect();
    let mut change = LockChange::default();
    for (name, version) in stored.keys() {
        if !wanted_by_key.contains_key(&(name.as_str(), version.as_str())) {
            conn.execute("DELETE FROM _package_lock WHERE name = ?1 AND version = ?2", params![name, version])?;
            change.removed.push((name.clone(), version.clone()));
        }
    }
    for (&(name, version), &wanted) in &wanted_by_key {
        let key = (name.to_string(), version.to_string());
        match stored.get(&key) {
            Some(have) if have == wanted => {}
            Some(_) => {
                conn.execute(
                    "UPDATE _package_lock SET integrity = ?3, resolved = ?4, package = ?5, dependencies = ?6, peers = ?7, optional = ?8,
                     os = ?9, cpu = ?10, libc = ?11 WHERE name = ?1 AND version = ?2",
                    params![
                        wanted.name,
                        wanted.version,
                        wanted.integrity,
                        wanted.resolved,
                        wanted.package,
                        wanted.dependencies,
                        wanted.peers,
                        i64::from(wanted.optional),
                        list_text(&wanted.os)?,
                        list_text(&wanted.cpu)?,
                        list_text(&wanted.libc)?
                    ],
                )?;
            }
            None => {
                conn.execute(
                    "INSERT INTO _package_lock (name, version, integrity, resolved, package, dependencies, peers, optional, os, cpu, libc)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        wanted.name,
                        wanted.version,
                        wanted.integrity,
                        wanted.resolved,
                        wanted.package,
                        wanted.dependencies,
                        wanted.peers,
                        i64::from(wanted.optional),
                        list_text(&wanted.os)?,
                        list_text(&wanted.cpu)?,
                        list_text(&wanted.libc)?
                    ],
                )?;
                change.added.push(key);
            }
        }
    }
    Ok(change)
}
