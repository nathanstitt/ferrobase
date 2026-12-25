//! The record of seeding (plan 4d, rulings 25 to 27): which rows a seed wrote (`_seeded`) and the runs of each
//! environment (`_seed_runs`). Both are core tables that the open makes. Raw SQL of server code refuses each `_` table, so
//! only the writer's seed requests and the binary's seed run reach them. Each statement here is a static text with bound
//! values.
use rusqlite::{Connection, OptionalExtension, params};

use crate::{
    authority::Authority,
    database::{Database, Op, WriteError, write_storage},
    names::{CollectionName, RowId},
};

/// The DDL of `_seeded` and `_seed_runs` (ruling 25), run by `Database::open` as `PACKAGES_DDL` is. **\[hard\]**
pub const SEEDED_DDL: &str = "CREATE TABLE IF NOT EXISTS _seeded (
    package TEXT NOT NULL,
    env TEXT NOT NULL,
    collection TEXT NOT NULL,
    id TEXT NOT NULL,
    run INTEGER NOT NULL,
    PRIMARY KEY (package, env, collection, id)
) STRICT;
CREATE TABLE IF NOT EXISTS _seed_runs (
    env TEXT NOT NULL,
    run INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('running', 'done', 'failed')),
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    error TEXT,
    PRIMARY KEY (env, run)
) STRICT;";

/// One row of `_seed_runs`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SeedRunRow {
    /// The environment of the run.
    pub env: String,
    /// The number of the run in its environment.
    pub run: i64,
    /// `running`, `done` or `failed`.
    pub state: String,
    /// The time of the start, in ms since the epoch (UTC), on the writer's clock.
    pub started_at: i64,
    /// The time of the end, in ms since the epoch (UTC); `None` while the run is `running`.
    pub ended_at: Option<i64>,
    /// The error text of a `failed` run.
    pub error: Option<String>,
}

/// One seeded row: (package, collection, id). The collection is its address (`demo/notes`, or `users` for core).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SeededRow {
    /// The package whose seed wrote the row.
    pub package: String,
    /// The address of the collection.
    pub collection: String,
    /// The id of the row.
    pub id: String,
}

/// What `Database::clean_seeded` did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CleanReport {
    /// The count of the rows that it deleted (a row that was already gone is not counted).
    pub deleted: usize,
    /// Each row that it kept, with its reason: the delete was refused (a `restrict` relation points to it), or its
    /// collection is not in the schema any more. The row keeps its `_seeded` mark.
    pub kept: Vec<(SeededRow, String)>,
    /// The count of the rows that it did not delete because (package, env) has no mark on them: a row of a user, or of another
    /// environment. Nothing of them changed.
    pub skipped: usize,
}

/// The most rows of one clean-up transaction (ruling 44).
pub(crate) const CLEAN_CHUNK: usize = 500;

/// Whether (`package`, `env`) owns the row `collection`/`id`.
pub(crate) fn owned_on(conn: &Connection, package: &str, env: &str, collection: &str, id: &str) -> rusqlite::Result<bool> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM _seeded WHERE package = ?1 AND env = ?2 AND collection = ?3 AND id = ?4",
            params![package, env, collection, id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// Marks the row as written by the run `run` of (`package`, `env`).
pub(crate) fn mark_on(conn: &Connection, package: &str, env: &str, collection: &str, id: &str, run: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO _seeded (package, env, collection, id, run) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (package, env, collection, id) DO UPDATE SET run = excluded.run",
        params![package, env, collection, id, run],
    )?;
    Ok(())
}

/// Removes the mark of the row; whether there was one.
pub(crate) fn unmark_on(conn: &Connection, package: &str, env: &str, collection: &str, id: &str) -> rusqlite::Result<bool> {
    let removed = conn.execute(
        "DELETE FROM _seeded WHERE package = ?1 AND env = ?2 AND collection = ?3 AND id = ?4",
        params![package, env, collection, id],
    )?;
    Ok(removed > 0)
}

