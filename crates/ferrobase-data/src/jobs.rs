//! The jobs table, the enqueue, and the commands of the runner (docs/specs/2026-12-06-js-runtime-3-design.md, sections
//! 10.4 and 11.1 to 11.5).
//!
//! Jobs are rows of `_jobs` in the main database, so that an enqueue is part of the transaction of its write. The name
//! starts with `_`, so the change capture ignores the table: an enqueue is counted in `Batch::jobs_added`, and
//! `commits` makes it a change of its transaction (plan 2, E10). The statements are constants with bound values.
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::connection::MAX_STORED_VALUE_BYTES;
use crate::database::{Batch, CommitMark, Feed, WriteError, write_storage};
use crate::session::{DbError, Origin};

/// The most bytes of the payload of a job: 256 KiB.
pub const MAX_JOB_PAYLOAD: usize = 256 * 1024;

/// The table of spec 11.1, with the impersonation mark of the write that enqueued the job (`mark_session`,
/// `mark_actor`, `mark_user`: all three or none; ruling 3 of the merge of 3a into 1c). `kind` is `job` for a job and
/// `after` for a run of an `after` hook (ruling 1 of g88): each insert names it, and each runner claims only its own kind.
/// Only a job row has a key, so an after row never takes part in the dedupe of a job key.
pub(crate) const JOBS_DDL: &str = "CREATE TABLE IF NOT EXISTS _jobs (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK (kind IN ('job', 'after')),
    package TEXT NOT NULL,
    name TEXT NOT NULL,
    payload TEXT NOT NULL,
    key TEXT,
    state TEXT NOT NULL CHECK (state IN ('waiting', 'running', 'failed', 'replaced')),
    attempts INTEGER NOT NULL,
    run_at INTEGER NOT NULL,
    origin TEXT,
    error TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    mark_session TEXT,
    mark_actor TEXT,
    mark_user TEXT,
    CHECK ((mark_session IS NULL) = (mark_actor IS NULL) AND (mark_actor IS NULL) = (mark_user IS NULL)),
    CHECK (kind = 'job' OR key IS NULL)
) STRICT;
CREATE INDEX IF NOT EXISTS _jobs_due ON _jobs (kind, state, run_at);
CREATE UNIQUE INDEX IF NOT EXISTS _jobs_key ON _jobs (package, name, key) WHERE key IS NOT NULL AND state = 'waiting';
CREATE TABLE IF NOT EXISTS _jobs_after_values (
    job TEXT NOT NULL REFERENCES _jobs (id) ON DELETE CASCADE,
    part TEXT NOT NULL CHECK (part IN ('record', 'old', 'texts')),
    piece INTEGER NOT NULL,
    text TEXT NOT NULL,
    PRIMARY KEY (job, part, piece)
) STRICT;";

/// The most bytes of the text of one row of `_jobs_after_values`: the store limit of one row, less the room for the other
/// columns of the row.
const AFTER_PIECE_BYTES: usize = MAX_STORED_VALUE_BYTES - 1024;

/// A job to enqueue. `payload` is JSON text.
#[derive(Debug, Clone, PartialEq)]
pub struct NewJob {
    /// The package of the job (spec 10.2): the package of the module that enqueues it.
    pub package: String,
    /// The name of a defined job.
    pub name: String,
    /// The payload as JSON text, at most [`MAX_JOB_PAYLOAD`] bytes.
    pub payload: String,
    /// The dedupe key: one waiting job for each package, name and key.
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
    let mark = origin.mark.as_ref();
    let added = conn
        .execute(
            "INSERT OR IGNORE INTO _jobs (id, kind, package, name, payload, key, state, attempts, run_at, origin, created_at, \
             updated_at, mark_session, mark_actor, mark_user) VALUES (?1, 'job', ?2, ?3, ?4, ?5, 'waiting', 0, ?6, ?7, ?8, ?8, ?9, ?10, ?11)",
            params![
                id,
                job.package,
                job.name,
                job.payload,
                job.key,
                run_at,
                origin.request_id,
                now_ms,
                mark.map(|mark| mark.session.as_str()),
                mark.map(|mark| mark.actor.as_str()),
                mark.map(|mark| mark.user.as_str()),
            ],
        )
        .map_err(|error| storage(&error))?;
    if added > 0 {
        return Ok(Enqueued { id: id.to_string(), added: true });
    }
    let waiting: Option<String> = conn
        .query_row(
            "SELECT id FROM _jobs WHERE kind = 'job' AND package = ?1 AND name = ?2 AND key = ?3 AND state = 'waiting'",
            params![job.package, job.name, job.key],
            |row| row.get(0),
        )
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

/// The id of the job with the name and the key of `job` that waits or runs. The index of `_jobs` dedupes `waiting` rows
/// only (`Database::enqueue_job_if_idle`).
pub(crate) fn active_on(conn: &Connection, package: &str, name: &str, key: Option<&str>) -> Result<Option<String>, DbError> {
    conn.query_row(
        "SELECT id FROM _jobs WHERE package = ?1 AND name = ?2 AND key = ?3 AND state IN ('waiting', 'running') LIMIT 1",
        params![package, name, key],
        |row| row.get(0),
    )
    .optional()
    .map_err(|error| storage(&error))
}

/// The row of one run of an `after` hook before its insert (ruling 1 of g88): the package of the hook, the reference
/// text of the hook (`<collection>:<operation>:<ordinal>`), the context of the run without its row values as JSON text,
/// and `record`, `old` (an update only) and the `texts` of their `json` values (`hook_input::row_texts`) as JSON texts.
/// The values are not in the row of `_jobs`: each has its own rows of `_jobs_after_values`, so that a write is not
/// refused because its two values together are above the store limit. They are not held to [`MAX_JOB_PAYLOAD`]: the row
/// limits of the collection bound them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AfterRow<'a> {
    pub(crate) package: &'a str,
    pub(crate) name: &'a str,
    pub(crate) payload: &'a str,
    pub(crate) record: &'a str,
    pub(crate) old: Option<&'a str>,
    pub(crate) texts: Option<&'a str>,
}

