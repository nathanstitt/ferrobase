//! The table of the installed set of packages (spec 6.2, ruling 18 of plan 4a-1).
//!
//! The rows are in the table `_packages` of the main database. The name starts with `_`, so the change capture ignores the
//! table, raw SQL of server code cannot read or write it, and no client collection names it. The binary writes one row
//! for each package of its base set at each start. The statements are constants with bound values.
use rusqlite::{Connection, OptionalExtension, params};

/// The table of the installed set. **[hard]**
pub(crate) const PACKAGES_DDL: &str = "CREATE TABLE IF NOT EXISTS _packages (
    name TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('js', 'rust')),
    origin TEXT NOT NULL CHECK (origin IN ('app', 'operator')),
    version TEXT NOT NULL,
    source TEXT NOT NULL,
    manifest TEXT NOT NULL,
    schema TEXT,
    grants TEXT NOT NULL,
    installed_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;";

/// One row of `_packages`. The JSON columns are texts that the caller made (`source`, `manifest`, `schema`, `grants`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageRow {
    /// The name of the package.
    pub name: String,
    /// `js` or `rust`.
    pub kind: String,
    /// `app` or `operator`.
    pub origin: String,
    /// The version of the package.
    pub version: String,
    /// Where the package comes from, as JSON text: `{"local":"packages/<name>"}`.
    pub source: String,
    /// The compiled manifest, as JSON text.
    pub manifest: String,
    /// The compiled schema, as JSON text, or `None` for a package with no `schema.ts`.
    pub schema: Option<String>,
    /// The grants of the package, as JSON text.
    pub grants: String,
    /// The time of the first write of the row, in ms since the epoch (UTC).
    pub installed_at: i64,
    /// The time of the last change of the version, the manifest, the schema or the source, in ms since the epoch (UTC).
    pub updated_at: i64,
}

fn row_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<PackageRow> {
    Ok(PackageRow {
        name: row.get(0)?,
        kind: row.get(1)?,
        origin: row.get(2)?,
        version: row.get(3)?,
        source: row.get(4)?,
        manifest: row.get(5)?,
        schema: row.get(6)?,
        grants: row.get(7)?,
        installed_at: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

/// The rows, by name, read on `conn`: a reader of the database, or the read-only connection of a command that opens the
/// file beside a server.
///
/// # Errors
/// The error of SQLite, also for a database with no `_packages` (one that no server of this version opened).
pub fn rows_on(conn: &Connection) -> rusqlite::Result<Vec<PackageRow>> {
    let mut statement = conn.prepare(
        "SELECT name, kind, origin, version, source, manifest, schema, grants, installed_at, updated_at FROM _packages ORDER BY name",
    )?;
    statement.query_map([], row_of)?.collect()
}

/// Writes `rows` (see `Database::record_packages`) and gives the names that it inserted or updated. The caller holds the
/// write transaction.
pub(crate) fn record_on(conn: &Connection, rows: &[PackageRow], now_ms: i64) -> rusqlite::Result<Vec<String>> {
    let mut changed = Vec::new();
    for wanted in rows {
        let stored: Option<(String, String, Option<String>, String)> = conn
            .query_row("SELECT version, manifest, schema, source FROM _packages WHERE name = ?1", params![wanted.name], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .optional()?;
        match stored {
            None => {
                conn.execute(
                    "INSERT INTO _packages (name, kind, origin, version, source, manifest, schema, grants, installed_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
                    params![
                        wanted.name,
                        wanted.kind,
                        wanted.origin,
                        wanted.version,
                        wanted.source,
                        wanted.manifest,
                        wanted.schema,
                        wanted.grants,
                        now_ms
                    ],
                )?;
                changed.push(wanted.name.clone());
            }
            Some((version, manifest, schema, source))
                if version != wanted.version || manifest != wanted.manifest || schema != wanted.schema || source != wanted.source =>
            {
                // `kind`, `origin` and `grants` stay: a later part writes them by other ways than the base set.
                conn.execute(
                    "UPDATE _packages SET version = ?2, source = ?3, manifest = ?4, schema = ?5, updated_at = ?6 WHERE name = ?1",
                    params![wanted.name, wanted.version, wanted.source, wanted.manifest, wanted.schema, now_ms],
                )?;
                changed.push(wanted.name.clone());
            }
            Some(_) => {}
        }
    }
    Ok(changed)
}
