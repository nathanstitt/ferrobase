//! The record of package operations (plan 4c, Task 4): one row of `_package_ops` for each install, upgrade, downgrade,
//! uninstall or base-set operation.
//!
//! The name starts with `_`, so raw SQL of server code cannot read it. Each statement is a static text with bound values.
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;

use crate::database::{Database, QueryError, WriteError, write_storage};

/// The table of the operations. The generated column `active` is 1 for a `planned` and a `running` row and NULL for the
/// others, and its unique index lets at most one row be active: one operation at a time is a fact of the database too
/// (two processes, or a crash), not only of the one-run mutex. **\[hard\]**
pub const PACKAGE_OPS_DDL: &str = "CREATE TABLE IF NOT EXISTS _package_ops (id TEXT PRIMARY KEY NOT NULL, \
  kind TEXT NOT NULL CHECK (kind IN ('install','upgrade','downgrade','uninstall','base_set')), plan TEXT NOT NULL, \
  state TEXT NOT NULL CHECK (state IN ('planned','running','done','done_with_errors','failed','interrupted')), \
  error TEXT, backup TEXT, started_at INTEGER NOT NULL, ended_at INTEGER, \
  actor TEXT NOT NULL, step TEXT, \
  active INTEGER GENERATED ALWAYS AS (CASE WHEN state IN ('planned','running') THEN 1 END) VIRTUAL) STRICT; \
  CREATE UNIQUE INDEX IF NOT EXISTS _package_ops_one ON _package_ops (active);";

/// The step of an operation after its migration transaction committed (ruling 28).
const COMMITTED: &str = "committed";

/// The state of an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OpState {
    /// The plan is made; nothing runs yet.
    Planned,
    /// The operation runs.
    Running,
    /// The operation ended with no error.
    Done,
    /// The data change is committed, and a later step failed.
    DoneWithErrors,
    /// The operation ended before the commit, with an error.
    Failed,
    /// A stop of the server ended the operation before the commit.
    Interrupted,
}

impl OpState {
    /// The text of the state in the table.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            OpState::Planned => "planned",
            OpState::Running => "running",
            OpState::Done => "done",
            OpState::DoneWithErrors => "done_with_errors",
            OpState::Failed => "failed",
            OpState::Interrupted => "interrupted",
        }
    }

    fn parse(text: &str) -> Option<OpState> {
        [OpState::Planned, OpState::Running, OpState::Done, OpState::DoneWithErrors, OpState::Failed, OpState::Interrupted]
            .into_iter()
            .find(|state| state.as_str() == text)
    }

    fn is_active(self) -> bool {
        matches!(self, OpState::Planned | OpState::Running)
    }
}

/// One row of `_package_ops`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpRow {
    /// The id of the operation: a ULID.
    pub id: String,
    /// `install`, `upgrade`, `downgrade`, `uninstall` or `base_set`.
    pub kind: String,
    /// The plan of the operation.
    pub plan: serde_json::Value,
    /// The state.
    pub state: OpState,
    /// The error of a `failed`, `interrupted` or `done_with_errors` operation.
    pub error: Option<serde_json::Value>,
    /// The backup set that the operation made.
    pub backup: Option<serde_json::Value>,
    /// The start, in ms since the epoch (UTC).
    pub started_at: i64,
    /// The end, in ms since the epoch (UTC); `None` while the operation is active.
    pub ended_at: Option<i64>,
    /// Who asked for the operation.
    pub actor: String,
    /// The step that the operation reached.
    pub step: Option<String>,
}

fn refusal(code: &'static str, message: &str) -> WriteError {
    WriteError::Stored { code, message: message.to_string(), field: None, reason: None }
}

/// True for the failure of the unique index `_package_ops_one`: another operation is active.
fn is_one_active(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(failure, _) if failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE)
}