/// The insert of an `after` row, a constant: no key, `waiting`, no attempt, due at once.
const INSERT_AFTER: &str = "INSERT INTO _jobs (id, kind, package, name, payload, key, state, attempts, run_at, origin, created_at, \
     updated_at, mark_session, mark_actor, mark_user) VALUES (?1, 'after', ?2, ?3, ?4, NULL, 'waiting', 0, ?5, ?6, ?5, ?5, ?7, ?8, ?9)";

const INSERT_AFTER_VALUE: &str = "INSERT INTO _jobs_after_values (job, part, piece, text) VALUES (?1, ?2, ?3, ?4)";

/// `text` in pieces of at most `bytes` bytes (at least 4, the longest character), each cut at a character boundary.
/// The JSON text of a value can be longer than the value: an escape takes up to 6 bytes for one.
fn pieces(text: &str, bytes: usize) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let mut end = rest.len().min(bytes);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (piece, after) = rest.split_at(end);
        rest = after;
        Some(piece)
    })
}

/// Inserts the `after` row `row` with the id `id` on `conn` (in the transaction of its commit), due at the commit time
/// `now_ms`, and the rows of its values. `_jobs.origin` holds the request id of `origin`, and the mark columns hold its
/// mark. The delete of the row of `_jobs` deletes the rows of its values.
///
/// # Errors
///
/// A failure of SQLite.
pub(crate) fn insert_after_on(conn: &Connection, row: &AfterRow<'_>, origin: &Origin, now_ms: i64, id: &str) -> rusqlite::Result<()> {
    let mark = origin.mark.as_ref();
    conn.execute(
        INSERT_AFTER,
        params![
            id,
            row.package,
            row.name,
            row.payload,
            now_ms,
            origin.request_id,
            mark.map(|mark| mark.session.as_str()),
            mark.map(|mark| mark.actor.as_str()),
            mark.map(|mark| mark.user.as_str()),
        ],
    )?;
    // A raw write to a core table, with no validated save: each value is derived from a row that the commit validated.
    let mut insert = conn.prepare_cached(INSERT_AFTER_VALUE)?;
    for (part, text) in [("record", Some(row.record)), ("old", row.old), ("texts", row.texts)] {
        for (piece, text) in (0_i64..).zip(pieces(text.unwrap_or_default(), AFTER_PIECE_BYTES)) {
            insert.execute(params![id, part, piece, text])?;
        }
    }
    Ok(())
}

/// The read of the values of the `after` row `?1`, in the order of their pieces.
const AFTER_VALUES: &str = "SELECT part, piece, text FROM _jobs_after_values WHERE job = ?1 ORDER BY part, piece";

