//! The schedule table of the cron of server code (docs/plans/2026-12-12-js-runtime-3b.md, ruling 22).
//!
//! The rows are in the table `_cron` of the main database. The name starts with `_`, so the change capture ignores the
//! table, raw SQL of server code cannot read or write it, and no client collection names it. Each row is one schedule
//! of one package and holds the time of its next run (`next_at`). A fire is one small write transaction that enqueues
//! the job and moves `next_at`, so a run is never enqueued twice for one due time. The statements are constants with
//! bound values.
use std::sync::atomic::AtomicU64;

use rusqlite::{Connection, OptionalExtension, params};

use crate::jobs::NewJob;
use crate::seed::SeedSource;
use crate::session::{DbError, Origin};

/// The table of ruling 22.
pub(crate) const CRON_DDL: &str = "CREATE TABLE IF NOT EXISTS _cron (
    package TEXT NOT NULL,
    name TEXT NOT NULL,
    spec TEXT NOT NULL,
    job TEXT NOT NULL,
    payload TEXT NOT NULL,
    next_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (package, name)
) STRICT;";

/// One schedule as the table holds it.
#[derive(Debug, Clone, PartialEq)]
pub struct CronRow {
    /// The package of the schedule.
    pub package: String,
    /// The name of the schedule.
    pub name: String,
    /// The five-field text of the schedule.
    pub spec: String,
    /// The name of the job that a run enqueues.
    pub job: String,
    /// The payload of that job as JSON text.
    pub payload: String,
    /// The time of the next run, in ms since the epoch (UTC).
    pub next_at: i64,
}

/// A change of the table, run on the writer.
#[derive(Debug, Clone)]
pub(crate) enum CronOp {
    Sync { package: String, schedules: Vec<(CronRow, i64)> },
    // Boxed: the origin is much larger than a sync.
    Fire { package: String, name: String, due: i64, next: i64, origin: Box<Origin> },
    Run { package: String, name: String, at: i64, origin: Box<Origin> },
}

/// The answer of a [`CronOp`].
#[derive(Debug, Clone)]
pub(crate) enum CronAnswer {
    Rows(Vec<CronRow>),
    Fired(bool),
    /// The answer of a `Run`: `None` when the table has no such schedule, else whether it added a job.
    Ran(Option<bool>),
}

pub(crate) fn apply_on(
    conn: &Connection,
    op: &CronOp,
    now_ms: i64,
    seed: Option<&SeedSource>,
    next_job: &AtomicU64,
) -> Result<CronAnswer, DbError> {
    match op {
        CronOp::Sync { package, schedules } => sync_on(conn, package, schedules, now_ms).map(CronAnswer::Rows),
        CronOp::Fire { package, name, due, next, origin } => {
            fire_on(conn, package, name, *due, *next, origin, Stamp { now_ms, seed, next_job }).map(CronAnswer::Fired)
        }
        CronOp::Run { package, name, at, origin } => {
            enqueue_run(conn, package, name, *at, origin, Stamp { now_ms, seed, next_job }).map(CronAnswer::Ran)
        }
    }
}

/// What a fire reads from the writer: the time of its clock, the seed source of a seed run and the fallback count of
/// the job ids of the database.
#[derive(Clone, Copy)]
pub(crate) struct Stamp<'a> {
    pub(crate) now_ms: i64,
    pub(crate) seed: Option<&'a SeedSource>,
    pub(crate) next_job: &'a AtomicU64,
}

fn storage(error: &rusqlite::Error) -> DbError {
    DbError { code: "storage", message: format!("the schedule table could not be used: {error}"), field: None, reason: None }
}

fn row_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<CronRow> {
    Ok(CronRow { package: row.get(0)?, name: row.get(1)?, spec: row.get(2)?, job: row.get(3)?, payload: row.get(4)?, next_at: row.get(5)? })
}

/// The rows of `package`, by name.
pub(crate) fn rows_on(conn: &Connection, package: &str) -> Result<Vec<CronRow>, DbError> {
    let mut statement = conn
        .prepare("SELECT package, name, spec, job, payload, next_at FROM _cron WHERE package = ?1 ORDER BY name")
        .map_err(|error| storage(&error))?;
    statement
        .query_map(params![package], row_of)
        .map_err(|error| storage(&error))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| storage(&error))
}