/// Starts the operation `id` in state `planned`, started at `now_ms`. The caller holds the write transaction.
///
/// # Errors
/// `operation_running` when another operation is `planned` or `running`; `storage` for another failure of SQLite.
pub fn op_begin_on(conn: &Connection, id: &str, kind: &str, plan: &serde_json::Value, actor: &str, now_ms: i64) -> Result<(), WriteError> {
    conn.execute(
        "INSERT INTO _package_ops (id, kind, plan, state, started_at, actor) VALUES (?1, ?2, ?3, 'planned', ?4, ?5)",
        params![id, kind, plan.to_string(), now_ms, actor],
    )
    .map(drop)
    .map_err(
        |error| if is_one_active(&error) { refusal("operation_running", "another package operation runs") } else { write_storage(error) },
    )
}

/// Sets the state and the step of the active operation `id`.
///
/// # Errors
/// `operation_bad_state` for a `state` that is an end state (an end goes only through [`op_end_on`]);
/// `operation_not_active` for an id that is unknown or ended; `storage` for a failure of SQLite.
pub fn op_set_on(conn: &Connection, id: &str, state: OpState, step: &str) -> Result<(), WriteError> {
    if !state.is_active() {
        return Err(bad_state());
    }
    let changed = conn
        .execute(
            "UPDATE _package_ops SET state = ?2, step = ?3 WHERE id = ?1 AND state IN ('planned', 'running')",
            params![id, state.as_str(), step],
        )
        .map_err(write_storage)?;
    if changed == 0 { Err(not_active()) } else { Ok(()) }
}

/// Stores the backup of the operation `id`.
///
/// # Errors
/// `operation_not_active` for an id that is unknown or ended; `storage` for a failure of SQLite.
pub fn op_backup_on(conn: &Connection, id: &str, backup: &serde_json::Value) -> Result<(), WriteError> {
    let changed = conn
        .execute("UPDATE _package_ops SET backup = ?2 WHERE id = ?1 AND state IN ('planned', 'running')", params![id, backup.to_string()])
        .map_err(write_storage)?;
    if changed == 0 { Err(not_active()) } else { Ok(()) }
}

/// Ends the active operation `id` with an end state (`done`, `done_with_errors`, `failed` or `interrupted`) at `now_ms`.
///
/// # Errors
/// `operation_bad_state` for a `state` that is `planned` or `running`; `operation_not_active` for an id that is unknown
/// or ended; `storage` for a failure of SQLite.
pub fn op_end_on(conn: &Connection, id: &str, state: OpState, error: Option<&serde_json::Value>, now_ms: i64) -> Result<(), WriteError> {
    if state.is_active() {
        return Err(bad_state());
    }
    let changed = conn
        .execute(
            "UPDATE _package_ops SET state = ?2, error = ?3, ended_at = ?4 WHERE id = ?1 AND state IN ('planned', 'running')",
            params![id, state.as_str(), error.map(ToString::to_string), now_ms],
        )
        .map_err(write_storage)?;
    if changed == 0 { Err(not_active()) } else { Ok(()) }
}

fn not_active() -> WriteError {
    refusal("operation_not_active", "no active package operation has this id")
}

fn bad_state() -> WriteError {
    refusal("operation_bad_state", "this state does not fit the call: `op_set` takes an active state, `op_end` an end state")
}

/// Ends each active operation, which a stop left (ruling 28): one at the step `committed` becomes `done_with_errors`
/// (`interrupted_after_commit`), the others `interrupted` with the step that they reached. Gives the ids. The caller holds
/// the lock of the data directory, so no live process owns an active row.
///
/// # Errors
/// `storage` for a failure of SQLite.
pub fn interrupt_ops_on(conn: &Connection, now_ms: i64) -> Result<Vec<String>, WriteError> {
    let active: Vec<(String, Option<String>)> = {
        let mut statement = conn
            .prepare("SELECT id, step FROM _package_ops WHERE state IN ('planned', 'running') ORDER BY rowid")
            .map_err(write_storage)?;
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(write_storage)?
            .collect::<rusqlite::Result<_>>()
            .map_err(write_storage)?
    };
    let mut ids = Vec::new();
    for (id, step) in active {
        if step.as_deref() == Some(COMMITTED) {
            op_end_on(conn, &id, OpState::DoneWithErrors, Some(&json!({ "code": "interrupted_after_commit" })), now_ms)?;
        } else {
            op_end_on(conn, &id, OpState::Interrupted, Some(&json!({ "code": "interrupted", "step": step })), now_ms)?;
        }
        ids.push(id);
    }
    Ok(ids)
}