/// The context of the claimed `after` row `id`: its stored `payload` (a JSON object) with the fields `record`, `old` and
/// `texts` from the rows of its values. A value with no row adds no field, and the runner then refuses the run. So it does when
/// the piece numbers of a value are not 0, 1, 2, ...: a piece is lost, and no value is added.
fn after_payload(conn: &Connection, id: &str, mut payload: String) -> rusqlite::Result<String> {
    let mut statement = conn.prepare_cached(AFTER_VALUES)?;
    let mut rows = statement.query([id])?;
    if payload.pop() != Some('}') {
        // Not an object: the runner refuses the text as it is.
        return Ok(payload);
    }
    let context = payload.len();
    let (mut last, mut next) = (String::new(), 0_i64);
    while let Some(row) = rows.next()? {
        let part: String = row.get(0)?;
        if part != last {
            // The table allows no other part.
            payload.push_str(match part.as_str() {
                "old" => ",\"old\":",
                "record" => ",\"record\":",
                _ => ",\"texts\":",
            });
            (last, next) = (part, 0);
        }
        if row.get::<_, i64>(1)? != next {
            payload.truncate(context);
            break;
        }
        next += 1;
        payload.push_str(row.get_ref(2)?.as_str()?);
    }
    payload.push('}');
    Ok(payload)
}

/// The most bytes of the stored error of a job: 8 KiB (spec 11.1).
pub const MAX_JOB_ERROR: usize = 8 * 1024;

/// The payload of a `failed` `after` row (G144). Its context and its values hold the rows of the change, which can be
/// records that are deleted since (a user delete removes the address of the user), and nothing runs a `failed` row
/// again. The runner refuses this text as a context.
pub(crate) const REDACTED_AFTER_PAYLOAD: &str = "{\"redacted\":true}";

/// Removes the context and the values of the row `id` when it is a `failed` `after` row. It runs in the transaction that
/// fails the row.
fn redact_after(conn: &Connection, id: &str) -> rusqlite::Result<()> {
    // A raw write to a core table, with no validated save: it replaces the stored copy with a constant.
    let failed = conn.execute(
        "UPDATE _jobs SET payload = ?2 WHERE id = ?1 AND kind = 'after' AND state = 'failed'",
        params![id, REDACTED_AFTER_PAYLOAD],
    )?;
    if failed > 0 {
        conn.execute("DELETE FROM _jobs_after_values WHERE job = ?1", [id])?;
    }
    Ok(())
}

/// Does [`redact_after`] for each `failed` `after` row, in one transaction: at the start, for the rows that an older
/// version failed. Returns the count of the rows that still had their context.
pub(crate) fn redact_failed_after(conn: &Connection) -> rusqlite::Result<usize> {
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM _jobs_after_values WHERE job IN (SELECT id FROM _jobs WHERE kind = 'after' AND state = 'failed')", [])?;
    let redacted =
        tx.execute("UPDATE _jobs SET payload = ?1 WHERE kind = 'after' AND state = 'failed' AND payload <> ?1", [REDACTED_AFTER_PAYLOAD])?;
    tx.commit()?;
    Ok(redacted)
}

/// The kind of a row of `_jobs` (ruling 1 of g88): a job, or a run of an `after` hook. Each runner claims, recovers and
/// waits for only its own kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobKind {
    /// A job of `jobs.enqueue` or of a cron schedule.
    Job,
    /// A run of an `after` hook that a commit queued.
    After,
}

impl JobKind {
    /// The text of the kind in the `kind` column.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            JobKind::Job => "job",
            JobKind::After => "after",
        }
    }

    /// The kind of the text `text`; `None` for an unknown text (fail closed).
    #[must_use]
    pub fn from_text(text: &str) -> Option<JobKind> {
        match text {
            "job" => Some(JobKind::Job),
            "after" => Some(JobKind::After),
            _ => None,
        }
    }
}

/// A job that the runner claimed: it is `running`, and `attempts` counts this run (1 for the first run).
#[derive(Debug, Clone, PartialEq)]
pub struct ClaimedJob {
    /// The id of the job.
    pub id: String,
    /// The kind of the row: always the kind of the claim.
    pub kind: JobKind,
    /// The package of the job.
    pub package: String,
    /// The name of the job.
    pub name: String,
    /// The key of the enqueue, when it had one.
    pub key: Option<String>,
    /// The payload as JSON text.
    pub payload: String,
    /// The runs that started, this one included.
    pub attempts: u32,
    /// The request id of the enqueue.
    pub origin: Option<String>,
    /// The impersonation mark of the write that enqueued the job (`Origin::mark`): each write of its runs carries it.
    /// `None` for a job that no impersonation write enqueued.
    pub mark: Option<CommitMark>,
    /// The time of the enqueue in ms (`_jobs.created_at`): for an `after` row, the time of its commit. The ids that an
    /// `after` run makes take their time part from it (an `after` id is no ULID), so each attempt makes the same ids.
    pub created_at_ms: i64,
}

