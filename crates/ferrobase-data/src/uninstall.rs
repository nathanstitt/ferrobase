//! The core part of an uninstall (plan 4c, Task 4, rulings 13 and 14).
//!
//! The stored downs of the package drop each table, index and trigger that it owns (Task 3 runs them). This module has
//! no DDL: it names what the package owns, counts it, and deletes the rows of the package in the core tables. Each
//! statement is a static text with bound values; a table name is never put into SQL text.
use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, params};

use crate::names::{CollectionName, PackageName, table_owner};

/// One table that a package owns, with its row count.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnedTable {
    /// The name of the table.
    pub name: String,
    /// The rows of the table.
    pub rows: u64,
}

/// What the uninstall of a package removes.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Owned {
    /// The package.
    pub package: String,
    /// The tables that the package owns (the tables of its search indexes too).
    pub tables: Vec<OwnedTable>,
    /// The indexes whose name is the package's.
    pub indexes: Vec<String>,
    /// The triggers whose name is the package's (the triggers of its search indexes too).
    pub triggers: Vec<String>,
    /// The rows of the core tables that the uninstall deletes, by table.
    pub core_rows: BTreeMap<String, u64>,
}

/// What [`uninstall_on`] deleted.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UninstallReport {
    /// The rows that it deleted, by core table.
    pub deleted: BTreeMap<String, u64>,
    /// The files that it freed: each hash is in the trash, and a sweep of the trash keeps a hash that another file holds.
    pub files_freed: u64,
}

/// Why a count or a clean-up of a package failed.
#[derive(Debug, thiserror::Error)]
pub enum UninstallError {
    /// A table, a collection or a file field does not belong to the package; nothing was written.
    #[error("{what} does not belong to the package {package}")]
    NotOwned {
        /// The package.
        package: String,
        /// What was given: a table, a collection or the collection of a file field.
        what: String,
    },
    /// SQLite failed.
    #[error("{0}")]
    Sqlite(#[from] rusqlite::Error),
}

impl UninstallError {
    /// The stable code of the error.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            UninstallError::NotOwned { .. } => "uninstall_not_owned",
            UninstallError::Sqlite(_) => "storage",
        }
    }
}

/// Refuses a collection or a file field whose collection is not one of `package`: a clean-up deletes by the address of a
/// collection, so a wrong one would delete rows of another package or of the core.
fn check_owned(
    package: &PackageName,
    collections: &[CollectionName],
    file_fields: &[(CollectionName, String)],
) -> Result<(), UninstallError> {
    let given = collections.iter().chain(file_fields.iter().map(|(collection, _)| collection));
    for collection in given {
        if collection.package() != Some(package) {
            return Err(UninstallError::NotOwned { package: package.to_string(), what: format!("the collection {collection}") });
        }
    }
    Ok(())
}

/// The core tables that hold rows by the name of the package: the table, the count and the delete. `_packages` has its
/// own delete, [`crate::packages::remove_on`].
const BY_PACKAGE: [(&str, &str, &str); 6] = [
    ("_package_builds", "SELECT count(*) FROM _package_builds WHERE package = ?1", "DELETE FROM _package_builds WHERE package = ?1"),
    ("_kv", "SELECT count(*) FROM _kv WHERE package = ?1", "DELETE FROM _kv WHERE package = ?1"),
    ("_kv_limits", "SELECT count(*) FROM _kv_limits WHERE package = ?1", "DELETE FROM _kv_limits WHERE package = ?1"),
    ("_cron", "SELECT count(*) FROM _cron WHERE package = ?1", "DELETE FROM _cron WHERE package = ?1"),
    ("_route_codes", "SELECT count(*) FROM _route_codes WHERE package = ?1", "DELETE FROM _route_codes WHERE package = ?1"),
    ("_jobs", "SELECT count(*) FROM _jobs WHERE package = ?1", "DELETE FROM _jobs WHERE package = ?1"),
];

