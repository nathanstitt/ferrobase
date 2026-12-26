//! The run record of operator functions (G16, rulings 14 to 16): one row of `_operator_runs` for each long call of an
//! operator function. A screen keeps the id of the row and reads the row to show the progress.
//!
//! The name starts with `_`, so raw SQL of server code cannot read it. Each statement is a static text with bound
//! values. A row holds no secret: no grant text, no token, no password and no secret value of a setting.
//!
//! The order of the runs is the order of their starts: `seq`, the rowid. An id (a ULID) does not keep that order. Two
//! ids of one millisecond have a random order, and a clock that steps back makes a smaller id.
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use crate::database::{Database, QueryError, WriteError, write_storage};

/// The table of the runs. `seq` is the rowid, so it gives the order of the starts. The index `(group_name, seq)` serves
/// the page of one group. The two partial indexes of the ended rows let the trim read no row that it keeps.
pub const OPERATOR_RUNS_DDL: &str = "CREATE TABLE IF NOT EXISTS _operator_runs (seq INTEGER PRIMARY KEY, \
  id TEXT NOT NULL UNIQUE, group_name TEXT NOT NULL, function TEXT NOT NULL, actor TEXT NOT NULL, \
  credential TEXT NOT NULL CHECK (credential IN ('session','token','cli','system')), \
  state TEXT NOT NULL CHECK (state IN ('queued','running','done','done_with_errors','failed','interrupted')), \
  step TEXT, rev INTEGER NOT NULL, progress TEXT, result TEXT, error TEXT, package_op TEXT, backup_set TEXT, \
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, ended_at INTEGER) STRICT; \
  CREATE INDEX IF NOT EXISTS _operator_runs_group ON _operator_runs (group_name, seq); \
  CREATE INDEX IF NOT EXISTS _operator_runs_ended_at ON _operator_runs (created_at) WHERE ended_at IS NOT NULL; \
  CREATE INDEX IF NOT EXISTS _operator_runs_ended_seq ON _operator_runs (seq) WHERE ended_at IS NOT NULL;";

/// The largest JSON text of `progress`, in bytes.
pub const RUN_PROGRESS_BYTES: usize = 16 * 1024;
/// The largest JSON text of `result`, in bytes.
pub const RUN_RESULT_BYTES: usize = 64 * 1024;
/// The longest step, in bytes. A step and an error are short codes for a screen. Their caps, with the JSON caps, put a
/// limit on the bytes of each row, so 10,000 rows also have a limit.
pub const RUN_STEP_BYTES: usize = 128;
/// The longest error code, in bytes (see [`RUN_STEP_BYTES`]).
pub const RUN_ERROR_BYTES: usize = 128;
/// The trim deletes an ended run that is older than this number of days.
pub const RUNS_KEEP_DAYS: i64 = 90;
/// The trim keeps at most this number of ended runs, the newest ones.
pub const RUNS_KEEP_COUNT: u32 = 10_000;
/// The largest page of runs.
pub const RUNS_PAGE_MAX: u32 = 100;
/// The page size when the caller gives none.
pub const RUNS_PAGE_DEFAULT: u32 = 50;

/// The state of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// The run waits for its start.
    Queued,
    /// The run works.
    Running,
    /// The run ended with no error.
    Done,
    /// The run ended, and a step after its main change failed.
    DoneWithErrors,
    /// The run ended with an error.
    Failed,
    /// A stop of the server ended the run.
    Interrupted,
}

impl RunState {
    const ALL: [RunState; 6] =
        [RunState::Queued, RunState::Running, RunState::Done, RunState::DoneWithErrors, RunState::Failed, RunState::Interrupted];

    /// The text of the state in the table.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            RunState::Queued => "queued",
            RunState::Running => "running",
            RunState::Done => "done",
            RunState::DoneWithErrors => "done_with_errors",
            RunState::Failed => "failed",
            RunState::Interrupted => "interrupted",
        }
    }

    /// True for `queued` and `running`: the run has not ended.
    #[must_use]
    pub fn is_active(self) -> bool {
        matches!(self, RunState::Queued | RunState::Running)
    }

    /// The state of `text`, or `None` for a text that names no state.
    #[must_use]
    pub fn parse(text: &str) -> Option<RunState> {
        RunState::ALL.into_iter().find(|state| state.as_str() == text)
    }
}