/// How a run of a job ends (spec 11.4).
#[derive(Debug, Clone, PartialEq)]
pub enum JobEnd {
    /// Delete the row.
    Done,
    /// Back to `waiting` at `run_at_ms`, with the error of the run.
    Retry {
        /// The time of the next run, in ms.
        run_at_ms: i64,
        /// The error of the run; at most [`MAX_JOB_ERROR`] bytes are stored.
        error: String,
    },
    /// Set to `failed`, with the error of the run.
    Failed {
        /// The error of the run; at most [`MAX_JOB_ERROR`] bytes are stored.
        error: String,
    },
    /// Back to `waiting` at `run_at_ms`, and the run is not counted as an attempt: the run met the read-only mode of the
    /// app (plan 9-1, ruling 14), which is no fault of the job.
    Again {
        /// The time of the next run, in ms.
        run_at_ms: i64,
        /// Why the run did not count; at most [`MAX_JOB_ERROR`] bytes are stored.
        error: String,
    },
}

/// A command of the job runner on the writer (`WriterCommand::Jobs`).
#[derive(Debug)]
pub(crate) enum JobCommand {
    /// The claim of the next due row of the kind whose full name is not in `full`, a JSON array of `package NUL name`
    /// texts.
    Claim { kind: JobKind, full: String },
    /// The end of the run of the job `id`.
    End { id: String, end: JobEnd },
    /// The recovery after a stop: each `running` row, with true when its attempts are at its limit.
    Recover(Vec<(String, bool)>),
}

/// The answer of a [`JobCommand`].
#[derive(Debug)]
pub(crate) enum JobAnswer {
    /// Boxed: a claimed row is much larger than the other answers.
    Claimed(Option<Box<ClaimedJob>>),
    /// The end is stored; the id of the waiting twin when the row ended `replaced`.
    Ended(Option<String>),
    Recovered(usize),
}

/// The claim of spec 11.3 for the job runner, a constant: the due waiting job with the lowest `run_at`, then id, whose
/// full name is not in the JSON array `?2`.
const CLAIM_JOB: &str = "UPDATE _jobs SET state = 'running', attempts = attempts + 1, updated_at = ?1 \
     WHERE id = (SELECT id FROM _jobs WHERE kind = 'job' AND state = 'waiting' AND run_at <= ?1 \
         AND (package || char(0) || name) NOT IN (SELECT value FROM json_each(?2)) ORDER BY run_at, id LIMIT 1) \
     RETURNING id, kind, package, name, payload, attempts, origin, mark_session, mark_actor, mark_user, created_at, key";

/// The claim of the after runner, a constant: the due waiting `after` row with the lowest `run_at`, then id. `?2` is as
/// in [`CLAIM_JOB`]; the after runner has no cap for a name, so it sends `[]`.
const CLAIM_AFTER: &str = "UPDATE _jobs SET state = 'running', attempts = attempts + 1, updated_at = ?1 \
     WHERE id = (SELECT id FROM _jobs WHERE kind = 'after' AND state = 'waiting' AND run_at <= ?1 \
         AND (package || char(0) || name) NOT IN (SELECT value FROM json_each(?2)) ORDER BY run_at, id LIMIT 1) \
     RETURNING id, kind, package, name, payload, attempts, origin, mark_session, mark_actor, mark_user, created_at, key";

/// The claim statement of the kind `kind`.
fn claim_of(kind: JobKind) -> &'static str {
    match kind {
        JobKind::Job => CLAIM_JOB,
        JobKind::After => CLAIM_AFTER,
    }
}

/// The error of a claimed row whose kind is not the kind of the claim (fail closed; the `WHERE` of the claim prevents it).
fn other_kind(text: &str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, format!("a claim got a row of the kind {text:?}").into())
}

/// The mark of a claimed row: its three columns, all set or none (the table's `CHECK`).
fn mark_of(session: Option<String>, actor: Option<String>, user: Option<String>) -> Option<CommitMark> {
    match (session, actor, user) {
        (Some(session), Some(actor), Some(user)) => Some(CommitMark { session, actor: actor.into(), user: user.into() }),
        _ => None,
    }
}

/// The error that a recovered row at its limit gets: the stop of the server cut its last run.
const STOPPED_AT_LIMIT: &str = "server_stopped: the server stopped during the last attempt";

/// The error of an attempt that a stop of the server cut, which a recovered row that its twin replaces keeps.
const STOPPED: &str = "server_stopped: the server stopped during the attempt";