/// The range of the names that start with `prefix`, which ends with `_`: from the prefix up to, and not with, the prefix
/// with `` ` `` (the character after `_`) in place of its last `_`.
fn prefix_range(prefix: &str) -> (String, String) {
    let stem = prefix.strip_suffix('_').unwrap_or(prefix);
    (prefix.to_string(), format!("{stem}`"))
}

/// The range of the texts that start with `stem` and then `separator`: from that text up to, and not with, `stem` and
/// then `next`, the character after `separator`. A text in it starts with `stem` and `separator`, as no character is
/// between the two.
fn separated_range(stem: &str, separator: char, next: char) -> (String, String) {
    (format!("{stem}{separator}"), format!("{stem}{next}"))
}

/// True when the database has the table `_settings`: the auth tables make it, and a database without them has none.
fn has_settings(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_settings')", [], |row| row.get(0))
}

/// The range of the secrets and of the stored settings of the package: `pkg.<name>.` up to `pkg.<name>/`.
/// `pkg.<name>s.x` is not in it.
fn secret_range(package: &PackageName) -> (String, String) {
    separated_range(&format!("pkg.{package}"), '.', '/')
}

/// The range of the collection addresses of the package: `<name>/` up to `<name>0`. It holds each address of the package,
/// also of a collection that an earlier version dropped. `<name>x/notes` is not in it, and no core address (it has no
/// `/`) is.
fn address_range(package: &PackageName) -> (String, String) {
    separated_range(package.as_str(), '/', '0')
}

