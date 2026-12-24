//! The table of the installed set of packages (spec 6.2, ruling 18 of plan 4a-1).
//!
//! The rows are in the table `_packages` of the main database. The name starts with `_`, so the change capture ignores the
//! table, raw SQL of server code cannot read or write it, and no client collection names it. The binary writes one row
//! for each package of its base set at each start. The statements are constants with bound values.
use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension, params};

use crate::names::PackageName;
use crate::schema::Peers;

/// The installed packages and what each can address (spec 7.2, ruling 6 of plan 4a-2).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageAccess {
    packages: BTreeMap<PackageName, Peers>,
    /// The foreign keys of the tables: the table (lower case) and the tables that its relation fields point to.
    relations: BTreeMap<String, BTreeSet<String>>,
}

impl PackageAccess {
    /// The set `packages`.
    #[must_use]
    pub fn new(packages: BTreeMap<PackageName, Peers>) -> PackageAccess {
        PackageAccess { packages, relations: BTreeMap::new() }
    }

    /// The set with the relations of `schema` (the foreign keys of the tables).
    #[must_use]
    pub fn with_relations_of(mut self, schema: &crate::schema::Schema) -> PackageAccess {
        for (name, collection) in &schema.collections {
            for field in collection.fields.values() {
                if let crate::schema::FieldType::Relation { target, .. } = &field.field_type {
                    let child = name.table().to_ascii_lowercase();
                    self.relations.entry(child).or_default().insert(target.table().to_ascii_lowercase());
                }
            }
        }
        self
    }

    /// True when the table `table` has a foreign key to one of the tables `written` (lower case).
    #[must_use]
    pub fn relates_to_any(&self, table: &str, written: &BTreeSet<String>) -> bool {
        self.relations.get(&table.to_ascii_lowercase()).is_some_and(|targets| targets.iter().any(|target| written.contains(target)))
    }

    /// One package with no peers.
    #[must_use]
    pub fn single(package: PackageName) -> PackageAccess {
        PackageAccess::new(BTreeMap::from([(package, Peers::default())]))
    }

    /// True when code of `from` may name a collection of `owner` (`None`: a core collection): core, `from` itself, a
    /// required peer of `from`, or an optional peer of `from` that is installed.
    #[must_use]
    pub fn can_address(&self, from: &PackageName, owner: Option<&PackageName>) -> bool {
        let Some(owner) = owner else { return true };
        if owner == from {
            return true;
        }
        let Some(peers) = self.packages.get(from) else { return false };
        peers.required.contains(owner) || (peers.optional.contains(owner) && self.packages.contains_key(owner))
    }

    /// True when `name` is an installed package.
    #[must_use]
    pub fn is_installed(&self, name: &str) -> bool {
        self.packages.keys().any(|installed| installed.as_str() == name)
    }

    /// The installed package that owns the table `table` (spec 8.1, [`crate::table_owner`]); `None` for a core table and
    /// for a table of a package that is not installed.
    #[must_use]
    pub fn owner_of(&self, table: &str) -> Option<&PackageName> {
        let word = crate::names::table_word(table)?;
        // A table name is an SQL identifier: `Notes_x` is `notes_x`.
        self.packages.keys().find(|package| package.as_str().eq_ignore_ascii_case(word))
    }

    /// The peers of `package`.
    #[must_use]
    pub fn peers(&self, package: &PackageName) -> Option<&Peers> {
        self.packages.get(package)
    }

    /// The installed packages, by name.
    pub fn installed(&self) -> impl Iterator<Item = &PackageName> {
        self.packages.keys()
    }
}

/// The table of the installed set. **\[hard\]**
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

/// Deletes the row of the package `name` and gives whether there was one. The uninstall calls it inside the migration
/// transaction.
///
/// # Errors
/// The error of SQLite.
pub fn remove_on(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    Ok(conn.execute("DELETE FROM _packages WHERE name = ?1", params![name])? > 0)
}