/// Serves one command of the job runner on the writer's connection, at the writer's time `now_ms`, in its own small
/// transaction.
pub(crate) fn serve(conn: &mut Connection, now_ms: i64, command: JobCommand) -> Result<JobAnswer, WriteError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(write_storage)?;
    let answer = match command {
        JobCommand::Claim { kind, full } => {
            let claimed = tx
                .query_row(claim_of(kind), params![now_ms, full], |row| {
                    let text: String = row.get(1)?;
                    if JobKind::from_text(&text) != Some(kind) {
                        return Err(other_kind(&text));
                    }
                    Ok(ClaimedJob {
                        id: row.get(0)?,
                        kind,
                        package: row.get(2)?,
                        name: row.get(3)?,
                        payload: row.get(4)?,
                        attempts: row.get(5)?,
                        origin: row.get(6)?,
                        mark: mark_of(row.get(7)?, row.get(8)?, row.get(9)?),
                        created_at_ms: row.get(10)?,
                        key: row.get(11)?,
                    })
                })
                .optional()
                .map_err(write_storage)?;
            let claimed = match claimed {
                Some(mut job) if kind == JobKind::After => {
                    job.payload = after_payload(&tx, &job.id, job.payload).map_err(write_storage)?;
                    Some(job)
                }
                claimed => claimed,
            };
            JobAnswer::Claimed(claimed.map(Box::new))
        }
        JobCommand::End { id, end } => {
            let mut replaced_by = None;
            match end {
                JobEnd::Done => tx.execute("DELETE FROM _jobs WHERE id = ?1", [&id]),
                JobEnd::Retry { run_at_ms, error } => match waiting_twin(&tx, &id).map_err(write_storage)? {
                    Some(twin) => {
                        let changed = replace(&tx, &id, (&error, &twin), now_ms);
                        replaced_by = Some(twin);
                        changed
                    }
                    None => tx.execute(
                        "UPDATE _jobs SET state = 'waiting', run_at = ?2, error = ?3, updated_at = ?4 WHERE id = ?1 AND state = 'running'",
                        params![id, run_at_ms, capped(&error), now_ms],
                    ),
                },
                JobEnd::Failed { error } => tx
                    .execute(
                        "UPDATE _jobs SET state = 'failed', error = ?2, updated_at = ?3 WHERE id = ?1 AND state = 'running'",
                        params![id, capped(&error), now_ms],
                    )
                    .and_then(|changed| redact_after(&tx, &id).map(|()| changed)),
                // The claim counted the run (`attempts + 1`); this end takes it back.
                JobEnd::Again { run_at_ms, error } => match waiting_twin(&tx, &id).map_err(write_storage)? {
                    Some(twin) => {
                        let changed = replace(&tx, &id, (&error, &twin), now_ms);
                        replaced_by = Some(twin);
                        changed
                    }
                    None => tx.execute(
                        "UPDATE _jobs SET state = 'waiting', run_at = ?2, error = ?3, updated_at = ?4, attempts = max(attempts - 1, 0) \
                         WHERE id = ?1 AND state = 'running'",
                        params![id, run_at_ms, capped(&error), now_ms],
                    ),
                },
            }
            .map_err(write_storage)?;
            JobAnswer::Ended(replaced_by)
        }
        JobCommand::Recover(rows) => {
            let mut count = 0;
            for (id, at_limit) in rows {
                count += if at_limit {
                    tx.execute(
                        "UPDATE _jobs SET state = 'failed', error = ?2, updated_at = ?3 WHERE id = ?1 AND state = 'running'",
                        params![id, STOPPED_AT_LIMIT, now_ms],
                    )
                    .and_then(|changed| redact_after(&tx, &id).map(|()| changed))
                } else {
                    match waiting_twin(&tx, &id).map_err(write_storage)? {
                        Some(twin) => {
                            log_replaced(&tx, &id, &twin);
                            replace(&tx, &id, (STOPPED, &twin), now_ms)
                        }
                        None => tx.execute(
                            "UPDATE _jobs SET state = 'waiting', run_at = ?2, updated_at = ?2 WHERE id = ?1 AND state = 'running'",
                            params![id, now_ms],
                        ),
                    }
                }
                .map_err(write_storage)?;
            }
            JobAnswer::Recovered(count)
        }
    };
    tx.commit().map_err(write_storage)?;
    Ok(answer)
}

/// The id of the waiting twin of the running row `id`: a waiting job with the same package, name and key (spec 11.2 makes one
/// while the row runs). The key means "at most one job waiting", so the row cannot wait again beside it. A twin is
/// always of the kind of the row.
fn waiting_twin(conn: &Connection, id: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT twin.id FROM _jobs AS row JOIN _jobs AS twin \
         ON twin.kind = row.kind AND twin.package = row.package AND twin.name = row.name AND twin.key = row.key \
         AND twin.state = 'waiting' AND twin.id <> row.id \
         WHERE row.id = ?1 AND row.state = 'running' AND row.key IS NOT NULL",
        [id],
        |row| row.get(0),
    )
    .optional()
}