/// The kind of credential that started a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunCredential {
    /// A session of a signed-in user.
    Session,
    /// An API token.
    Token,
    /// The control socket (`ferrobase` commands).
    Cli,
    /// The server itself.
    System,
}

impl RunCredential {
    const ALL: [RunCredential; 4] = [RunCredential::Session, RunCredential::Token, RunCredential::Cli, RunCredential::System];

    /// The text of the kind in the table.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            RunCredential::Session => "session",
            RunCredential::Token => "token",
            RunCredential::Cli => "cli",
            RunCredential::System => "system",
        }
    }

    fn parse(text: &str) -> Option<RunCredential> {
        RunCredential::ALL.into_iter().find(|kind| kind.as_str() == text)
    }
}

/// The rows of other records that a run is linked to.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunLinks {
    /// The id of the `_package_ops` row of the run.
    pub package_op: Option<String>,
    /// The id of the backup set that the run made.
    pub backup_set: Option<String>,
}

/// The values of a new run.
#[derive(Debug, Clone, PartialEq)]
pub struct NewRun {
    /// The operator group of the function, for example `backups` or `settings:mail`.
    pub group: String,
    /// The name of the function.
    pub function: String,
    /// Who started the run: a user id, `cli:<uid>` or `system`.
    pub actor: String,
    /// The kind of credential of the call.
    pub credential: RunCredential,
    /// The first state.
    pub state: RunState,
    /// The linked rows.
    pub links: RunLinks,
}

/// A change of a run. Each `Some` field replaces the stored value; a `None` field keeps it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunChange {
    /// The new state. An end state also sets the end time.
    pub state: Option<RunState>,
    /// The new step.
    pub step: Option<String>,
    /// The new progress, at most [`RUN_PROGRESS_BYTES`] of JSON text.
    pub progress: Option<Value>,
    /// The new result, at most [`RUN_RESULT_BYTES`] of JSON text.
    pub result: Option<Value>,
    /// The new error code.
    pub error: Option<String>,
    /// The new links: both ids are replaced.
    pub links: Option<RunLinks>,
}

/// One row of `_operator_runs`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRow {
    /// The id of the run: a ULID.
    pub id: String,
    /// The operator group of the function.
    pub group: String,
    /// The name of the function.
    #[serde(rename = "fn")]
    pub function: String,
    /// Who started the run.
    pub actor: String,
    /// The kind of credential of the call.
    pub credential: RunCredential,
    /// The state.
    pub state: RunState,
    /// The step that the run reached.
    pub step: Option<String>,
    /// The count of writes of the row: 1 at the start, one more at each change.
    pub rev: u64,
    /// The progress (small JSON).
    pub progress: Option<Value>,
    /// The result (JSON).
    pub result: Option<Value>,
    /// The error code.
    pub error: Option<String>,
    /// The linked rows.
    pub links: RunLinks,
    /// The start, in ms since the epoch (UTC).
    pub created_at: i64,
    /// The last change, in ms since the epoch (UTC).
    pub updated_at: i64,
    /// The end, in ms since the epoch (UTC); `None` while the run is active.
    pub ended_at: Option<i64>,
}

/// Who reads runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunReader {
    /// A superuser: each run.
    All,
    /// Another user: the runs of which it is the actor, and the runs of a group that it holds.
    Of {
        /// The user id of the reader.
        actor: String,
        /// The groups that the reader holds by their full name.
        exact: Vec<String>,
        /// The group prefixes that the reader holds (`settings:` for `settings:*`).
        prefixes: Vec<String>,
    },
}

/// True when `reader` may read `row`. The page statement applies the same rule in SQL.
#[must_use]
pub fn visible(row: &RunRow, reader: &RunReader) -> bool {
    match reader {
        RunReader::All => true,
        // An empty actor or prefix would match too much, so it matches nothing (fail closed).
        RunReader::Of { actor, exact, prefixes } => {
            (!actor.is_empty() && row.actor == *actor)
                || exact.contains(&row.group)
                || prefixes.iter().any(|prefix| !prefix.is_empty() && row.group.starts_with(prefix.as_str()))
        }
    }
}