/// The (type, name, tbl_name) of each `sqlite_schema` object that `package` owns: one static range query with bound
/// values over the names `<package>_…` and `_<package>_…`, then the filter of [`table_owner`] (spec 8.1).
///
/// # Errors
/// The error of SQLite.
pub fn owned_names_on(conn: &Connection, package: &PackageName) -> rusqlite::Result<Vec<(String, String, String)>> {
    let (public_low, public_high) = prefix_range(&format!("{package}_"));
    let (private_low, private_high) = prefix_range(&format!("_{package}_"));
    let mut statement = conn.prepare(
        "SELECT type, name, tbl_name FROM sqlite_schema \
         WHERE (lower(name) >= ?1 AND lower(name) < ?2) OR (lower(name) >= ?3 AND lower(name) < ?4) ORDER BY name",
    )?;
    let found: Vec<(String, String, String)> = statement
        .query_map(params![public_low, public_high, private_low, private_high], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let own = BTreeSet::from([package.clone()]);
    Ok(found.into_iter().filter(|(_, name, _)| table_owner(name, &own) == Some(package)).collect())
}

/// What the uninstall of `package` removes (spec 13.4 item 2): [`owned_names_on`], the row counts and the core rows.
/// `collections` come from the stored schema; the count of `audit` is of the audit rows in the address range of the
/// package, so also of a collection that an earlier version dropped. The core tables of the auth schema (`_secrets`)
/// and the core collection `audit` must exist: a real server has them, as its core migrations run before any operation.
///
/// # Errors
/// `NotOwned` for a collection that is not one of `package`; the error of SQLite.
pub fn owned_on(conn: &Connection, package: &PackageName, collections: &[CollectionName]) -> Result<Owned, UninstallError> {
    check_owned(package, collections, &[])?;
    let mut owned =
        Owned { package: package.to_string(), tables: Vec::new(), indexes: Vec::new(), triggers: Vec::new(), core_rows: BTreeMap::new() };
    for (kind, name, _) in owned_names_on(conn, package)? {
        match kind.as_str() {
            "table" => {
                let rows = count_rows_on(conn, package, &name)?;
                owned.tables.push(OwnedTable { name, rows });
            }
            "index" => owned.indexes.push(name),
            "trigger" => owned.triggers.push(name),
            _ => {}
        }
    }
    let by = package.as_str();
    for (table, count, _) in BY_PACKAGE {
        owned.core_rows.insert(table.to_string(), counted(conn, count, params![by])?);
    }
    owned.core_rows.insert("_packages".into(), counted(conn, "SELECT count(*) FROM _packages WHERE name = ?1", params![by])?);
    let (low, high) = secret_range(package);
    owned
        .core_rows
        .insert("_secrets".into(), counted(conn, "SELECT count(*) FROM _secrets WHERE key >= ?1 AND key < ?2", params![low, high])?);
    if has_settings(conn)? {
        let rows = counted(conn, "SELECT count(*) FROM _settings WHERE key >= ?1 AND key < ?2", params![low, high])?;
        owned.core_rows.insert("_settings".into(), rows);
    }
    // A seeded row of this package, and a row of another package in a collection of this one: each row is counted once.
    let mut seeded = counted(conn, "SELECT count(*) FROM _seeded WHERE package = ?1", params![by])?;
    let (mut tombstones, mut refs, mut departures, mut horizons) = (0, 0, 0, 0);
    for collection in collections {
        let address = collection.to_string();
        seeded += counted(conn, "SELECT count(*) FROM _seeded WHERE collection = ?1 AND package <> ?2", params![address, by])?;
        tombstones += counted(conn, "SELECT count(*) FROM _tombstones WHERE collection = ?1", params![address])?;
        refs += counted(conn, "SELECT count(*) FROM _file_refs WHERE collection = ?1", params![address])?;
        departures += counted(conn, "SELECT count(*) FROM _departures WHERE collection = ?1", params![address])?;
        horizons += counted(conn, "SELECT count(*) FROM _horizons WHERE collection = ?1", params![address])?;
    }
    owned.core_rows.insert("_seeded".into(), seeded);
    owned.core_rows.insert("_tombstones".into(), tombstones);
    owned.core_rows.insert("_file_refs".into(), refs);
    owned.core_rows.insert("_departures".into(), departures);
    owned.core_rows.insert("_horizons".into(), horizons);
    let (low, high) = address_range(package);
    let audit = counted(conn, AUDIT_COUNT, params![low, high, by])?;
    owned.core_rows.insert(crate::audit::AUDIT_COLLECTION.into(), audit);
    Ok(owned)
}

/// The (file id, hash) of each file that a file field of `file_fields` references, in the order of the ids. A file of a
/// replace that no commit settled (`!<field>:<file>`) counts as the field's.
///
/// # Errors
/// The error of SQLite.
pub fn file_blobs_on(conn: &Connection, file_fields: &[(CollectionName, String)]) -> rusqlite::Result<Vec<(String, String)>> {
    let mut statement = conn.prepare(
        "SELECT r.file, f.hash FROM _file_refs r JOIN _files f ON f.id = r.file \
         WHERE r.collection = ?1 AND (r.field = ?2 OR r.field = '!' || ?2 || ':' || r.file) ORDER BY r.file",
    )?;
    let mut blobs = Vec::new();
    for (collection, field) in file_fields {
        let found = statement.query_map(params![collection.to_string(), field], |row| Ok((row.get(0)?, row.get(1)?)))?;
        for blob in found {
            blobs.push(blob?);
        }
    }
    Ok(blobs)
}

/// The core-row part of ruling 13 (no DDL: the downs drop the objects), on a connection inside the migration
/// transaction and in the system scope: the rows of `package` in the core tables go, each file that a field of
/// `file_fields` holds is forgotten (its hash goes to the trash), and so is each other file that a collection of the
/// package still references. The `_migrations` rows go with the downs. A secret goes by its key range, so the key of
/// another package whose name starts with this name stays. The departures and the horizons of the package's collections
/// go (plan dav-1b, ruling 20), and each live watch of the package on another collection ends; the writer reads its
/// watch set again after the closure that runs this. The audit rows of the package go by its address range, also those
/// of a collection that an earlier version dropped, with no capture (the audit plan, Task 8). Last, when the package has
/// a collection or the delete removed an audit row, the sequence number moves up by 1 and the horizon and each horizon
/// of `_horizons` rise to it (`raise_unstamped`), so a cursor from before the uninstall gets a full read; the caller
/// holds the transaction, so the raise commits with the deletes or not at all. A package with no collection and no audit
/// row had no row that a client holds, so it does not raise.
///
/// Precondition: the auth tables exist (`_secrets` comes from the auth schema, not from the data open), and so does the
/// core collection `audit`; a real server has them, as its core migrations run before any operation. Without them the
/// call fails with the error of SQLite.
///
/// # Errors
/// `NotOwned` for a collection or a file field of another package or of the core, before any write; the error of SQLite.
pub fn uninstall_on(
    conn: &Connection,
    package: &PackageName,
    collections: &[CollectionName],
    file_fields: &[(CollectionName, String)],
    now_ms: i64,
) -> Result<UninstallReport, UninstallError> {
    check_owned(package, collections, file_fields)?;
    let mut report = UninstallReport::default();
    // The files first: their references are rows that the forget reads. A file id has one reference (`file` is the key),
    // so the set of ids is the set of references.
    let mut files: BTreeSet<String> = file_blobs_on(conn, file_fields)?.into_iter().map(|(file, _)| file).collect();
    for collection in collections {
        let mut statement = conn.prepare("SELECT file FROM _file_refs WHERE collection = ?1 ORDER BY file")?;
        let rest = statement.query_map(params![collection.to_string()], |row| row.get::<_, String>(0))?;
        for file in rest {
            files.insert(file?);
        }
    }
    let refs = u64::try_from(files.len()).unwrap_or(u64::MAX);
    for file in files {
        if crate::files::forget(conn, &file, now_ms)? {
            report.files_freed += 1;
        }
    }
    report.deleted.insert("_file_refs".into(), refs);
    report.deleted.insert("_files".into(), report.files_freed);

    let by = package.as_str();
    // An operation runs this with foreign keys off, so no cascade removes the values of the `after` rows: they go here,
    // before their rows of `_jobs`, which name them.
    conn.execute("DELETE FROM _jobs_after_values WHERE job IN (SELECT id FROM _jobs WHERE package = ?1)", params![by])?;
    for (table, _, delete) in BY_PACKAGE {
        report.deleted.insert(table.to_string(), deleted(conn, delete, params![by])?);
    }
    report.deleted.insert("_packages".into(), u64::from(crate::packages::remove_on(conn, by)?));
    let (low, high) = secret_range(package);
    report.deleted.insert("_secrets".into(), deleted(conn, "DELETE FROM _secrets WHERE key >= ?1 AND key < ?2", params![low, high])?);
    // The stored values of the settings of the package have the same key range as its secrets.
    if has_settings(conn)? {
        report.deleted.insert("_settings".into(), deleted(conn, "DELETE FROM _settings WHERE key >= ?1 AND key < ?2", params![low, high])?);
    }
    let mut seeded = deleted(conn, "DELETE FROM _seeded WHERE package = ?1", params![by])?;
    let (mut tombstones, mut departures, mut horizons) = (0, 0, 0);
    for collection in collections {
        let address = collection.to_string();
        seeded += deleted(conn, "DELETE FROM _seeded WHERE collection = ?1", params![address])?;
        tombstones += deleted(conn, "DELETE FROM _tombstones WHERE collection = ?1", params![address])?;
        departures += deleted(conn, "DELETE FROM _departures WHERE collection = ?1", params![address])?;
        horizons += deleted(conn, "DELETE FROM _horizons WHERE collection = ?1", params![address])?;
    }
    // The audit rows of the package (plan Task 8) go by its address range, so the rows of a collection that an earlier
    // version dropped go too: a reinstall with that collection would show them under its new read rule. The events of the
    // package (`package`) go too, also those of no collection. Only this fixed
    // delete runs while the pass lives, and `deleted` does not cache its statement. Capture is off here: the raise below
    // makes each client read again.
    let audit = {
        let (low, high) = address_range(package);
        audit_deleted(conn, AUDIT_DELETE, params![low, high, by])?
    };
    // A live watch of the package on a collection of another package or of the core ends and keeps its horizon, as a
    // watch that the package leaves out (plan dav-1b, ruling 16): no removed package keeps a retention floor, and the
    // watch can be taken again. The row is not deleted, so it is not in the report.
    conn.execute("UPDATE _horizons SET live = 0 WHERE package = ?1 AND live = 1", params![by])?;
    report.deleted.insert("_seeded".into(), seeded);
    report.deleted.insert("_tombstones".into(), tombstones);
    report.deleted.insert("_departures".into(), departures);
    report.deleted.insert("_horizons".into(), horizons);
    report.deleted.insert(crate::audit::AUDIT_COLLECTION.into(), audit);
    // The change capture is off in the migration transaction, so the deletes above (of `_` tables and of `audit`) make
    // no change frame, and they drop the tombstones of the package: the closure path would not raise. A cursor from
    // before the uninstall must get a full read (a reinstall reads the same collections), so the number and the horizon
    // move here, in the migration transaction. An audit row of a collection that an earlier version dropped is a row
    // that a client can hold, so its delete raises too. A package with no collection and no such row had no row that a
    // client holds: its uninstall does not raise, so it does not close the sync connections (a raise closes each of
    // them).
    if !collections.is_empty() || audit > 0 {
        crate::database::raise_unstamped(conn)?;
    }
    Ok(report)
}

/// The rows of the table `table` by `dbstat` (ruling 14, fact B10): the cells of its leaf pages. The text is static and
/// the name is bound. A virtual table has no pages of its own, so its count is 0.
///
/// # Errors
/// `NotOwned` for a table that `package` does not own (the name is never counted for another package); the error of
/// SQLite.
pub fn count_rows_on(conn: &Connection, package: &PackageName, table: &str) -> Result<u64, UninstallError> {
    let own = BTreeSet::from([package.clone()]);
    if table_owner(table, &own) != Some(package) {
        return Err(UninstallError::NotOwned { package: package.to_string(), what: format!("the table {table:?}") });
    }
    Ok(counted(conn, "SELECT coalesce(sum(ncell), 0) FROM dbstat WHERE name = ?1 AND pagetype = 'leaf'", params![table])?)
}

/// The audit rows of a package: the rows of its address range (`?1` to `?2`), and its events (`package = ?3`), also an
/// event of no collection (ruling R3). No index has `package` first, so the `package` part reads the whole table: an
/// uninstall is rare, and the owner accepted the scan (Task 2 ruling 3). Each row is counted once.
const AUDIT_COUNT: &str = "SELECT count(*) FROM audit WHERE (collection >= ?1 AND collection < ?2) OR package = ?3";

/// The delete of the rows of [`AUDIT_COUNT`]. The scan of `package` has no index; an uninstall is rare, so it is
/// accepted.
const AUDIT_DELETE: &str = "DELETE FROM audit WHERE (collection >= ?1 AND collection < ?2) OR package = ?3";

fn counted(conn: &Connection, sql: &'static str, bound: impl rusqlite::Params) -> rusqlite::Result<u64> {
    let count: i64 = conn.query_row(sql, bound, |row| row.get(0))?;
    Ok(u64::try_from(count).unwrap_or(0))
}

fn deleted(conn: &Connection, sql: &'static str, bound: impl rusqlite::Params) -> rusqlite::Result<u64> {
    Ok(u64::try_from(conn.execute(sql, bound)?).unwrap_or(0))
}

/// Deletes the audit rows of `collection`, in the caller's transaction, and gives their count (plan Task 8b, ruling 15).
/// A package migration that drops or renames the table of a collection calls it: a later version that adds a
/// collection with the same name would show the old rows under its new read rule. The caller raises when the count is
/// not 0 (a client can hold the rows, and the delete makes no change frame).
///
/// Precondition: the core collection `audit` exists.
///
/// # Errors
/// The error of SQLite.
pub fn delete_audit_rows_on(conn: &Connection, collection: &CollectionName) -> rusqlite::Result<u64> {
    audit_deleted(conn, "DELETE FROM audit WHERE collection = ?1", params![collection.to_string()])
}

/// Runs the fixed delete `sql` of audit rows under an [`crate::audit::AuditPass`] that lives for this one statement.
/// `deleted` does not cache the statement, so no other code finds it prepared with the pass.
fn audit_deleted(conn: &Connection, sql: &'static str, bound: impl rusqlite::Params) -> rusqlite::Result<u64> {
    let _pass = crate::audit::AuditPass::enter();
    deleted(conn, sql, bound)
}