/// Makes the rows of `package` hold exactly `schedules`: a new name, or a name whose spec, job or payload changed, gets
/// the `next_at` that is paired with it; an unchanged name keeps its row; a name not in `schedules` is deleted.
pub(crate) fn sync_on(conn: &Connection, package: &str, schedules: &[(CronRow, i64)], now_ms: i64) -> Result<Vec<CronRow>, DbError> {
    let held = rows_on(conn, package)?;
    for row in &held {
        if !schedules.iter().any(|(wanted, _)| wanted.name == row.name) {
            conn.execute("DELETE FROM _cron WHERE package = ?1 AND name = ?2", params![package, row.name])
                .map_err(|error| storage(&error))?;
        }
    }
    for (wanted, first) in schedules {
        // A row held as "no next run" (`i64::MAX`) is planned again: an older start may have found none that a later one finds.
        let unchanged = held.iter().any(|row| {
            row.name == wanted.name
                && row.spec == wanted.spec
                && row.job == wanted.job
                && row.payload == wanted.payload
                && row.next_at != i64::MAX
        });
        if unchanged {
            continue;
        }
        conn.execute(
            "INSERT INTO _cron (package, name, spec, job, payload, next_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
             ON CONFLICT (package, name) DO UPDATE SET spec = excluded.spec, job = excluded.job, payload = excluded.payload, \
             next_at = excluded.next_at, updated_at = excluded.updated_at",
            params![package, wanted.name, wanted.spec, wanted.job, wanted.payload, first, now_ms],
        )
        .map_err(|error| storage(&error))?;
    }
    rows_on(conn, package)
}

/// Moves `next_at` of the schedule `name` from `due` to `next` and enqueues its job with the key `cron:<name>:<due>`,
/// only when the row still has `next_at == due`. Gives whether the job was added to the queue.
pub(crate) fn fire_on(
    conn: &Connection,
    package: &str,
    name: &str,
    due: i64,
    next: i64,
    origin: &Origin,
    stamp: Stamp<'_>,
) -> Result<bool, DbError> {
    let now_ms = stamp.now_ms;
    let moved = conn
        .execute(
            "UPDATE _cron SET next_at = ?1, updated_at = ?2 WHERE package = ?3 AND name = ?4 AND next_at = ?5",
            params![next, now_ms, package, name, due],
        )
        .map_err(|error| storage(&error))?;
    if moved == 0 {
        return Ok(false);
    }
    enqueue_run(conn, package, name, due, origin, stamp)?.ok_or_else(|| DbError {
        code: "storage",
        message: "the schedule row is gone after its update".into(),
        field: None,
        reason: None,
    })
}

/// Enqueues the job of the schedule `name` with the key `cron:<name>:<at>`. `None` when the table has no such row;
/// `Some(false)` when a waiting job already has the key.
fn enqueue_run(conn: &Connection, package: &str, name: &str, at: i64, origin: &Origin, stamp: Stamp<'_>) -> Result<Option<bool>, DbError> {
    let Stamp { now_ms, seed, next_job } = stamp;
    let row: Option<(String, String)> = conn
        .query_row("SELECT job, payload FROM _cron WHERE package = ?1 AND name = ?2", params![package, name], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()
        .map_err(|error| storage(&error))?;
    let Some((job, payload)) = row else { return Ok(None) };
    let new = NewJob { package: package.to_string(), name: job, payload, key: Some(format!("cron:{name}:{at}")), delay_ms: 0 };
    let enqueued = crate::jobs::enqueue_on(conn, &new, origin, now_ms, &crate::jobs::new_job_id(now_ms, seed, next_job))?;
    if !enqueued.added {
        // This run has no job of its own: a waiting job already has the key (app code can enqueue `cron:<name>:<at>`
        // itself).
        tracing::warn!(package, schedule = name, due = at, "cron_run_skipped: a waiting job already has the key of this run");
    }
    Ok(Some(enqueued.added))
}
