//! The seat rule of the binary (gap G62, task T4): the code source of the seat check that the database holds, and the mark
//! in `_meta` that tells the direct CLI (no server) that the server code of the data directory has a seat rule.
//!
//! The source of a backend is its own pool (`finish_backend`); `serve` replaces it with the hub's server code
//! (`LiveCode`), which follows each generation. Both hold the code weakly: the pool holds the database.
//!
//! A write with a session of its own (a client write, a write of a hook's or a job's `db`) checks the seat on that session,
//! so on the code of its own generation. Only a write with no session (an auth path, a package write, a seed) takes the
//! seat session from the source, and so from the current generation at the time of the write. After a code swap that
//! can be a later generation than the one that served the request that caused the write. That is safe: the rule reads no
//! data and writes nothing (its requests are refused), the counts come from the write's own transaction, the `users`
//! table is the core's in each generation, and the newest code holds the rule that is in force. A gone server is busy:
//! the write is refused (`seat_check_failed`), never let through.
use std::{
    path::Path,
    sync::{Arc, Weak},
};

use ferrobase_data::{Busy, Database, HookSession, Op, Row, SeatCodeSource, ServerCode, User, WriteError};
use ferrobase_js::Pool;

use crate::live::Live;

/// The text of the one line that the direct CLI prints before a seat-granting op when the server code has a seat rule.
pub(crate) const NOT_CHECKED: &str = "seat rule not checked: server not running";

/// The seat code of a backend's own pool, held weakly. A gone pool is busy.
struct PoolSeatCode(Weak<Pool>);

impl ServerCode for PoolSeatCode {
    fn session(&self, ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy> {
        match self.0.upgrade() {
            Some(pool) => pool.session(ops),
            None => Err(Busy),
        }
    }

    fn guard(
        &self,
        session: &mut dyn HookSession,
        user: &User,
        origin: &ferrobase_data::Origin,
        ops: &[Op],
        old: &[Option<Row>],
    ) -> Result<(), WriteError> {
        match self.0.upgrade() {
            Some(pool) => pool.guard(session, user, origin, ops, old),
            None => Err(WriteError::Busy),
        }
    }

    fn seat_session(&self) -> Result<Option<Box<dyn HookSession>>, Busy> {
        match self.0.upgrade() {
            Some(pool) => pool.seat_session(),
            None => Err(Busy),
        }
    }

    fn offboard_session(&self) -> Result<Option<Box<dyn HookSession>>, Busy> {
        match self.0.upgrade() {
            Some(pool) => pool.offboard_session(),
            None => Err(Busy),
        }
    }
}

/// The server code of a backend's own pool, held weakly: a gone pool is busy. The offboard source of the backend uses it
/// until `serve` sets the live code.
pub(crate) fn weak_pool_code(pool: &Arc<Pool>) -> Arc<dyn ServerCode> {
    Arc::new(PoolSeatCode(Arc::downgrade(pool)))
}

/// The source that always gives `code`. `code` must hold the pool weakly.
fn source_of(code: Arc<dyn ServerCode>) -> SeatCodeSource {
    Arc::new(move || Some(code.clone()))
}

/// Attaches the pool of a backend as the seat code source of `database` (it replaces the one before), and writes the mark
/// of its seat rule.
pub(crate) fn attach_pool(database: &Database, pool: &Arc<Pool>) {
    database.attach_seat_code(source_of(Arc::new(PoolSeatCode(Arc::downgrade(pool)))));
    mark(database, has_seat_rule(pool));
}

/// Replaces the seat code source of `database` with the hub's server code of `serve` (`LiveCode`), and keeps the mark of
/// the seat rule current: a task writes it again after each replacement of the generation (an operation, a reload, a
/// grant change). The task ends when the live value drops.
pub(crate) fn attach_live(database: &Arc<Database>, code: Arc<dyn ServerCode>, live: &Arc<Live>) {
    database.attach_seat_code(source_of(code));
    let mut replaced = live.replaced();
    let (live, database) = (Arc::downgrade(live), Arc::downgrade(database));
    ferrobase_log::spawn(async move {
        while replaced.changed().await.is_ok() {
            let Some(declared) = live.upgrade().map(|live| has_seat_rule(&live.current().pool)) else { return };
            let database = database.clone();
            // The write waits for the writer thread: it runs on the blocking pool.
            let written = ferrobase_log::spawn_blocking(move || {
                if let Some(database) = database.upgrade() {
                    mark(&database, declared);
                }
            });
            if written.await.is_err() {
                return;
            }
        }
    });
}

/// Writes the mark of the seat rule of the current generation of `live`, at the stop of `serve` (after its package
/// operations ended, before the database closes): the direct CLI after this stop reads the rule of the last code that
/// ran, also when the task of [`attach_live`] had no turn after the last replacement.
pub(crate) async fn mark_live(database: &Arc<Database>, live: &Live) {
    let declared = has_seat_rule(&live.current().pool);
    let database = database.clone();
    if ferrobase_log::spawn_blocking(move || mark(&database, declared)).await.is_err() {
        tracing::warn!("the mark of the seat rule was not written at the stop");
    }
}

/// True when the current generation of `pool` registered a seat rule (`hooks.beforeSeat`).
fn has_seat_rule(pool: &Pool) -> bool {
    !pool.registrations().hooks.seat.is_empty()
}

/// Writes the mark `seat_rule` of `_meta` (1) when `declared`, else removes it. A write that changes nothing changes no
/// page. The mark only feeds a warning of the direct CLI, so a failure is logged and the start goes on.
fn mark(database: &Database, declared: bool) {
    let written = database.with_writer(move |conn| {
        if declared {
            conn.execute("INSERT INTO _meta (key, value) VALUES ('seat_rule', 1) ON CONFLICT (key) DO NOTHING", [])
        } else {
            conn.execute("DELETE FROM _meta WHERE key = 'seat_rule'", [])
        }
    });
    let failure = match written {
        Ok(Ok(_)) => return,
        Ok(Err(error)) => error.to_string(),
        Err(error) => error.to_string(),
    };
    tracing::warn!(error = %failure, "the mark of the seat rule was not written; the direct CLI may not warn that it does not check it");
}

/// True when the database of `data` has the mark of a seat rule: the last server of the data directory ran server code
/// with `hooks.beforeSeat`. A missing database or `_meta` row is false. It reads with a read-only connection and starts no
/// JS pool. A new build that adds a seat rule is seen after its first start.
pub(crate) fn marked(data: &Path) -> anyhow::Result<bool> {
    let Some(conn) = crate::operation::record::read_only(data)? else { return Ok(false) };
    if !crate::operation::record::has_table(&conn, "_meta")? {
        return Ok(false);
    }
    let found: Option<i64> =
        rusqlite::OptionalExtension::optional(conn.query_row("SELECT value FROM _meta WHERE key = 'seat_rule'", [], |row| row.get(0)))?;
    Ok(found == Some(1))
}
