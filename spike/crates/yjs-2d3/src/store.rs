//! The spike store of S1-S4 and S6: the four tables of spec section 10.2 (the exact DDL) on the real writer of
//! `ferrobase-data`, through its public API only.
//!
//! - The DDL (and, in S6, the `synchronous` pragma) runs through `Database::with_writer`, which adds a marker
//!   transaction before and an end transaction after its closure (prep note E7), so no measured write uses it.
//! - Every write is one `Database::system_write` with no op and the SQL in the `also` closure: one SQLite transaction,
//!   no commit sequence and no `on_commit`, because only `_` tables change (fact B1).
//! - The append is the prototype of ruling 13: one call takes the batches of many documents and commits them in one
//!   transaction; for each it checks `expect_seq` inside the transaction (checklist row 5), inserts one
//!   `_yjs_updates` row and advances `seq`, `log_bytes`, `log_rows`. A refused batch leaves no row; the others commit.
//!   It has no rights check of a sender (checklist row 8): nothing here goes into production code.
//! - Compaction writes the checkpoint, prunes the log at or below its seq, and sets the counters, in one transaction.
//!
//! Every statement is constant text with bound values. `Steps` is the step hook of S1: a child process sends SIGKILL
//! to itself at its k-th counted step, also inside a transaction (on the writer thread).
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use ferrobase_data::{Database, WriteError};
use rusqlite::{OptionalExtension as _, params};