/// The id of a new operation: a ULID of `now_ms` and 10 random bytes. The callers have no database (they work on a
/// connection of the data directory), so the count for a system with no random bytes starts at 1 for each call: an
/// operation record has a primary key, so two ids that are equal make the second begin fail and never join two records,
/// and the rule `operation_running` allows one operation at a time.
#[must_use]
pub fn new_op_id(now_ms: i64) -> String {
    crate::jobs::new_job_id(now_ms, None, &std::sync::atomic::AtomicU64::new(1))
}

/// One operation on a connection (a read-only one included), or `None` for an unknown id.
///
/// # Errors
/// The error of SQLite.
pub fn op_on(conn: &Connection, id: &str) -> rusqlite::Result<Option<OpRow>> {
    conn.query_row(
        "SELECT id, kind, plan, state, error, backup, started_at, ended_at, actor, step FROM _package_ops WHERE id = ?1",
        [id],
        row_of,
    )
    .optional()
}

/// The newest `limit` operations on a connection (a read-only one included), newest first.
///
/// # Errors
/// The error of SQLite.
pub fn ops_on(conn: &Connection, limit: u32) -> rusqlite::Result<Vec<OpRow>> {
    let mut statement = conn.prepare(
        "SELECT id, kind, plan, state, error, backup, started_at, ended_at, actor, step FROM _package_ops ORDER BY rowid DESC LIMIT ?1",
    )?;
    statement.query_map([limit], row_of)?.collect()
}

/// The largest page of operations.
pub const OPS_PAGE_MAX: u32 = 100;

/// A page of operations on a connection, newest start first, as [`ops_on`] gives them (ruling 19). `before` keeps only
/// the operations that started before the operation with that id. The page has 1 to [`OPS_PAGE_MAX`] rows (`limit`).
/// The second value is the `before` of the next page, or `None` on the last page. The order is the rowid: an id (a
/// ULID) does not keep the order of the starts.
///
/// # Errors
/// The error of SQLite.
pub fn ops_page_on(conn: &Connection, before: Option<&str>, limit: u32) -> rusqlite::Result<(Vec<OpRow>, Option<String>)> {
    let limit = limit.clamp(1, OPS_PAGE_MAX);
    // One row more than the page tells if a next page exists.
    let mut rows: Vec<OpRow> = conn
        .prepare(
            "SELECT id, kind, plan, state, error, backup, started_at, ended_at, actor, step FROM _package_ops \
             WHERE (?1 IS NULL OR rowid < (SELECT rowid FROM _package_ops WHERE id = ?1)) ORDER BY rowid DESC LIMIT ?2",
        )?
        .query_map(params![before, limit + 1], row_of)?
        .collect::<rusqlite::Result<_>>()?;
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let more = rows.len() > limit;
    rows.truncate(limit);
    let next = if more { rows.last().map(|row| row.id.clone()) } else { None };
    Ok((rows, next))
}

fn conversion(index: usize, cause: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, cause.into())
}

fn json_of(index: usize, text: &str) -> rusqlite::Result<serde_json::Value> {
    ferrobase_json::from_str(text).map_err(|error| conversion(index, error))
}

fn row_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<OpRow> {
    let state: String = row.get(3)?;
    let error: Option<String> = row.get(4)?;
    let backup: Option<String> = row.get(5)?;
    Ok(OpRow {
        id: row.get(0)?,
        kind: row.get(1)?,
        plan: json_of(2, &row.get::<_, String>(2)?)?,
        state: OpState::parse(&state).ok_or_else(|| conversion(3, format!("unknown operation state {state:?}")))?,
        error: error.map(|text| json_of(4, &text)).transpose()?,
        backup: backup.map(|text| json_of(5, &text)).transpose()?,
        started_at: row.get(6)?,
        ended_at: row.get(7)?,
        actor: row.get(8)?,
        step: row.get(9)?,
    })
}