/// Ends the row `id` as `replaced` by its waiting twin `twin` (a final state). Its error is the error of its own last
/// attempt (`own`), cut so that the whole fits [`MAX_JOB_ERROR`], and a line `replaced_by: <twin>`.
fn replace(conn: &Connection, id: &str, (own, twin): (&str, &str), now_ms: i64) -> rusqlite::Result<usize> {
    let by = format!("\nreplaced_by: {twin}");
    let own = cut_to(own, MAX_JOB_ERROR.saturating_sub(by.len()));
    conn.execute(
        "UPDATE _jobs SET state = 'replaced', error = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, format!("{own}{by}"), now_ms],
    )
}

/// Logs that the row `id` ended `replaced` by `twin` (in the recovery; the runner logs the end of a run itself).
fn log_replaced(conn: &Connection, id: &str, twin: &str) {
    // The package is only for the log: a row that cannot be read here still ends `replaced`.
    let package: String =
        conn.query_row("SELECT package FROM _jobs WHERE id = ?1", [id], |row| row.get(0)).unwrap_or_else(|_| "unknown".to_string());
    tracing::warn!(
        job_id = %id, package = %package, by = %twin,
        "job_replaced: a waiting job of the package {package} with the same name and key runs in the place of this job"
    );
}

/// The read of the `running` job rows, a constant.
const RUNNING_JOBS: &str = "SELECT id, package, name, attempts FROM _jobs WHERE kind = 'job' AND state = 'running' ORDER BY id";

/// The read of the `running` after rows, a constant.
const RUNNING_AFTER: &str = "SELECT id, package, name, attempts FROM _jobs WHERE kind = 'after' AND state = 'running' ORDER BY id";

/// The id, the package, the name and the attempts of each `running` row of the kind `kind`.
pub(crate) fn running_rows(conn: &Connection, kind: JobKind) -> rusqlite::Result<Vec<(String, String, String, u32)>> {
    let sql = match kind {
        JobKind::Job => RUNNING_JOBS,
        JobKind::After => RUNNING_AFTER,
    };
    let mut statement = conn.prepare(sql)?;
    statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?.collect()
}

/// The package, the name, the attempts and the error of each `failed` row, in id order.
pub(crate) fn failed_rows(conn: &Connection) -> rusqlite::Result<Vec<(String, String, u32, String)>> {
    let mut statement =
        conn.prepare("SELECT package, name, attempts, coalesce(error, '') FROM _jobs WHERE state = 'failed' ORDER BY id")?;
    statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?.collect()
}

/// A `waiting` job of [`crate::Database::queued_jobs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedJob {
    /// The id of the job.
    pub id: String,
    /// The package of the job.
    pub package: String,
    /// The name of the job.
    pub name: String,
    /// The runs that started.
    pub attempts: u32,
    /// Ms: not before this time.
    pub run_at: i64,
    /// The dedupe key.
    pub key: Option<String>,
}

/// The read of [`queued_rows`], a constant.
const QUEUED_JOBS: &str =
    "SELECT id, package, name, attempts, run_at, key FROM _jobs WHERE kind = 'job' AND state = 'waiting' ORDER BY run_at, id LIMIT ?1";