const RUN_BY_ID: &str = "SELECT id, group_name, function, actor, credential, state, step, rev, progress, result, error, \
  package_op, backup_set, created_at, updated_at, ended_at FROM _operator_runs WHERE id = ?1";

/// The page statement. `?3 = 1` is a reader of each run; the other terms are the rule of [`visible`].
const RUNS_PAGE: &str = "SELECT id, group_name, function, actor, credential, state, step, rev, progress, result, error, \
  package_op, backup_set, created_at, updated_at, ended_at FROM _operator_runs \
  WHERE (?1 IS NULL OR group_name = ?1) AND (?2 IS NULL OR seq < (SELECT seq FROM _operator_runs WHERE id = ?2)) \
  AND (?3 = 1 OR (?4 <> '' AND actor = ?4) OR group_name IN (SELECT value FROM json_each(?5)) \
  OR EXISTS (SELECT 1 FROM json_each(?6) p WHERE length(p.value) > 0 AND substr(group_name, 1, length(p.value)) = p.value)) \
  ORDER BY seq DESC LIMIT ?7";

fn refusal(code: &'static str, message: &str) -> WriteError {
    WriteError::Stored { code, message: message.to_string(), field: None, reason: None }
}

fn not_found() -> WriteError {
    refusal("run_not_found", "no run has this id")
}

fn ended() -> WriteError {
    refusal("run_ended", "the run has ended: it takes no change")
}

/// `run_too_large` when `text` is longer than `cap` bytes.
fn short(text: Option<&str>, cap: usize, field: &str) -> Result<(), WriteError> {
    match text {
        Some(text) if text.len() > cap => Err(refusal("run_too_large", &format!("the {field} of a run is longer than {cap} bytes"))),
        _ => Ok(()),
    }
}

/// The JSON text of `value`, or `run_too_large` when it is longer than `cap` bytes.
fn capped(value: Option<&Value>, cap: usize, field: &str) -> Result<Option<String>, WriteError> {
    value
        .map(|value| {
            let text = value.to_string();
            if text.len() > cap {
                Err(refusal("run_too_large", &format!("the {field} of a run is larger than {cap} bytes")))
            } else {
                Ok(text)
            }
        })
        .transpose()
}

/// Deletes the ended runs that are older than [`RUNS_KEEP_DAYS`] or past the newest [`RUNS_KEEP_COUNT`] ended runs. An
/// active run is never deleted: a screen still reads it.
fn trim_on(conn: &Connection, now_ms: i64) -> Result<(), WriteError> {
    let oldest = now_ms.saturating_sub(RUNS_KEEP_DAYS.saturating_mul(24 * 60 * 60 * 1000));
    conn.execute(TRIM_BY_AGE, [oldest]).map_err(write_storage)?;
    conn.execute(TRIM_BY_COUNT, [RUNS_KEEP_COUNT]).map_err(write_storage)?;
    Ok(())
}

const TRIM_BY_AGE: &str = "DELETE FROM _operator_runs WHERE ended_at IS NOT NULL AND created_at < ?1";

/// The subquery gives the newest ended run past the count, or NULL (no row deleted) when there are fewer.
const TRIM_BY_COUNT: &str = "DELETE FROM _operator_runs WHERE ended_at IS NOT NULL AND seq <= \
  (SELECT seq FROM _operator_runs WHERE ended_at IS NOT NULL ORDER BY seq DESC LIMIT 1 OFFSET ?1)";

fn stored(conn: &Connection, id: &str) -> Result<RunRow, WriteError> {
    run_on(conn, id).map_err(write_storage)?.ok_or_else(not_found)
}

