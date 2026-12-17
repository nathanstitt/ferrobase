//! The lockfile of the npm packages (plan 4g, ruling 15): the table `_package_lock`. **[hard]**
//!
//! The columns `dependencies` and `peers` hold edge JSON that this module stores and compares as text, byte for byte,
//! and never parses.
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use rusqlite::{Connection, params};

/// The table of the lockfile.
pub const PACKAGE_LOCK_DDL: &str = "CREATE TABLE IF NOT EXISTS _package_lock (name TEXT NOT NULL, version TEXT NOT NULL, \
  integrity TEXT NOT NULL, resolved TEXT NOT NULL, package TEXT, dependencies TEXT NOT NULL, peers TEXT NOT NULL, \
  optional INTEGER NOT NULL CHECK (optional IN (0, 1)), PRIMARY KEY (name, version)) STRICT";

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
    })
}

/// Each row, ordered by name and version.
///
/// # Errors
/// The error of SQLite.
pub fn lock_rows_on(conn: &Connection) -> rusqlite::Result<Vec<LockRow>> {
    let mut statement = conn.prepare(
        "SELECT name, version, integrity, resolved, package, dependencies, peers, optional FROM _package_lock ORDER BY name, version",
    )?;
    statement.query_map([], row_of)?.collect()
}

/// Makes the table hold exactly `rows`: deletes the rows that `rows` lacks, inserts the new ones, updates a row whose
/// columns differ. The caller holds the write transaction.
///
/// # Errors
/// The error of SQLite.
pub fn replace_lock_on(conn: &Connection, rows: &[LockRow]) -> rusqlite::Result<LockChange> {
    let mut stored: BTreeMap<(String, String), LockRow> =
        lock_rows_on(conn)?.into_iter().map(|row| ((row.name.clone(), row.version.clone()), row)).collect();
    let wanted_keys: BTreeSet<(&str, &str)> = rows.iter().map(|row| (row.name.as_str(), row.version.as_str())).collect();
    let mut change = LockChange::default();
    let gone: Vec<(String, String)> =
        stored.keys().filter(|(name, version)| !wanted_keys.contains(&(name.as_str(), version.as_str()))).cloned().collect();
    for (name, version) in gone {
        conn.execute("DELETE FROM _package_lock WHERE name = ?1 AND version = ?2", params![name, version])?;
        stored.remove(&(name.clone(), version.clone()));
        change.removed.push((name, version));
    }
    for wanted in rows {
        let key = (wanted.name.clone(), wanted.version.clone());
        match stored.get(&key) {
            Some(have) if have == wanted => continue,
            Some(_) => {
                conn.execute(
                    "UPDATE _package_lock SET integrity = ?3, resolved = ?4, package = ?5, dependencies = ?6, peers = ?7, optional = ?8
                     WHERE name = ?1 AND version = ?2",
                    params![
                        wanted.name,
                        wanted.version,
                        wanted.integrity,
                        wanted.resolved,
                        wanted.package,
                        wanted.dependencies,
                        wanted.peers,
                        i64::from(wanted.optional)
                    ],
                )?;
            }
            None => {
                conn.execute(
                    "INSERT INTO _package_lock (name, version, integrity, resolved, package, dependencies, peers, optional)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        wanted.name,
                        wanted.version,
                        wanted.integrity,
                        wanted.resolved,
                        wanted.package,
                        wanted.dependencies,
                        wanted.peers,
                        i64::from(wanted.optional)
                    ],
                )?;
                change.added.push(key.clone());
            }
        }
        stored.insert(key, wanted.clone());
    }
    Ok(change)
}