/// Sets the `grants` (and `updated_at`) of the row `name`; false when there is no row. The caller holds the write.
///
/// # Errors
/// The error of SQLite.
pub fn set_grants_on(conn: &Connection, name: &str, grants_json: &str, now_ms: i64) -> rusqlite::Result<bool> {
    Ok(conn.execute("UPDATE _packages SET grants = ?2, updated_at = ?3 WHERE name = ?1", params![name, grants_json, now_ms])? > 0)
}

/// Writes `rows` (see `Database::record_packages`) and gives the names that it inserted or updated. A row whose `version`,
/// `manifest`, `schema`, `source` or `grants` differs is updated (`kind` and `origin` stay). The caller holds the
/// write transaction (inside the migration transaction of an operation, in the system scope).
///
/// # Errors
/// The error of SQLite.
pub fn record_on(conn: &Connection, rows: &[PackageRow], now_ms: i64) -> rusqlite::Result<Vec<String>> {
    let mut changed = Vec::new();
    for wanted in rows {
        let stored: Option<(String, String, Option<String>, String, String)> = conn
            .query_row("SELECT version, manifest, schema, source, grants FROM _packages WHERE name = ?1", params![wanted.name], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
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
            Some((version, manifest, schema, source, grants))
                if version != wanted.version
                    || manifest != wanted.manifest
                    || schema != wanted.schema
                    || source != wanted.source
                    || grants != wanted.grants =>
            {
                // `kind` and `origin` stay: a later part writes them by other ways than the base set. The caller gives the
                // `grants` that it wants in force, so an equal text is the only text that writes nothing.
                conn.execute(
                    "UPDATE _packages SET version = ?2, source = ?3, manifest = ?4, schema = ?5, grants = ?7, updated_at = ?6 WHERE name = ?1",
                    params![wanted.name, wanted.version, wanted.source, wanted.manifest, wanted.schema, now_ms, wanted.grants],
                )?;
                changed.push(wanted.name.clone());
            }
            Some(_) => {}
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::PackageAccess;
    use crate::names::PackageName;
    use crate::schema::Peers;

    fn name(text: &str) -> PackageName {
        PackageName::parse(text).unwrap()
    }

    /// `crm` requires `base`, and optionally uses `extra`; `notes` has no peers; `extra` is installed or not.
    fn access(extra_installed: bool) -> PackageAccess {
        let crm = Peers { required: BTreeSet::from([name("base")]), optional: BTreeSet::from([name("extra")]) };
        let mut packages = BTreeMap::from([(name("crm"), crm), (name("base"), Peers::default()), (name("notes"), Peers::default())]);
        if extra_installed {
            packages.insert(name("extra"), Peers::default());
        }
        PackageAccess::new(packages)
    }

    /// P1: a core collection, the package itself, a required peer and an installed optional peer can be addressed; an
    /// absent optional peer and a package that is no peer cannot.
    #[test]
    fn can_address_is_core_self_required_and_installed_optional() {
        let (with, without) = (access(true), access(false));
        let crm = name("crm");
        assert!(with.can_address(&crm, None), "core");
        assert!(with.can_address(&crm, Some(&crm)), "self");
        assert!(with.can_address(&crm, Some(&name("base"))), "required peer");
        assert!(with.can_address(&crm, Some(&name("extra"))), "installed optional peer");
        assert!(!without.can_address(&crm, Some(&name("extra"))), "absent optional peer");
        assert!(!with.can_address(&crm, Some(&name("notes"))), "installed but no peer");
        assert!(!with.can_address(&name("notes"), Some(&crm)), "the relation is not symmetric");
        assert!(without.can_address(&name("notes"), None), "core, from a package with no peers");
        assert!(!PackageAccess::default().can_address(&crm, Some(&name("base"))), "a package that is not installed has no peers");
    }

    #[test]
    fn the_set_is_listed_and_looked_up() {
        let access = access(true);
        assert_eq!(access.installed().map(PackageName::as_str).collect::<Vec<_>>(), ["base", "crm", "extra", "notes"]);
        assert!(access.is_installed("notes"));
        assert!(!access.is_installed("nope"));
        assert_eq!(access.peers(&name("notes")), Some(&Peers::default()));
        assert_eq!(access.peers(&name("nope")), None);
        assert!(PackageAccess::single(name("one")).is_installed("one"));
    }
}