/// Starts the run `id` at `now_ms` with rev 1, and trims old ended runs. The caller holds the write transaction.
///
/// # Errors
/// `storage` for a failure of SQLite.
pub fn run_begin_on(conn: &Connection, id: &str, new: &NewRun, now_ms: i64) -> Result<RunRow, WriteError> {
    trim_on(conn, now_ms)?;
    let ended_at = (!new.state.is_active()).then_some(now_ms);
    conn.execute(
        "INSERT INTO _operator_runs (id, group_name, function, actor, credential, state, rev, package_op, backup_set, \
         created_at, updated_at, ended_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?8, ?9, ?9, ?10)",
        params![
            id,
            new.group,
            new.function,
            new.actor,
            new.credential.as_str(),
            new.state.as_str(),
            new.links.package_op,
            new.links.backup_set,
            now_ms,
            ended_at
        ],
    )
    .map_err(write_storage)?;
    stored(conn, id)
}

/// Applies `change` to the active run `id` at `now_ms`, and adds one to its rev. The caller holds the write transaction.
///
/// # Errors
/// - `run_not_found` for an unknown id; `run_ended` for a run that has ended.
/// - `run_bad_state` for a move from `running` back to `queued`.
/// - `run_too_large` for a progress, a result, a step or an error over its cap.
/// - `storage` for a failure of SQLite.
pub fn run_change_on(conn: &Connection, id: &str, change: &RunChange, now_ms: i64) -> Result<RunRow, WriteError> {
    let progress = capped(change.progress.as_ref(), RUN_PROGRESS_BYTES, "progress")?;
    let result = capped(change.result.as_ref(), RUN_RESULT_BYTES, "result")?;
    short(change.step.as_deref(), RUN_STEP_BYTES, "step")?;
    short(change.error.as_deref(), RUN_ERROR_BYTES, "error")?;
    let current: Option<String> =
        conn.query_row("SELECT state FROM _operator_runs WHERE id = ?1", [id], |row| row.get(0)).optional().map_err(write_storage)?;
    let current = current.ok_or_else(not_found)?;
    if RunState::parse(&current).is_none_or(|state| !state.is_active()) {
        return Err(ended());
    }
    // A run that works does not go back to the queue: a screen would show a step back.
    if change.state == Some(RunState::Queued) && current == RunState::Running.as_str() {
        return Err(refusal("run_bad_state", "a running run cannot go back to queued"));
    }
    let (set_links, package_op, backup_set) = match &change.links {
        Some(links) => (true, links.package_op.as_deref(), links.backup_set.as_deref()),
        None => (false, None, None),
    };
    let ends = change.state.is_some_and(|state| !state.is_active());
    let changed = conn
        .execute(
            "UPDATE _operator_runs SET state = coalesce(?2, state), step = coalesce(?3, step), \
             progress = coalesce(?4, progress), result = coalesce(?5, result), error = coalesce(?6, error), \
             package_op = CASE WHEN ?7 THEN ?8 ELSE package_op END, backup_set = CASE WHEN ?7 THEN ?9 ELSE backup_set END, \
             rev = rev + 1, updated_at = ?10, ended_at = CASE WHEN ?11 THEN ?10 END \
             WHERE id = ?1 AND ended_at IS NULL",
            params![
                id,
                change.state.map(RunState::as_str),
                change.step,
                progress,
                result,
                change.error,
                set_links,
                package_op,
                backup_set,
                now_ms,
                ends
            ],
        )
        .map_err(write_storage)?;
    // The guard `ended_at IS NULL` keeps a row that breaks the rule "an active state has no end time" unchanged.
    if changed == 0 {
        return Err(ended());
    }
    stored(conn, id)
}

/// One run on a connection, or `None` for an unknown id.
///
/// # Errors
/// The error of SQLite.
pub fn run_on(conn: &Connection, id: &str) -> rusqlite::Result<Option<RunRow>> {
    conn.query_row(RUN_BY_ID, [id], row_of).optional()
}

fn conversion(index: usize, cause: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, cause.into())
}