/// Starts the next run of `env` (ruling 57): each `running` run of `env` becomes `failed` with the error `interrupted`.
pub(crate) fn begin_run_on(conn: &Connection, env: &str, now_ms: i64) -> rusqlite::Result<i64> {
    conn.execute(
        "UPDATE _seed_runs SET state = 'failed', ended_at = ?2, error = 'interrupted' WHERE env = ?1 AND state = 'running'",
        params![env, now_ms],
    )?;
    let next: i64 = conn.query_row("SELECT COALESCE(MAX(run), 0) + 1 FROM _seed_runs WHERE env = ?1", params![env], |row| row.get(0))?;
    conn.execute("INSERT INTO _seed_runs (env, run, state, started_at) VALUES (?1, ?2, 'running', ?3)", params![env, next, now_ms])?;
    Ok(next)
}

/// Ends the run: `done`, or `failed` with the error text. Only a `running` run ends: an unknown run, and a run that ended
/// already (a `failed` or `interrupted` run is never set back to `done`), is `QueryReturnedNoRows`.
pub(crate) fn end_run_on(conn: &Connection, env: &str, run: i64, error: Option<&str>, now_ms: i64) -> rusqlite::Result<()> {
    let state = if error.is_some() { "failed" } else { "done" };
    let changed = conn.execute(
        "UPDATE _seed_runs SET state = ?3, ended_at = ?4, error = ?5 WHERE env = ?1 AND run = ?2 AND state = 'running'",
        params![env, run, state, now_ms, error],
    )?;
    if changed == 0 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
}

/// The rows of (`package`, `env`) whose run is below `run`, in id order.
pub(crate) fn stale_on(conn: &Connection, package: &str, env: &str, run: i64) -> rusqlite::Result<Vec<SeededRow>> {
    let mut statement =
        conn.prepare("SELECT collection, id FROM _seeded WHERE package = ?1 AND env = ?2 AND run < ?3 ORDER BY id, collection")?;
    statement
        .query_map(params![package, env, run], |row| {
            Ok(SeededRow { package: package.to_string(), collection: row.get(0)?, id: row.get(1)? })
        })?
        .collect()
}

/// The (package, env) pairs that have the row in `_seeded`, in order.
pub(crate) fn owners_on(conn: &Connection, collection: &str, id: &str) -> rusqlite::Result<Vec<(String, String)>> {
    let mut statement = conn.prepare("SELECT package, env FROM _seeded WHERE collection = ?1 AND id = ?2 ORDER BY package, env")?;
    statement.query_map(params![collection, id], |row| Ok((row.get(0)?, row.get(1)?)))?.collect()
}

/// Each run, by environment, newest run of an environment first.
pub(crate) fn runs_on(conn: &Connection) -> rusqlite::Result<Vec<SeedRunRow>> {
    let mut statement = conn.prepare("SELECT env, run, state, started_at, ended_at, error FROM _seed_runs ORDER BY env, run DESC")?;
    statement
        .query_map([], |row| {
            Ok(SeedRunRow {
                env: row.get(0)?,
                run: row.get(1)?,
                state: row.get(2)?,
                started_at: row.get(3)?,
                ended_at: row.get(4)?,
                error: row.get(5)?,
            })
        })?
        .collect()
}

/// What the clean-up does with one stale row.
enum Plan {
    /// The row exists: delete it and its mark.
    Delete(CollectionName),
    /// The row is already gone: remove its mark only.
    Gone,
    /// Keep the row and its mark, for this reason.
    Keep(String),
    /// A row of a core collection: the caller removes it through the auth operations, so the clean-up leaves it.
    Skip,
}

