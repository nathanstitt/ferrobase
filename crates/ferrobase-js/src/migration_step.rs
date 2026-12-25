//! The data step of a migration (ruling 2 of part 3b): the TypeScript file `NNNN_<name>.data.ts` beside a SQL migration. The
//! migration runner calls it right after the SQL of its migration, on the connection of the migration transaction.
//!
//! A step has `sql` only. Its `sql` goes to the raw layer of the authorizer (no DDL, no `_` table, no `PRAGMA`) and writes
//! as the migration SQL does: no change capture, no `_seq` stamp. A record request would check the current schema, which
//! the migration does not have yet, so it is refused.
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrobase_data::{DbError, HookError, HookSession, HookTimer, TimeoutKind, TriggerMap, TxReply, TxRequest, TxServer, run_unstamped};
use ferrobase_migrate::{DataStep, Direction};
use rusqlite::Connection;

use crate::{CallTarget, Pool};

/// The `DataStep` of a pool: it takes a lease, calls the step, and serves only `TxRequest::Sql` on the migration
/// connection; each other request gets `unavailable_here`.
pub struct PoolDataSteps {
    /// The pool of the start. Its bundle holds the steps (`Registrations::migration_steps`).
    pub pool: Arc<Pool>,
    /// The longest time of one call of a step, `up` or `down` (`--migration-step-limit-ms`).
    pub limit: Duration,
}

/// The key of a step in the registrations: `<package>/<file stem>`.
fn key_of(package: &ferrobase_data::PackageName, migration: &str) -> String {
    format!("{package}/{migration}")
}

impl DataStep for PoolDataSteps {
    fn run(
        &mut self,
        conn: &Connection,
        package: &ferrobase_data::PackageName,
        migration: &str,
        direction: Direction,
    ) -> Result<(), String> {
        let key = key_of(package, migration);
        let registrations = self.pool.registrations();
        let Some(&(up, down)) = registrations.migration_steps.get(&key) else {
            return Err(format!("the server code has no data step {key}: the bundle of the build does not register it"));
        };
        let index = match direction {
            Direction::Up => up,
            Direction::Down => down.ok_or_else(|| format!("the data step {key} has no `down` function"))?,
        };
        call_step(&self.pool, conn, package, migration, index, self.limit)
    }

    fn has_down(&self, package: &ferrobase_data::PackageName, migration: &str) -> bool {
        self.pool.registrations().migration_steps.get(&key_of(package, migration)).is_some_and(|(_, down)| down.is_some())
    }

    /// The stored module of the step, from the bundle of the pool: `None` when the step has no `down`, and also when the
    /// bundle has no module for it (the runner then fails the `up` of the file: it must not store a `down` that it cannot
    /// run).
    fn down_code(&self, package: &ferrobase_data::PackageName, migration: &str) -> Option<String> {
        self.pool.step_down_module(&key_of(package, migration)).map(|code| code.to_string())
    }

    fn run_stored(&mut self, conn: &Connection, package: &ferrobase_data::PackageName, migration: &str, code: &str) -> Result<(), String> {
        self.pool.run_stored_step(conn, package, &key_of(package, migration), code, self.limit)
    }
}

/// Calls the function `index` of the step `migration` of `package` in one runtime that `pool` leases, with the statements of
/// the step served on `conn`, within `limit`.
pub(crate) fn call_step(
    pool: &Arc<Pool>,
    conn: &Connection,
    package: &ferrobase_data::PackageName,
    migration: &str,
    index: usize,
    limit: Duration,
) -> Result<(), String> {
    let mut lease = pool.lease().map_err(|busy| format!("no runtime of server code is free for the data step: {busy:?}"))?;
    let input = serde_json::json!({ "package": package.as_str(), "migration": migration }).to_string();
    let deadline = lease.deadline_after(limit);
    let mut server = StepServer { conn, deadline, timer: lease.timer(), timed_out: false, triggers: TriggerMap::default() };
    let result = lease.call_target(CallTarget::MigrationStep { index }, input, &mut server, deadline);
    // A statement that the limit stopped fails the step even when the step caught the error and went on.
    if server.timed_out {
        return Err(failure_text(&HookError::Timeout(TimeoutKind::Wall), limit));
    }
    match result {
        Ok(_) => Ok(()),
        Err(error) => Err(failure_text(&error, limit)),
    }
}

/// The message of a failed step: the mapped throw, or the limit that ended it.
fn failure_text(error: &HookError, limit: Duration) -> String {
    match error {
        HookError::Timeout(_) => {
            format!("the step ran longer than its limit of {} ms (--migration-step-limit-ms) and was stopped", limit.as_millis())
        }
        HookError::OutOfMemory => "the step ran out of memory (the limit of a runtime of server code)".to_string(),
        HookError::Threw { message, stack } if stack.is_empty() => message.clone(),
        HookError::Threw { message, stack } => format!("{message}\n{stack}"),
        HookError::Failed(message) | HookError::InvalidRow { message, .. } | HookError::Rejected { message, .. } => message.clone(),
        HookError::Denied => "the step was denied".to_string(),
        HookError::RowTooLarge { .. } => "a row of the step is larger than the store limit".to_string(),
    }
}

/// Serves the requests of a step on the connection of the migration.
struct StepServer<'c> {
    conn: &'c Connection,
    /// The end of the whole call of the step, on the clock of `timer`: each statement stops at it.
    deadline: Instant,
    timer: Arc<dyn HookTimer>,
    /// A statement was stopped by the limit.
    timed_out: bool,
    /// The triggers of the database as the statements of the step last read them on `conn`.
    triggers: TriggerMap,
}

impl TxServer for StepServer<'_> {
    fn serve(&mut self, request: TxRequest, _session: &mut dyn HookSession) -> TxReply {
        match request {
            TxRequest::Sql { text, params, scope } => {
                let scope = scope.as_ref().map(|scope| (scope, &self.triggers));
                match run_unstamped(self.conn, &text, &params, self.deadline, &self.timer, scope) {
                    Ok(rows) => TxReply::SqlRows(rows),
                    Err(error) => {
                        self.timed_out |= error.code == "hook_timeout";
                        TxReply::Failed(error)
                    }
                }
            }
            _ => TxReply::Failed(DbError {
                code: "unavailable_here",
                message: "a data step has only sql: the record API checks the current schema, which this migration does not have yet"
                    .to_string(),
                field: None,
                reason: None,
            }),
        }
    }
}
