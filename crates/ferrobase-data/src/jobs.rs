//! The jobs table and the enqueue (docs/specs/2026-12-06-js-runtime-3-design.md, sections 10.4, 11.1 and 11.2).
//!
//! Jobs are rows of `_jobs` in the main database, so that an enqueue is part of the transaction of its write. The name
//! starts with `_`, so the change capture ignores the table: an enqueue is counted in `Batch::jobs_added`, and
//! `commits` makes it a change of its transaction (plan 2, E10). The statements are constants with bound values.
use rusqlite::{Connection, OptionalExtension, params};

use crate::database::{Batch, Feed};
use crate::session::{DbError, Origin};

/// The most bytes of the payload of a job: 256 KiB.
pub const MAX_JOB_PAYLOAD: usize = 256 * 1024;

/// The table of spec 11.1, copied exactly.
pub(crate) const JOBS_DDL: &str = "CREATE TABLE IF NOT EXISTS _jobs (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    payload TEXT NOT NULL,
    key TEXT,
    state TEXT NOT NULL CHECK (state IN ('waiting', 'running', 'failed')),
    attempts INTEGER NOT NULL,
    run_at INTEGER NOT NULL,
    origin TEXT,
    error TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS _jobs_due ON _jobs (state, run_at);
CREATE UNIQUE INDEX IF NOT EXISTS _jobs_key ON _jobs (name, key) WHERE key IS NOT NULL AND state = 'waiting';";

/// A job to enqueue. `payload` is JSON text.
#[derive(Debug, Clone, PartialEq)]
pub struct NewJob {
    /// The name of a defined job.
    pub name: String,
    /// The payload as JSON text, at most [`MAX_JOB_PAYLOAD`] bytes.
    pub payload: String,
    /// The dedupe key: one waiting job for each name and key.
    pub key: Option<String>,
    /// The wait before the first run, in milliseconds.
    pub delay_ms: i64,
}

/// What an enqueue did: the id of the job, and whether it added a row (`false`: a waiting job with the same name and
/// key was there, and this is its id).
pub(crate) struct Enqueued {
    pub(crate) id: String,
    pub(crate) added: bool,
}

fn storage(error: &rusqlite::Error) -> DbError {
    DbError { code: "storage", message: format!("the job could not be stored: {error}"), field: None, reason: None }
}

/// Inserts the job `job` with the id `id` on `conn` (in the transaction that is open there), with `run_at` = `now_ms` +
/// the delay. With a key, a waiting job of the same name and key is kept, and its id is the answer (spec 11.2).
///
/// # Errors
///
/// `invalid_row` for a payload above [`MAX_JOB_PAYLOAD`] bytes; `storage` for a failure of SQLite.
pub(crate) fn enqueue_on(conn: &Connection, job: &NewJob, origin: &Origin, now_ms: i64, id: &str) -> Result<Enqueued, DbError> {
    if job.payload.len() > MAX_JOB_PAYLOAD {
        return Err(DbError {
            code: "invalid_row",
            message: format!("the payload of a job must be JSON of at most {MAX_JOB_PAYLOAD} bytes"),
            field: None,
            reason: None,
        });
    }
    let run_at = now_ms.saturating_add(job.delay_ms);
    let added = conn
        .execute(
            "INSERT OR IGNORE INTO _jobs (id, name, payload, key, state, attempts, run_at, origin, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, 'waiting', 0, ?5, ?6, ?7, ?7)",
            params![id, job.name, job.payload, job.key, run_at, origin.request_id, now_ms],
        )
        .map_err(|error| storage(&error))?;
    if added > 0 {
        return Ok(Enqueued { id: id.to_string(), added: true });
    }
    let waiting: Option<String> = conn
        .query_row("SELECT id FROM _jobs WHERE name = ?1 AND key = ?2 AND state = 'waiting'", params![job.name, job.key], |row| row.get(0))
        .optional()
        .map_err(|error| storage(&error))?;
    match waiting {
        Some(id) => Ok(Enqueued { id, added: false }),
        None => Err(DbError {
            code: "storage",
            message: "the job was not stored, and no waiting job has its key".into(),
            field: None,
            reason: None,
        }),
    }
}

/// True when the transaction commits: it has a net change of its records, or it added a job (spec 10.4; plan 2, E10).
pub(crate) fn commits(feed: &Feed<'_>, batch: &Batch) -> bool {
    crate::capture::has_net_change(feed) || batch.jobs_added > 0
}

/// The id of a new job: a ULID from the time and 10 random bytes.
pub(crate) fn new_job_id(now_ms: i64) -> String {
    let mut random = [0_u8; 10];
    // With no random source the id is still unique in the process: the time and a count.
    if getrandom::fill(&mut random).is_err() {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed).to_be_bytes();
        random[2..].copy_from_slice(&next);
    }
    crate::names::new_ulid(u64::try_from(now_ms).unwrap_or(0), random)
}
