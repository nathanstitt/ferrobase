//! The done-marks of the build hooks (`hooks.build`, G67): for each package, the build id at which its hook last ran to
//! its end. The mark commits in the transaction of the hook, so the mark and the work are one. Raw SQL of server code
//! refuses each `_` table, so only the writer's `TxRequest::BuildDone` writes it. Each statement here is a static text
//! with bound values.
use rusqlite::{Connection, OptionalExtension, params};

/// The DDL of `_package_builds`, run by `Database::open` as `PACKAGES_DDL` is.
pub(crate) const PACKAGE_BUILDS_DDL: &str = "CREATE TABLE IF NOT EXISTS _package_builds (
    package TEXT PRIMARY KEY NOT NULL,
    build_id TEXT NOT NULL,
    done_at INTEGER NOT NULL
) STRICT;";

/// The build id of the mark of `package`; `None` when its hook has not run to its end.
pub(crate) fn done_on(conn: &Connection, package: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT build_id FROM _package_builds WHERE package = ?1", params![package], |row| row.get(0)).optional()
}

/// Sets the mark of `package`: its hook ran to its end at `build_id`.
pub(crate) fn mark_on(conn: &Connection, package: &str, build_id: &str, now_ms: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO _package_builds (package, build_id, done_at) VALUES (?1, ?2, ?3)
         ON CONFLICT (package) DO UPDATE SET build_id = excluded.build_id, done_at = excluded.done_at",
        params![package, build_id, now_ms],
    )?;
    Ok(())
}