/// The four tables, exactly as spec section 10.2 gives them.
pub const DDL: &str = r"
CREATE TABLE IF NOT EXISTS _yjs_documents (
    id TEXT PRIMARY KEY,                    -- ULID, the value of the field
    collection TEXT NOT NULL,               -- '<package>/<collection>'
    record TEXT NOT NULL,
    field TEXT NOT NULL,
    seq INTEGER NOT NULL DEFAULT 0,         -- the document sequence
    checkpoint_seq INTEGER NOT NULL DEFAULT 0,
    log_bytes INTEGER NOT NULL DEFAULT 0,   -- bytes of _yjs_updates after checkpoint_seq
    log_rows INTEGER NOT NULL DEFAULT 0,
    text_seq INTEGER NOT NULL DEFAULT 0,    -- the seq that the derived text holds
    notified_seq INTEGER NOT NULL DEFAULT 0, -- the seq up to which the after-append trigger ran (section 15.3)
    created_at INTEGER NOT NULL,
    UNIQUE (collection, record, field)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS _yjs_updates (
    document TEXT NOT NULL,
    seq INTEGER NOT NULL,
    data BLOB NOT NULL,                     -- the updates of one batch, merged with yrs merge_updates_v1
    PRIMARY KEY (document, seq)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS _yjs_checkpoints (
    document TEXT PRIMARY KEY,
    seq INTEGER NOT NULL,                   -- the last seq that the state covers
    state BLOB NOT NULL,                    -- encode_state_as_update_v1 of the document
    created_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS _yjs_versions (
    id TEXT PRIMARY KEY,
    document TEXT NOT NULL,
    seq INTEGER NOT NULL,
    state BLOB NOT NULL,                    -- a full encoded state, never a yrs Snapshot (record 9.1)
    kind TEXT NOT NULL CHECK (kind IN ('manual', 'auto', 'before_apply', 'before_restore')),
    label TEXT,
    created_by TEXT,
    created_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
";

/// The step hook of S1. `kill_at` 0: no kill.
pub struct Steps {
    count: AtomicU64,
    kill_at: u64,
}

impl Steps {
    pub fn new(kill_at: u64) -> Arc<Steps> {
        Arc::new(Steps { count: AtomicU64::new(0), kill_at })
    }

    /// One counted step: at the k-th, SIGKILL to this process. A kill leaves the files as a crash of the process does.
    pub fn step(&self) {
        let n = self.count.fetch_add(1, Ordering::SeqCst) + 1;
        if n == self.kill_at {
            let _ = nix::sys::signal::kill(nix::unistd::Pid::this(), nix::sys::signal::Signal::SIGKILL);
            // The signal ends the process; no statement of this thread runs after it.
            loop {
                std::thread::park();
            }
        }
    }

    pub fn count(&self) -> u64 {
        self.count.load(Ordering::SeqCst)
    }
}

fn step(steps: Option<&Arc<Steps>>) {
    if let Some(steps) = steps {
        steps.step();
    }
}

fn storage(error: rusqlite::Error) -> WriteError {
    WriteError::Storage(error.to_string())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn len_i64(bytes: &[u8]) -> i64 {
    i64::try_from(bytes.len()).unwrap_or(i64::MAX)
}

/// Makes the four tables (through `with_writer`: DDL only).
pub fn create_tables(db: &Database) -> Result<(), String> {
    db.with_writer(|conn| conn.execute_batch(DDL)).map_err(|e| format!("writer: {e}"))?.map_err(|e| format!("DDL: {e}"))
}

/// One `_yjs_documents` row.
pub fn create_document(db: &Database, id: &str, record: &str) -> Result<(), String> {
    let (id, record) = (id.to_string(), record.to_string());
    db.system_write(Vec::new(), move |tx| {
        tx.execute(
            "INSERT INTO _yjs_documents (id, collection, record, field, created_at) VALUES (?1, 'spike/docs', ?2, 'body', ?3)",
            params![id, record, now_ms()],
        )
        .map_err(storage)
    })
    .map(|_| ())
    .map_err(|e| format!("create document: {e}"))
}

/// One batch of one document for the append transaction.
#[derive(Debug, Clone)]
pub struct Batch {
    pub document: String,
    pub data: Vec<u8>,
    /// `Some(s)`: the batch commits only when the document's `seq` is `s` in the transaction (`yjs.apply` with
    /// `expectSeq`).
    pub expect_seq: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appended {
    /// Committed with this document sequence.
    Committed(i64),
    /// `expect_seq` was not the document's `seq` (given): no row.
    Stale(i64),
    /// No `_yjs_documents` row: no row.
    Gone,
}

/// The append transaction of ruling 13: all `batches` in one transaction, in order.
pub fn append(db: &Database, batches: Vec<Batch>, steps: Option<Arc<Steps>>) -> Result<Vec<Appended>, String> {
    append_timed(db, batches, steps).map(|(results, _)| results)
}

/// The times of one append transaction (S4): the call of `system_write`, the start of the SQL on the writer thread of
/// `ferrobase-data` (before it: the wait behind the other writes of that thread, the row and search writes), the end
/// of the SQL, and the return (after the SQL: the commit, with the WAL write and any WAL checkpoint).
#[derive(Debug, Clone, Copy)]
pub struct AppendTimes {
    pub called: Instant,
    pub began: Instant,
    pub sql_done: Instant,
    pub returned: Instant,
}

/// [`append`] with the times of its phases.
pub fn append_timed(db: &Database, batches: Vec<Batch>, steps: Option<Arc<Steps>>) -> Result<(Vec<Appended>, AppendTimes), String> {
    let called = Instant::now();
    db.system_write(Vec::new(), move |tx| {
        let began = Instant::now();
        let mut results = Vec::with_capacity(batches.len());
        for batch in batches {
            let seq: Option<i64> = tx
                .prepare_cached("SELECT seq FROM _yjs_documents WHERE id = ?1")
                .and_then(|mut s| s.query_row([&batch.document], |r| r.get(0)).optional())
                .map_err(storage)?;
            step(steps.as_ref());
            let Some(seq) = seq else {
                results.push(Appended::Gone);
                continue;
            };
            if batch.expect_seq.is_some_and(|expect| expect != seq) {
                results.push(Appended::Stale(seq));
                continue;
            }
            let next = seq + 1;
            tx.prepare_cached("INSERT INTO _yjs_updates (document, seq, data) VALUES (?1, ?2, ?3)")
                .and_then(|mut s| s.execute(params![batch.document, next, batch.data]))
                .map_err(storage)?;
            step(steps.as_ref());
            tx.prepare_cached("UPDATE _yjs_documents SET seq = ?2, log_bytes = log_bytes + ?3, log_rows = log_rows + 1 WHERE id = ?1")
                .and_then(|mut s| s.execute(params![batch.document, next, len_i64(&batch.data)]))
                .map_err(storage)?;
            step(steps.as_ref());
            results.push(Appended::Committed(next));
        }
        Ok((results, began, Instant::now()))
    })
    .map(|(_, (results, began, sql_done))| (results, AppendTimes { called, began, sql_done, returned: Instant::now() }))
    .map_err(|e| format!("append: {e}"))
}

/// What a compaction did.
#[derive(Debug, Clone, Copy)]
pub struct Compacted {
    pub pruned_rows: usize,
    pub log_rows_after: i64,
}

/// Compaction at `seq` (the state covers every batch up to `seq`): the checkpoint, the prune of the rows at or below
/// `seq` (rows after it stay, checklist row 4), and the counters, in one transaction.
pub fn compact(db: &Database, document: &str, seq: i64, state: Vec<u8>, steps: Option<Arc<Steps>>) -> Result<Compacted, String> {
    let document = document.to_string();
    db.system_write(Vec::new(), move |tx| {
        let current: Option<i64> =
            tx.query_row("SELECT seq FROM _yjs_documents WHERE id = ?1", [&document], |r| r.get(0)).optional().map_err(storage)?;
        match current {
            Some(current) if current >= seq => {}
            _ => return Err(WriteError::Storage("compaction past the document sequence, or no document".into())),
        }
        tx.execute(
            "INSERT INTO _yjs_checkpoints (document, seq, state, created_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (document) DO UPDATE SET seq = excluded.seq, state = excluded.state, created_at = excluded.created_at",
            params![document, seq, state, now_ms()],
        )
        .map_err(storage)?;
        step(steps.as_ref());
        let pruned_rows =
            tx.execute("DELETE FROM _yjs_updates WHERE document = ?1 AND seq <= ?2", params![document, seq]).map_err(storage)?;
        step(steps.as_ref());
        tx.execute(
            "UPDATE _yjs_documents SET checkpoint_seq = ?2,
                 log_bytes = (SELECT coalesce(sum(length(data)), 0) FROM _yjs_updates WHERE document = ?1),
                 log_rows = (SELECT count(*) FROM _yjs_updates WHERE document = ?1)
             WHERE id = ?1",
            params![document, seq],
        )
        .map_err(storage)?;
        step(steps.as_ref());
        let log_rows_after: i64 =
            tx.query_row("SELECT log_rows FROM _yjs_documents WHERE id = ?1", [&document], |r| r.get(0)).map_err(storage)?;
        Ok(Compacted { pruned_rows, log_rows_after })
    })
    .map(|(_, done)| done)
    .map_err(|e| format!("compact: {e}"))
}

/// A DELIBERATE FAULT, only for the S1 mutation check (`s1 compact-split`): the compaction of [`compact`] split into
/// two transactions (the checkpoint, then the prune and the counters). A kill between the two leaves a checkpoint with
/// no prune, which S1 must find. Never use it for a measurement.
pub fn compact_split_mutation(
    db: &Database,
    document: &str,
    seq: i64,
    state: Vec<u8>,
    steps: Option<Arc<Steps>>,
) -> Result<Compacted, String> {
    let first = document.to_string();
    let first_steps = steps.clone();
    db.system_write(Vec::new(), move |tx| {
        let current: Option<i64> =
            tx.query_row("SELECT seq FROM _yjs_documents WHERE id = ?1", [&first], |r| r.get(0)).optional().map_err(storage)?;
        match current {
            Some(current) if current >= seq => {}
            _ => return Err(WriteError::Storage("compaction past the document sequence, or no document".into())),
        }
        tx.execute(
            "INSERT INTO _yjs_checkpoints (document, seq, state, created_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (document) DO UPDATE SET seq = excluded.seq, state = excluded.state, created_at = excluded.created_at",
            params![first, seq, state, now_ms()],
        )
        .map_err(storage)?;
        step(first_steps.as_ref());
        Ok(())
    })
    .map_err(|e| format!("compact (split, first): {e}"))?;
    step(steps.as_ref());
    let document = document.to_string();
    db.system_write(Vec::new(), move |tx| {
        let pruned_rows =
            tx.execute("DELETE FROM _yjs_updates WHERE document = ?1 AND seq <= ?2", params![document, seq]).map_err(storage)?;
        step(steps.as_ref());
        tx.execute(
            "UPDATE _yjs_documents SET checkpoint_seq = ?2,
                 log_bytes = (SELECT coalesce(sum(length(data)), 0) FROM _yjs_updates WHERE document = ?1),
                 log_rows = (SELECT count(*) FROM _yjs_updates WHERE document = ?1)
             WHERE id = ?1",
            params![document, seq],
        )
        .map_err(storage)?;
        step(steps.as_ref());
        let log_rows_after: i64 =
            tx.query_row("SELECT log_rows FROM _yjs_documents WHERE id = ?1", [&document], |r| r.get(0)).map_err(storage)?;
        Ok(Compacted { pruned_rows, log_rows_after })
    })
    .map(|(_, done)| done)
    .map_err(|e| format!("compact (split, second): {e}"))
}

/// A version row (kind `manual`): a full state at `seq`.
pub fn write_version(db: &Database, id: &str, document: &str, seq: i64, state: Vec<u8>, steps: Option<Arc<Steps>>) -> Result<(), String> {
    let (id, document) = (id.to_string(), document.to_string());
    db.system_write(Vec::new(), move |tx| {
        tx.execute(
            "INSERT INTO _yjs_versions (id, document, seq, state, kind, label, created_by, created_at)
             VALUES (?1, ?2, ?3, ?4, 'manual', NULL, NULL, ?5)",
            params![id, document, seq, state, now_ms()],
        )
        .map_err(storage)?;
        step(steps.as_ref());
        Ok(())
    })
    .map(|_| ())
    .map_err(|e| format!("version: {e}"))
}

/// The `notified_seq` update: the after-append trigger ran up to `seq` (never past the document's `seq`).
pub fn set_notified(db: &Database, document: &str, seq: i64, steps: Option<Arc<Steps>>) -> Result<usize, String> {
    let document = document.to_string();
    db.system_write(Vec::new(), move |tx| {
        let changed = tx
            .execute(
                "UPDATE _yjs_documents SET notified_seq = ?2 WHERE id = ?1 AND ?2 <= seq AND ?2 > notified_seq",
                params![document, seq],
            )
            .map_err(storage)?;
        step(steps.as_ref());
        Ok(changed)
    })
    .map(|(_, changed)| changed)
    .map_err(|e| format!("notified: {e}"))
}

/// A document as the database holds it.
#[derive(Debug, Clone, Default)]
pub struct DocState {
    pub seq: i64,
    pub checkpoint_seq: i64,
    pub log_bytes: i64,
    pub log_rows: i64,
    pub notified_seq: i64,
    pub checkpoint: Option<(i64, Vec<u8>)>,
    /// The `_yjs_updates` rows in seq order.
    pub log: Vec<(i64, Vec<u8>)>,
}

impl DocState {
    pub fn log_bytes_only(&self) -> Vec<Vec<u8>> {
        self.log.iter().map(|(_, data)| data.clone()).collect()
    }

    /// The checks of a document row against its rows: the checkpoint and the prune are both there or both not (the
    /// checkpoint row has `checkpoint_seq`, no update row is at or below it), the log is `checkpoint_seq + 1 ..= seq`
    /// with no gap, the counters equal the rows, `notified_seq <= seq`. Each problem is one line (no content).
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        match &self.checkpoint {
            Some((seq, _)) if *seq != self.checkpoint_seq => {
                out.push(format!("checkpoint row seq {seq} but checkpoint_seq {}", self.checkpoint_seq));
            }
            None if self.checkpoint_seq != 0 => out.push(format!("no checkpoint row but checkpoint_seq {}", self.checkpoint_seq)),
            _ => {}
        }
        if self.log.iter().any(|(seq, _)| *seq <= self.checkpoint_seq) {
            out.push("an update row at or below checkpoint_seq (a prune without its checkpoint, or the reverse)".into());
        }
        let want: Vec<i64> = (self.checkpoint_seq + 1..=self.seq).collect();
        let have: Vec<i64> = self.log.iter().map(|(seq, _)| *seq).collect();
        if want != have {
            out.push(format!(
                "log rows {:?}..{:?} ({}) differ from checkpoint_seq+1..=seq ({})",
                have.first(),
                have.last(),
                have.len(),
                want.len()
            ));
        }
        let bytes: i64 = self.log.iter().map(|(_, data)| len_i64(data)).sum();
        if bytes != self.log_bytes || i64::try_from(self.log.len()).unwrap_or(-1) != self.log_rows {
            out.push(format!(
                "counters log_bytes {} log_rows {} differ from the rows ({bytes}, {})",
                self.log_bytes,
                self.log_rows,
                self.log.len()
            ));
        }
        if self.notified_seq > self.seq {
            out.push(format!("notified_seq {} > seq {}", self.notified_seq, self.seq));
        }
        out
    }
}

/// Reads a document (row, checkpoint, log) in one read transaction on the writer (checks only; never measured).
pub fn read_document(db: &Database, document: &str) -> Result<Option<DocState>, String> {
    let document = document.to_string();
    db.with_writer(move |conn| -> rusqlite::Result<Option<DocState>> {
        let tx = conn.transaction()?;
        let row = tx
            .query_row(
                "SELECT seq, checkpoint_seq, log_bytes, log_rows, notified_seq FROM _yjs_documents WHERE id = ?1",
                [&document],
                |r| {
                    Ok(DocState {
                        seq: r.get(0)?,
                        checkpoint_seq: r.get(1)?,
                        log_bytes: r.get(2)?,
                        log_rows: r.get(3)?,
                        notified_seq: r.get(4)?,
                        ..DocState::default()
                    })
                },
            )
            .optional()?;
        let Some(mut state) = row else { return Ok(None) };
        state.checkpoint = tx
            .query_row("SELECT seq, state FROM _yjs_checkpoints WHERE document = ?1", [&document], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let mut statement = tx.prepare("SELECT seq, data FROM _yjs_updates WHERE document = ?1 ORDER BY seq")?;
        state.log = statement.query_map([&document], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        drop(statement);
        tx.commit()?;
        Ok(Some(state))
    })
    .map_err(|e| format!("writer: {e}"))?
    .map_err(|e| format!("read document: {e}"))
}

/// The version rows of a document: (id, seq, state).
pub fn versions(db: &Database, document: &str) -> Result<Vec<(String, i64, Vec<u8>)>, String> {
    let document = document.to_string();
    db.with_writer(move |conn| -> rusqlite::Result<Vec<(String, i64, Vec<u8>)>> {
        let mut statement = conn.prepare("SELECT id, seq, state FROM _yjs_versions WHERE document = ?1 ORDER BY seq, id")?;
        let rows = statement.query_map([&document], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    })
    .map_err(|e| format!("writer: {e}"))?
    .map_err(|e| format!("versions: {e}"))
}

/// The documents whose trigger must run again: `seq > notified_seq`.
pub fn pending_triggers(db: &Database) -> Result<Vec<String>, String> {
    db.with_writer(|conn| -> rusqlite::Result<Vec<String>> {
        let mut statement = conn.prepare("SELECT id FROM _yjs_documents WHERE seq > notified_seq ORDER BY id")?;
        let rows = statement.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    })
    .map_err(|e| format!("writer: {e}"))?
    .map_err(|e| format!("pending triggers: {e}"))
}

/// `PRAGMA integrity_check`, all lines joined.
pub fn integrity_check(db: &Database) -> Result<String, String> {
    db.with_writer(|conn| -> rusqlite::Result<String> {
        let mut statement = conn.prepare("PRAGMA integrity_check")?;
        let lines: Vec<String> = statement.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(lines.join("; "))
    })
    .map_err(|e| format!("writer: {e}"))?
    .map_err(|e| format!("integrity_check: {e}"))
}

/// `PRAGMA synchronous` of the writer connection (0 OFF, 1 NORMAL, 2 FULL, 3 EXTRA).
pub fn synchronous(db: &Database) -> Result<i64, String> {
    db.with_writer(|conn| conn.query_row("PRAGMA synchronous", [], |r| r.get::<_, i64>(0)))
        .map_err(|e| format!("writer: {e}"))?
        .map_err(|e| format!("read synchronous: {e}"))
}

/// Sets `synchronous = FULL` on the writer connection (S6) and reads it back in the same closure.
pub fn set_synchronous_full(db: &Database) -> Result<i64, String> {
    db.with_writer(|conn| -> rusqlite::Result<i64> {
        conn.execute_batch("PRAGMA synchronous = FULL")?;
        conn.query_row("PRAGMA synchronous", [], |r| r.get(0))
    })
    .map_err(|e| format!("writer: {e}"))?
    .map_err(|e| format!("set synchronous: {e}"))
}

/// One WAL checkpoint that the commit of the writer connection ran (S4).
#[derive(Debug, Clone, Copy)]
pub struct WalCheckpoint {
    /// The commit that asked for it (the same as `started` for a checkpoint in the commit).
    pub asked: Instant,
    pub started: Instant,
    pub took: std::time::Duration,
    /// The frames in the WAL after the commit that started it.
    pub pages: i32,
    /// `sqlite3_wal_checkpoint_v2`: frames in the log, and frames checkpointed (`None`: the checkpoint gave an error,
    /// for example busy).
    pub result: Option<(i32, i32)>,
    /// A `RESTART` checkpoint of the checkpoint task (Task 4h, arm `controlled-restart`); else PASSIVE.
    pub restart: bool,
    /// The checkpoint task ran it (Task 4h); else the commit of the writer.
    pub by_task: bool,
}

impl WalCheckpoint {
    /// The mode and who ran it, for a stall cause and a listing.
    pub fn who(&self) -> &'static str {
        match (self.by_task, self.restart) {
            (false, _) => "PASSIVE, by the commit",
            (true, false) => "PASSIVE, by the task",
            (true, true) => "RESTART, by the task",
        }
    }
}

/// The WAL events of the writer connection, from [`watch_wal`]: one process runs one S4 load at a time.
static WAL_CHECKPOINTS: std::sync::Mutex<Vec<WalCheckpoint>> = std::sync::Mutex::new(Vec::new());
static WAL_COMMITS: AtomicU64 = AtomicU64::new(0);
/// (time, WAL frames after the commit), sampled (review M4: the file size is only a high-water mark).
static WAL_FRAMES: std::sync::Mutex<Vec<(Instant, i32)>> = std::sync::Mutex::new(Vec::new());
static WAL_LARGEST_PAGES: AtomicU64 = AtomicU64::new(0);
static WAL_AUTOCHECKPOINT: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(1000);

/// The WAL hook of the writer connection: SQLite's own auto-checkpoint, timed. SQLite's auto-checkpoint is this
/// same hook (`sqlite3WalDefaultHook`: a PASSIVE `sqlite3_wal_checkpoint` when the WAL has at least
/// `wal_autocheckpoint` frames, its error ignored), so the writer does the same work as without it.
fn wal_hook(wal: &rusqlite::hooks::Wal, pages: std::ffi::c_int) -> rusqlite::Result<()> {
    WAL_COMMITS.fetch_add(1, Ordering::Relaxed);
    WAL_LARGEST_PAGES.fetch_max(u64::try_from(pages).unwrap_or(0), Ordering::Relaxed);
    // The WAL frames after a commit, at most one sample each 10 ms (about 13,000 in an S4 run, a small memory cost).
    if let Ok(mut frames) = WAL_FRAMES.lock() {
        let now = Instant::now();
        // Never past the capacity that `watch_wal` reserved: a push must not reallocate inside a timed commit.
        let room = frames.len() < frames.capacity();
        if room && frames.last().is_none_or(|(at, _)| now.duration_since(*at) >= std::time::Duration::from_millis(10)) {
            frames.push((now, pages));
        }
    }
    let limit = WAL_AUTOCHECKPOINT.load(Ordering::Relaxed);
    if limit > 0 && pages >= limit {
        let started = Instant::now();
        let result = wal.checkpoint_v2(rusqlite::hooks::CheckpointMode::PASSIVE).ok();
        let event = WalCheckpoint { asked: started, started, took: started.elapsed(), pages, result, restart: false, by_task: false };
        if let Ok(mut events) = WAL_CHECKPOINTS.lock() {
            events.push(event);
        }
    }
    // Task 4h: the commit only asks the checkpoint task; `try_send` never waits, and a full channel means that a
    // request is already there.
    if let Ok(signal) = CHECKPOINT_SIGNAL.lock()
        && let Some((frames, sender)) = signal.as_ref()
        && pages >= *frames
    {
        let _ = sender.try_send((Instant::now(), pages));
    }
    Ok(())
}

/// Task 4h: the request channel from [`wal_hook`] to the checkpoint task, with the frames at which a commit asks.
/// Accepted for the spike only (controller, fix round 1). The WAL hook of rusqlite 0.37 (`Connection::wal_hook`) takes a
/// `fn` pointer with no data, so the hook can reach the task only through a static, as the other WAL records above;
/// one process runs one load at a time. Task 6 must not copy this: the plan allows no process-wide state there (a
/// checkpoint task that `Database` owns).
type Request = (Instant, i32);
static CHECKPOINT_SIGNAL: std::sync::Mutex<Option<(i32, std::sync::mpsc::SyncSender<Request>)>> = std::sync::Mutex::new(None);

/// `PRAGMA wal_autocheckpoint = 0` on the writer connection, read back in the same closure (Task 4h). Run it before
/// [`watch_wal`]: the pragma replaces a WAL hook of the connection with SQLite's own (or with none).
pub fn autocheckpoint_off(db: &Database) -> Result<i32, String> {
    db.with_writer(|conn| -> rusqlite::Result<i32> {
        conn.execute_batch("PRAGMA wal_autocheckpoint = 0")?;
        conn.query_row("PRAGMA wal_autocheckpoint", [], |r| r.get(0))
    })
    .map_err(|e| format!("writer: {e}"))?
    .map_err(|e| format!("wal_autocheckpoint: {e}"))
}

/// `PRAGMA wal_autocheckpoint` of the writer connection. SQLite gives 0 while a WAL hook of our own is on the connection
/// ([`watch_wal`]), whatever was set before.
pub fn autocheckpoint(db: &Database) -> Result<i32, String> {
    db.with_writer(|conn| conn.query_row("PRAGMA wal_autocheckpoint", [], |r| r.get::<_, i32>(0)))
        .map_err(|e| format!("writer: {e}"))?
        .map_err(|e| format!("read wal_autocheckpoint: {e}"))
}

/// `PRAGMA page_size` of the database (a WAL frame is a page and 24 bytes).
pub fn page_size(db: &Database) -> Result<u64, String> {
    db.with_writer(|conn| conn.query_row("PRAGMA page_size", [], |r| r.get::<_, u64>(0)))
        .map_err(|e| format!("writer: {e}"))?
        .map_err(|e| format!("read page_size: {e}"))
}

/// Task 4h: the checkpoint task. Its own connection to the database runs `PRAGMA wal_checkpoint(PASSIVE)` after a
/// commit of the writer that leaves at least `frames` frames in the WAL ([`wal_hook`] asks). A PASSIVE checkpoint
/// takes no write lock and calls no busy handler, so the writer never waits for it; at most one runs at a time.
///
/// With `restart_frames`, a request at or above that many frames runs `PRAGMA wal_checkpoint(RESTART)` instead: it
/// waits (the busy handler of the connection, 5 s) until no write runs, blocks new writes while it copies the frames,
/// and leaves the WAL so that the next write starts it again from the beginning. The writer waits for it: that wait is
/// the controlled stall.
pub struct CheckpointTask {
    handle: std::thread::JoinHandle<Vec<WalCheckpoint>>,
    _signal: SignalGuard,
}

/// Clears [`CHECKPOINT_SIGNAL`] when it drops, so an early return or a panic of the load cannot leave the hook
/// sending requests to a task that is gone (and the sender cannot keep the task thread alive).
struct SignalGuard;

impl Drop for SignalGuard {
    fn drop(&mut self) {
        clear_signal();
    }
}

fn clear_signal() {
    // A poisoned lock still holds the value: clear it too.
    let mut signal = CHECKPOINT_SIGNAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    *signal = None;
}

/// The constant text of each checkpoint mode (no SQL is built from a value).
const PASSIVE_SQL: &str = "PRAGMA wal_checkpoint(PASSIVE)";
const RESTART_SQL: &str = "PRAGMA wal_checkpoint(RESTART)";

impl CheckpointTask {
    pub fn start(file: &std::path::Path, frames: i32, restart_frames: Option<i32>) -> Result<CheckpointTask, String> {
        let conn = ferrobase_data::connection::open(file).map_err(|e| format!("open the checkpoint connection: {e}"))?;
        conn.busy_timeout(std::time::Duration::from_secs(5)).map_err(|e| format!("busy_timeout: {e}"))?;
        let (sender, requests) = std::sync::mpsc::sync_channel::<Request>(1);
        *CHECKPOINT_SIGNAL.lock().map_err(|_| "the checkpoint signal is poisoned")? = Some((frames, sender));
        // From here on, each way out (an error below, a drop of the task) clears the signal.
        let signal = SignalGuard;
        let handle = ferrobase_spawn::thread("s4-checkpoint")
            .spawn(move || {
                let mut events = Vec::new();
                // The channel ends when `stop` drops the sender.
                while let Ok((asked, pages)) = requests.recv() {
                    let restart = restart_frames.is_some_and(|limit| pages >= limit);
                    let started = Instant::now();
                    let result = conn
                        .query_row(if restart { RESTART_SQL } else { PASSIVE_SQL }, [], |r| {
                            Ok((r.get::<_, i32>(0)?, r.get::<_, i32>(1)?, r.get::<_, i32>(2)?))
                        })
                        .ok()
                        .filter(|(busy, _, _)| *busy == 0)
                        .map(|(_, log, done)| (log, done));
                    events.push(WalCheckpoint { asked, started, took: started.elapsed(), pages, result, restart, by_task: true });
                    // A request that came while this checkpoint ran is old: the next commit asks again when the WAL
                    // still has the frames.
                    while requests.try_recv().is_ok() {}
                }
                events
            })
            .map_err(|e| format!("start the checkpoint task: {}", e.kind()))?;
        Ok(CheckpointTask { handle, _signal: signal })
    }

    /// Stops the requests, waits for a checkpoint that runs, and gives each checkpoint of the task.
    pub fn stop(self) -> Result<Vec<WalCheckpoint>, String> {
        // The sender must go before the join: the task ends when its channel closes.
        clear_signal();
        self.handle.join().map_err(|_| "the checkpoint task panicked".to_string())
    }
}

/// Puts [`wal_hook`] on the writer connection (through `with_writer`, before the load), with the
/// `wal_autocheckpoint` that the connection has; clears the events of an earlier run. Gives that value. `run` is the
/// length of the load: the frame samples (one each 10 ms) are reserved for it now, so no push inside a timed commit
/// reallocates.
pub fn watch_wal(db: &Database, run: std::time::Duration) -> Result<i32, String> {
    if let Ok(mut events) = WAL_CHECKPOINTS.lock() {
        events.clear();
    }
    if let Ok(mut frames) = WAL_FRAMES.lock() {
        frames.clear();
        // The setup before the window and the stop after it run commits too: 30 s more than the run.
        let samples = usize::try_from((run + std::time::Duration::from_secs(30)).as_millis() / 10).unwrap_or(usize::MAX);
        frames.reserve(samples);
    }
    WAL_COMMITS.store(0, Ordering::Relaxed);
    WAL_LARGEST_PAGES.store(0, Ordering::Relaxed);
    let limit = db
        .with_writer(|conn| -> rusqlite::Result<i32> {
            let limit = conn.query_row("PRAGMA wal_autocheckpoint", [], |r| r.get(0))?;
            WAL_AUTOCHECKPOINT.store(limit, Ordering::Relaxed);
            conn.wal_hook(Some(wal_hook));
            Ok(limit)
        })
        .map_err(|e| format!("writer: {e}"))?
        .map_err(|e| format!("wal hook: {e}"))?;
    Ok(limit)
}

/// The WAL events since [`watch_wal`].
pub struct WalEvents {
    pub checkpoints: Vec<WalCheckpoint>,
    /// The commits that the hook saw.
    pub commits: u64,
    /// The largest WAL, in frames.
    pub largest_pages: u64,
    /// (time, WAL frames after a commit), at most one each 10 ms.
    pub frames: Vec<(Instant, i32)>,
}

pub fn wal_events() -> WalEvents {
    WalEvents {
        checkpoints: WAL_CHECKPOINTS.lock().map(|e| e.clone()).unwrap_or_default(),
        commits: WAL_COMMITS.load(Ordering::Relaxed),
        largest_pages: WAL_LARGEST_PAGES.load(Ordering::Relaxed),
        frames: WAL_FRAMES.lock().map(|f| f.clone()).unwrap_or_default(),
    }
}