fn plan_of(db: &Database, row: &SeededRow) -> Result<Plan, WriteError> {
    let collection = match CollectionName::parse(&row.collection) {
        Ok(collection) => collection,
        Err(cause) => return Ok(Plan::Keep(format!("the collection {} is not an address: {cause}", row.collection))),
    };
    if collection.package().is_none() {
        return Ok(Plan::Skip);
    }
    if !db.schema().collections.contains_key(&collection) {
        return Ok(Plan::Keep(format!("the schema has no collection {}", row.collection)));
    }
    match db.get_record(&Authority::Full, &collection, &RowId::from(row.id.clone())) {
        Ok(Some(_)) => Ok(Plan::Delete(collection)),
        Ok(None) => Ok(Plan::Gone),
        Err(cause) => Err(write_storage(cause)),
    }
}

/// One system write: `ops`, and the removal of the marks of `marks` in the same transaction. With `strict`, a row with no
/// mark of (package, env) in this transaction is `Forbidden` and the whole write rolls back: a delete of a row that no seed
/// of this environment wrote never commits (the plan was made outside the transaction, so it is checked again here).
fn write_unmarking(db: &Database, env: &str, ops: Vec<Op>, marks: Vec<SeededRow>, strict: bool) -> Result<(), WriteError> {
    let env = env.to_string();
    db.system_write(ops, move |tx| {
        for row in &marks {
            let marked = unmark_on(tx, &row.package, &env, &row.collection, &row.id).map_err(write_storage)?;
            if strict && !marked {
                return Err(WriteError::Forbidden);
            }
        }
        Ok(())
    })
    .map(|_| ())
}

/// `Database::clean_seeded`: one chunk after the other.
pub(crate) fn clean(db: &Database, env: &str, rows: &[SeededRow]) -> Result<CleanReport, WriteError> {
    let mut report = CleanReport::default();
    for chunk in rows.chunks(CLEAN_CHUNK) {
        clean_chunk(db, env, chunk, &mut report)?;
    }
    // The order of the list does not depend on which rows went by themselves.
    report.kept.sort();
    Ok(report)
}

/// The deletes of one chunk are one transaction. When the transaction fails (a `restrict` relation, a row that a cascade of
/// an earlier row of the chunk deleted), each row of the chunk goes by itself, so that one refusal does not keep the others.
fn clean_chunk(db: &Database, env: &str, chunk: &[SeededRow], report: &mut CleanReport) -> Result<(), WriteError> {
    let mut doomed: Vec<(&SeededRow, CollectionName)> = Vec::new();
    let mut gone: Vec<SeededRow> = Vec::new();
    for row in chunk {
        match plan_of(db, row)? {
            Plan::Delete(collection) => doomed.push((row, collection)),
            Plan::Gone => gone.push(row.clone()),
            Plan::Keep(reason) => report.kept.push((row.clone(), reason)),
            Plan::Skip => {}
        }
    }
    let delete =
        |row: &SeededRow, collection: &CollectionName| Op::Delete { collection: collection.clone(), id: RowId::from(row.id.clone()) };
    let ops: Vec<Op> = doomed.iter().map(|(row, collection)| delete(row, collection)).collect();
    let marks: Vec<SeededRow> = doomed.iter().map(|(row, _)| (*row).clone()).chain(gone.iter().cloned()).collect();
    if write_unmarking(db, env, ops, marks, true).is_ok() {
        report.deleted += doomed.len();
        return Ok(());
    }
    for (row, collection) in &doomed {
        match write_unmarking(db, env, vec![delete(row, collection)], vec![(*row).clone()], true) {
            Ok(()) => report.deleted += 1,
            Err(WriteError::Forbidden) => report.skipped += 1,
            Err(refusal @ WriteError::Referenced { .. }) => report.kept.push(((*row).clone(), refusal.to_string())),
            // A cascade of an earlier row of the chunk deleted it: only its mark is left.
            Err(WriteError::NotFound { .. }) => write_unmarking(db, env, Vec::new(), vec![(*row).clone()], false)?,
            Err(error) => return Err(error),
        }
    }
    if !gone.is_empty() {
        write_unmarking(db, env, Vec::new(), gone, false)?;
    }
    Ok(())
}