/// The first `limit` waiting job rows in run order (the order of [`CLAIM_JOB`]), and true when more wait. An `after` row
/// is no job of the test server's list.
pub(crate) fn queued_rows(conn: &Connection, limit: usize) -> rusqlite::Result<(Vec<QueuedJob>, bool)> {
    let mut statement = conn.prepare(QUEUED_JOBS)?;
    let mut rows = statement
        .query_map([i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX)], |row| {
            Ok(QueuedJob {
                id: row.get(0)?,
                package: row.get(1)?,
                name: row.get(2)?,
                attempts: row.get(3)?,
                run_at: row.get(4)?,
                key: row.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let more = rows.len() > limit;
    rows.truncate(limit);
    Ok((rows, more))
}

/// The read of the next due time of the waiting job rows, a constant.
const NEXT_JOB: &str = "SELECT min(run_at) FROM _jobs WHERE kind = 'job' AND state = 'waiting'";

/// The read of the next due time of the waiting after rows, a constant.
const NEXT_AFTER: &str = "SELECT min(run_at) FROM _jobs WHERE kind = 'after' AND state = 'waiting'";

/// The `run_at` of the next waiting row of the kind `kind`. A row of the other kind is not read, so that it never wakes
/// this runner.
pub(crate) fn next_run_at(conn: &Connection, kind: JobKind) -> rusqlite::Result<Option<i64>> {
    let sql = match kind {
        JobKind::Job => NEXT_JOB,
        JobKind::After => NEXT_AFTER,
    };
    conn.query_row(sql, [], |row| row.get(0))
}

/// The count of the waiting after rows, with a bound: a constant, with the bound as a bound value.
const WAITING_AFTER: &str = "SELECT count(*) FROM (SELECT 1 FROM _jobs WHERE kind = 'after' AND state = 'waiting' LIMIT ?1)";

/// The count of the `waiting` after rows, at most `at_most`.
pub(crate) fn waiting_after(conn: &Connection, at_most: usize) -> rusqlite::Result<usize> {
    let bound = i64::try_from(at_most).unwrap_or(i64::MAX);
    let count: i64 = conn.query_row(WAITING_AFTER, [bound], |row| row.get(0))?;
    Ok(usize::try_from(count).unwrap_or(usize::MAX))
}

/// The `run_at` of the next waiting job row whose full name is not in `full_json` (as [`CLAIM_JOB`] skips them).
pub(crate) fn next_run_at_free(conn: &Connection, full_json: &str) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT min(run_at) FROM _jobs WHERE kind = 'job' AND state = 'waiting' \
         AND (package || char(0) || name) NOT IN (SELECT value FROM json_each(?1))",
        [full_json],
        |row| row.get(0),
    )
}

/// Deletes each `failed` or `replaced` row (a final state) whose last change is before `before_ms` (the trim; spec
/// 11.1). Returns the count.
pub(crate) fn trim_failed(conn: &Connection, before_ms: i64) -> rusqlite::Result<usize> {
    conn.execute("DELETE FROM _jobs WHERE state IN ('failed', 'replaced') AND updated_at < ?1", [before_ms])
}

/// The first [`MAX_JOB_ERROR`] bytes of `error` at most, cut at a character boundary.
fn capped(error: &str) -> &str {
    cut_to(error, MAX_JOB_ERROR)
}

/// The first `limit` bytes of `text` at most, cut at a character boundary.
fn cut_to(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// True when the transaction commits: it has a net change of its records, it added a job (spec 10.4; plan 2, E10), it
/// wrote KV (ruling 20), it appended a Yjs batch or a Yjs version (`TxRequest::YjsAppend`, `TxRequest::YjsVersion`,
/// ruling 14), or it has an event of a package for the audit log (`Batch::events`). A mark of a seeded row alone is no
/// commit of this kind: the transaction ends, with its mark kept and no stamp (`tx.rs`).
pub(crate) fn commits(feed: &Feed<'_>, batch: &Batch) -> bool {
    crate::capture::has_net_change(feed)
        || batch.jobs_added > 0
        || batch.drains_added > 0
        || batch.kv_written > 0
        || batch.yjs_appended.iter().any(|appended| appended.outcome.is_ok())
        || batch.yjs_versions > 0
        || !batch.events.is_empty()
}

/// The id of a new job: a ULID from the time and 10 random bytes. A database with a seed takes the id from it, so a
/// seed run makes the same ids at each run.
pub(crate) fn new_job_id(now_ms: i64, seed: Option<&crate::seed::SeedSource>, fallback: &std::sync::atomic::AtomicU64) -> String {
    if let Some(seed) = seed {
        return seed.writer_id();
    }
    let mut random = [0_u8; 10];
    if getrandom::fill(&mut random).is_err() {
        random = fallback_random(fallback);
    }
    crate::names::new_ulid(u64::try_from(now_ms).unwrap_or(0), random)
}

/// The id of the `after` row of the run `index` of the commit `seq` (ruling 9 of g88): `<seq as 16 lowercase hex
/// digits>-<index as 8 lowercase hex digits>-<8 random lowercase hex digits>`. The ids sort by commit, then by the place
/// of the run in its commit, so the first attempts start in commit order. A commit cannot have more than `u32::MAX`
/// changes, so an index never wraps. The random part comes from the same source as [`new_job_id`]: a database with a
/// seed takes it from the seed, so a seed run makes the same ids at each run.
pub(crate) fn new_after_id(
    seq: u64,
    index: u32,
    seed: Option<&crate::seed::SeedSource>,
    fallback: &std::sync::atomic::AtomicU64,
) -> String {
    let mut random = [0_u8; 4];
    match seed {
        Some(seed) => seed.fill(crate::seed::WRITER_STREAM, &mut random),
        None => {
            if getrandom::fill(&mut random).is_err() {
                // The last 4 bytes of the count: with the seq and the index, the id is unique in its database.
                let [.., a, b, c, d] = fallback_random(fallback);
                random = [a, b, c, d];
            }
        }
    }
    format!("{seq:016x}-{index:08x}-{:08x}", u32::from_be_bytes(random))
}

/// The random part of an id when the system gives no random bytes: the count of `fallback` in the last 8 bytes. With
/// no random source the id is still unique in its database: the time and a count that the database owns.
pub(crate) fn fallback_random(fallback: &std::sync::atomic::AtomicU64) -> [u8; 10] {
    let mut random = [0_u8; 10];
    random[2..].copy_from_slice(&fallback.fetch_add(1, std::sync::atomic::Ordering::Relaxed).to_be_bytes());
    random
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU64;

    use super::{fallback_random, new_after_id, pieces};
    use crate::seed::SeedSource;

    /// A piece ends at a character boundary, also when a character of 2, 3 or 4 bytes is on the cut: it starts the next
    /// piece. The pieces joined are the text.
    #[test]
    fn a_piece_ends_at_a_character_boundary() {
        for (character, width) in [("é", 2), ("€", 3), ("𝄞", 4)] {
            assert_eq!(character.len(), width);
            for before in 1..width {
                // The cut at 8 bytes is inside the character, after `before` of its bytes.
                let head = "a".repeat(8 - before);
                let text = format!("{head}{character}bbbbbbbbbb");
                let cut: Vec<&str> = pieces(&text, 8).collect();
                assert_eq!(cut[0], head, "{character} {before}");
                assert!(cut[1].starts_with(character), "{character} {before}: {cut:?}");
                assert!(cut.iter().all(|piece| !piece.is_empty() && piece.len() <= 8), "{cut:?}");
                assert_eq!(cut.concat(), text);
            }
        }
        // A character that ends on the cut stays in its piece.
        assert_eq!(pieces("aaaaaaébbbb", 8).collect::<Vec<_>>(), ["aaaaaaé", "bbbb"]);
        assert_eq!(pieces("", 8).count(), 0);
    }

    /// The id of an after row: 16 hex digits of the seq, 8 of the index, 8 random, all lowercase.
    #[test]
    fn an_after_id_has_the_form_of_ruling_9() {
        let id = new_after_id(0xAB, 0xC, None, &AtomicU64::new(1));
        let parts: Vec<&str> = id.split('-').collect();
        assert_eq!(parts.len(), 3, "{id}");
        assert_eq!((parts[0], parts[1]), ("00000000000000ab", "0000000c"));
        assert_eq!(parts[2].len(), 8);
        assert!(parts[2].bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)), "{id}");
    }

    /// The ids sort by the seq of the commit, then by the index of the run in it, whatever the random part.
    #[test]
    fn after_ids_sort_by_seq_then_by_index() {
        let fallback = AtomicU64::new(1);
        let id = |seq, index| new_after_id(seq, index, None, &fallback);
        for _ in 0..32 {
            assert!(id(9, u32::MAX) < id(10, 0), "the id of a later seq does not sort later");
            assert!(id(0xff, 0) < id(0x100, 0), "the seq is not padded to a fixed width");
            assert!(id(10, 1) < id(10, 2), "the id of a higher index does not sort later");
            assert!(id(10, 0xf) < id(10, 0x10), "the index is not padded to a fixed width");
            assert!(id(10, 0xffff) < id(10, 0x1_0000), "an index above 16 bits does not sort later");
        }
    }

    /// A database with a seed takes the random part from it: two sources of one env make the same ids.
    #[test]
    fn a_seed_makes_the_same_after_ids_at_each_run() {
        let fallback = AtomicU64::new(1);
        let (first, second) = (SeedSource::new(0, "dev"), SeedSource::new(0, "dev"));
        let ids = |seed: &SeedSource| [new_after_id(1, 0, Some(seed), &fallback), new_after_id(1, 1, Some(seed), &fallback)];
        assert_eq!(ids(&first), ids(&second));
    }

    /// Two databases each count their own ids: the first id of each has the count 1.
    #[test]
    fn the_fallback_count_belongs_to_its_counter() {
        let (first, second) = (AtomicU64::new(1), AtomicU64::new(1));
        let (a, b) = (fallback_random(&first), fallback_random(&second));
        assert_eq!(a[2..], 1_u64.to_be_bytes());
        assert_eq!(b[2..], 1_u64.to_be_bytes());
        assert_eq!(fallback_random(&first)[2..], 2_u64.to_be_bytes());
    }
}