fn json_at(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Option<Value>> {
    let text: Option<String> = row.get(index)?;
    text.map(|text| ferrobase_json::from_str(&text).map_err(|error| conversion(index, error))).transpose()
}

fn row_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<RunRow> {
    let credential: String = row.get(4)?;
    let state: String = row.get(5)?;
    let rev: i64 = row.get(7)?;
    Ok(RunRow {
        id: row.get(0)?,
        group: row.get(1)?,
        function: row.get(2)?,
        actor: row.get(3)?,
        credential: RunCredential::parse(&credential).ok_or_else(|| conversion(4, format!("unknown credential kind {credential:?}")))?,
        state: RunState::parse(&state).ok_or_else(|| conversion(5, format!("unknown run state {state:?}")))?,
        step: row.get(6)?,
        rev: u64::try_from(rev).map_err(|error| conversion(7, error))?,
        progress: json_at(row, 8)?,
        result: json_at(row, 9)?,
        error: row.get(10)?,
        links: RunLinks { package_op: row.get(11)?, backup_set: row.get(12)? },
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
        ended_at: row.get(15)?,
    })
}

/// A page of the runs that `reader` may read, newest start first. `group` keeps only the runs of that group. `before`
/// keeps only the runs that started before the run with that id. The page has 1 to [`RUNS_PAGE_MAX`] rows (`limit`).
/// The second value is the `before` of the next page, or `None` on the last page.
///
/// # Errors
/// The error of SQLite.
pub fn runs_page_on(
    conn: &Connection,
    group: Option<&str>,
    before: Option<&str>,
    limit: u32,
    reader: &RunReader,
) -> rusqlite::Result<(Vec<RunRow>, Option<String>)> {
    let limit = limit.clamp(1, RUNS_PAGE_MAX);
    let (all, actor, exact, prefixes) = match reader {
        RunReader::All => (true, "", Value::Array(Vec::new()), Value::Array(Vec::new())),
        RunReader::Of { actor, exact, prefixes } => (false, actor.as_str(), Value::from(exact.clone()), Value::from(prefixes.clone())),
    };
    // One row more than the page tells if a next page exists.
    let mut rows: Vec<RunRow> = conn
        .prepare(RUNS_PAGE)?
        .query_map(params![group, before, all, actor, exact.to_string(), prefixes.to_string(), limit + 1], row_of)?
        .collect::<rusqlite::Result<_>>()?;
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let more = rows.len() > limit;
    rows.truncate(limit);
    let next = if more { rows.last().map(|row| row.id.clone()) } else { None };
    Ok((rows, next))
}

/// The mark of a run whose linked package operation has ended: the state and the error code of that operation.
fn op_mark(conn: &Connection, op: &str) -> Result<Option<(RunState, Option<String>)>, WriteError> {
    let found: Option<(String, Option<String>)> = conn
        .query_row("SELECT state, error ->> '$.code' FROM _package_ops WHERE id = ?1", [op], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()
        .map_err(write_storage)?;
    Ok(found.and_then(|(state, code)| RunState::parse(&state).filter(|state| !state.is_active()).map(|state| (state, code))))
}

/// Ends each run that a stop left `queued` or `running`, then trims old ended runs. Gives the ids of the ended runs. A
/// run linked to an ended package operation copies its state (`done_with_errors` after a commit); another run becomes
/// `interrupted`. The start calls it after the package operations are marked, so a linked operation has ended.
///
/// # Errors
/// `storage` for a failure of SQLite.
pub fn interrupt_runs_on(conn: &Connection, now_ms: i64) -> Result<Vec<String>, WriteError> {
    let active: Vec<(String, Option<String>)> = {
        let mut statement = conn
            .prepare("SELECT id, package_op FROM _operator_runs WHERE state IN ('queued', 'running') ORDER BY seq")
            .map_err(write_storage)?;
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(write_storage)?
            .collect::<rusqlite::Result<_>>()
            .map_err(write_storage)?
    };
    let mut ids = Vec::with_capacity(active.len());
    for (id, op) in active {
        let linked = match op {
            Some(op) => op_mark(conn, &op)?,
            None => None,
        };
        let (state, error) = linked.unwrap_or((RunState::Interrupted, Some("interrupted".to_string())));
        let changed = conn
            .execute(
                "UPDATE _operator_runs SET state = ?2, error = ?3, rev = rev + 1, updated_at = ?4, ended_at = ?4 \
                 WHERE id = ?1 AND ended_at IS NULL",
                params![id, state.as_str(), error, now_ms],
            )
            .map_err(write_storage)?;
        // Only a changed row is a marked run: the list must name no row that the marking did not change.
        if changed == 1 {
            ids.push(id);
        }
    }
    trim_on(conn, now_ms)?;
    Ok(ids)
}

impl Database {
    /// Starts a run and gives its row (rev 1). Also trims old ended runs.
    ///
    /// # Errors
    /// `WriteError` of the writer.
    pub fn run_begin(&self, new: &NewRun) -> Result<RunRow, WriteError> {
        let now_ms = self.now_ms();
        let (id, new) = (crate::jobs::new_job_id(now_ms, None, &self.next_job), new.clone());
        let (_, row) = self.system_write(Vec::new(), move |tx| run_begin_on(tx, &id, &new, now_ms))?;
        Ok(row)
    }

    /// Changes the active run `id` and gives the new row.
    ///
    /// # Errors
    /// `run_not_found`, `run_ended`, `run_too_large`, or the `WriteError` of the writer.
    pub fn run_change(&self, id: &str, change: &RunChange) -> Result<RunRow, WriteError> {
        let now_ms = self.now_ms();
        let (id, change) = (id.to_string(), change.clone());
        let (_, row) = self.system_write(Vec::new(), move |tx| run_change_on(tx, &id, &change, now_ms))?;
        Ok(row)
    }

    /// One run, or `None` for an unknown id.
    ///
    /// # Errors
    /// `QueryError` of SQLite.
    pub fn run(&self, id: &str) -> Result<Option<RunRow>, QueryError> {
        self.with_reader(|conn| run_on(conn, id).map_err(crate::database::storage))
    }

    /// A page of runs; see [`runs_page_on`].
    ///
    /// # Errors
    /// `QueryError` of SQLite.
    pub fn runs_page(
        &self,
        group: Option<&str>,
        before: Option<&str>,
        limit: u32,
        reader: &RunReader,
    ) -> Result<(Vec<RunRow>, Option<String>), QueryError> {
        self.with_reader(|conn| runs_page_on(conn, group, before, limit, reader).map_err(crate::database::storage))
    }

    /// Ends each run that a stop left active, and trims old ended runs; gives the ids of the ended runs. The start of a
    /// server calls it after the package operations are marked.
    ///
    /// # Errors
    /// `WriteError` of the writer.
    pub fn interrupt_runs(&self) -> Result<Vec<String>, WriteError> {
        let now_ms = self.now_ms();
        let (_, ids) = self.system_write(Vec::new(), move |tx| interrupt_runs_on(tx, now_ms))?;
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    use super::{OPERATOR_RUNS_DDL, TRIM_BY_AGE, TRIM_BY_COUNT};

    /// The detail lines of the query plan of `text`.
    fn plan(text: &str) -> Vec<String> {
        let conn = crate::connection::open_in_memory().unwrap();
        conn.execute_batch(OPERATOR_RUNS_DDL).unwrap();
        let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {text}")).unwrap();
        // `raw_query` because the plan needs no bound value.
        let mut rows = statement.raw_query();
        let mut lines = Vec::new();
        while let Some(row) = rows.next().unwrap() {
            lines.push(row.get::<_, String>(3).unwrap());
        }
        lines
    }

    /// The trim runs in the writer transaction of each `run_begin`. So it must read an index, never each row of the
    /// table (and the overflow pages of a large `result`).
    #[test]
    fn the_trim_reads_an_index_and_no_row_of_the_table() {
        for (text, index) in [(TRIM_BY_AGE, "_operator_runs_ended_at"), (TRIM_BY_COUNT, "_operator_runs_ended_seq")] {
            let lines = plan(text);
            assert!(lines.iter().all(|line| !line.starts_with("SCAN") || line.contains(" USING ")), "{text}: {lines:?}");
            assert!(lines.iter().all(|line| !line.contains("TEMP B-TREE")), "{text}: no sort, {lines:?}");
            assert!(lines.iter().any(|line| line.contains(index)), "{text}: {index} in {lines:?}");
        }
    }
}