impl Database {
    /// Starts an operation of `kind` with `plan`, in state `planned`, and gives its id (a ULID).
    ///
    /// # Errors
    /// `operation_running` when another operation is `planned` or `running`.
    pub fn op_begin(&self, kind: &str, plan: &serde_json::Value, actor: &str) -> Result<String, WriteError> {
        let now_ms = self.now_ms();
        let (id, kind, plan, actor) =
            (crate::jobs::new_job_id(now_ms, None, &self.next_job), kind.to_string(), plan.clone(), actor.to_string());
        let (_, id) = self.system_write(Vec::new(), move |tx| op_begin_on(tx, &id, &kind, &plan, &actor, now_ms).map(|()| id))?;
        Ok(id)
    }

    /// Sets the state and the step of the active operation `id`.
    ///
    /// # Errors
    /// `operation_not_active` or `storage`.
    pub fn op_set(&self, id: &str, state: OpState, step: &str) -> Result<(), WriteError> {
        let (id, step) = (id.to_string(), step.to_string());
        self.system_write(Vec::new(), move |tx| op_set_on(tx, &id, state, &step))?;
        Ok(())
    }

    /// Stores the backup of the active operation `id`.
    ///
    /// # Errors
    /// `operation_not_active` or `storage`.
    pub fn op_backup(&self, id: &str, backup: &serde_json::Value) -> Result<(), WriteError> {
        let (id, backup) = (id.to_string(), backup.clone());
        self.system_write(Vec::new(), move |tx| op_backup_on(tx, &id, &backup))?;
        Ok(())
    }

    /// Ends the active operation `id` with an end state.
    ///
    /// # Errors
    /// `operation_not_active` or `storage`.
    pub fn op_end(&self, id: &str, state: OpState, error: Option<&serde_json::Value>) -> Result<(), WriteError> {
        let (id, error) = (id.to_string(), error.cloned());
        let now_ms = self.now_ms();
        self.system_write(Vec::new(), move |tx| op_end_on(tx, &id, state, error.as_ref(), now_ms))?;
        Ok(())
    }

    /// One operation, or `None` for an unknown id.
    ///
    /// # Errors
    /// `QueryError` of SQLite.
    pub fn op(&self, id: &str) -> Result<Option<OpRow>, QueryError> {
        self.with_reader(|conn| {
            conn.query_row(
                "SELECT id, kind, plan, state, error, backup, started_at, ended_at, actor, step FROM _package_ops WHERE id = ?1",
                [id],
                row_of,
            )
            .optional()
            .map_err(crate::database::storage)
        })
    }

    /// The newest `limit` operations, newest first.
    ///
    /// # Errors
    /// `QueryError` of SQLite.
    pub fn ops(&self, limit: u32) -> Result<Vec<OpRow>, QueryError> {
        self.with_reader(|conn| {
            let mut statement = conn
                .prepare(
                    "SELECT id, kind, plan, state, error, backup, started_at, ended_at, actor, step FROM _package_ops \
                     ORDER BY rowid DESC LIMIT ?1",
                )
                .map_err(crate::database::storage)?;
            statement
                .query_map([limit], row_of)
                .map_err(crate::database::storage)?
                .collect::<rusqlite::Result<_>>()
                .map_err(crate::database::storage)
        })
    }

    /// A page of operations; see [`ops_page_on`].
    ///
    /// # Errors
    /// `QueryError` of SQLite.
    pub fn ops_page(&self, before: Option<&str>, limit: u32) -> Result<(Vec<OpRow>, Option<String>), QueryError> {
        self.with_reader(|conn| ops_page_on(conn, before, limit).map_err(crate::database::storage))
    }

    /// Ends each operation that a stop left `planned` or `running` (ruling 28); gives their ids. The start of a server
    /// calls it before it takes a new operation.
    ///
    /// # Errors
    /// `WriteError` of the writer.
    pub fn interrupt_ops(&self) -> Result<Vec<String>, WriteError> {
        let now_ms = self.now_ms();
        let (_, ids) = self.system_write(Vec::new(), move |tx| interrupt_ops_on(tx, now_ms))?;
        Ok(ids)
    }
}
