//! The single writer of the harness: one OS thread that owns the one SQLite connection that writes.
//! This is the loop of spec 8.2 in small: for a write with a session, the thread opens the transaction,
//! sends the hook call to the session's runtime, serves the hook's database requests on the open
//! transaction until the hook's result comes, stores the row and commits.
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension};

use crate::runtime::{HookCall, Job, Mailbox};

/// The record limit of spec 8.7: the `before` hooks of one record.
pub const RECORD_LIMIT: Duration = Duration::from_millis(100);
/// The transaction limit for hooks of spec 8.7.
pub const TRANSACTION_HOOK_LIMIT: Duration = Duration::from_secs(5);

/// A database request of a hook, on the open transaction. `tag` is the call that the JS code says it
/// belongs to (the harness's truth, for the counters); `call` is the call that Rust believes it belongs to.
pub enum TxRequest {
    /// A bound `SELECT` of one row.
    Get { tag: u64, id: String, reply: tokio::sync::oneshot::Sender<Result<Option<String>, String>> },
    /// An insert, or a replace, of one row.
    Put { tag: u64, id: String, title: String, reply: tokio::sync::oneshot::Sender<Result<(), String>> },
    /// The hook ended: `Ok` lets the write go on, `Err` rejects it.
    Done { result: Result<(), String> },
    /// The runtime saw the deadline of the hook before the writer did. It is the same deadline, so the
    /// writer answers it as its own time-out.
    TimedOut,
}

/// One record of a write.
pub struct Op {
    /// The id of the hook call of this record.
    pub call: u64,
    /// The id of the row.
    pub id: String,
}

/// What a write gives to its sender.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteOutcome {
    /// The transaction committed.
    Committed,
    /// A hook threw: the transaction rolled back.
    Rejected(String),
    /// A hook passed its deadline: the transaction rolled back.
    HookTimeout,
    /// The runtime of the session went away (recreated) while a hook ran: the transaction rolled back.
    SessionGone,
}

/// A command of the writer thread. The channel keeps the order, as `WriterCommand` does.
pub enum Command {
    /// A batch of inserts in one transaction. With a session, `hook` runs for each op before its insert.
    /// `limit` is the record limit of each hook call.
    Write { ops: Vec<Op>, session: Option<(Mailbox, &'static str)>, limit: Duration, reply: tokio::sync::oneshot::Sender<WriteOutcome> },
    /// A read outside a transaction (a job, or a global `db` outside the writer scope).
    Get { tag: u64, id: String, reply: tokio::sync::oneshot::Sender<Result<Option<String>, String>> },
    /// A write of one row as its own transaction.
    Put { tag: u64, id: String, title: String, reply: tokio::sync::oneshot::Sender<Result<(), String>> },
    /// Does nothing: its answer shows that the writer serves the next command.
    #[cfg(test)]
    Ping { reply: tokio::sync::oneshot::Sender<()> },
}

/// The counters that the writer, the runtimes and the tests share.
#[derive(Default)]
pub struct Counters {
    /// The calls that were cut (a time-out, a cancel, a recreation, or the end of the call).
    pub cut: Mutex<HashSet<u64>>,
    /// Database requests that reached the writer for a call (by its tag) after its cut.
    pub db_after_cut: AtomicUsize,
    /// Log events of a call (by its tag) after its cut.
    pub log_after_cut: AtomicUsize,
    /// Enqueues of a call (by its tag) after its cut.
    pub enqueue_after_cut: AtomicUsize,
    /// Primitive calls that a check refused because their call was cut.
    pub refused: AtomicUsize,
    /// Statements that the writer ran for a call (by its tag).
    pub statements: Mutex<HashMap<u64, usize>>,
    /// Transactions that rolled back.
    pub rollbacks: AtomicUsize,
}

impl Counters {
    /// True when `call` was cut.
    pub fn is_cut(&self, call: u64) -> bool {
        self.cut.lock().unwrap().contains(&call)
    }

    /// Marks `call` as cut.
    pub fn cut(&self, call: u64) {
        self.cut.lock().unwrap().insert(call);
    }

    fn statement(&self, tag: u64) {
        if tag == 0 {
            return;
        }
        if self.is_cut(tag) {
            self.db_after_cut.fetch_add(1, Ordering::SeqCst);
        }
        *self.statements.lock().unwrap().entry(tag).or_default() += 1;
    }
}

/// Starts the writer thread on a new database file in `dir`.
pub fn start(dir: &Path, counters: Arc<Counters>) -> mpsc::Sender<Command> {
    let conn = Connection::open(dir.join("harness.db")).unwrap();
    // `synchronous = OFF` for each subject: a commit and an automatic checkpoint do not wait for the disk. With the
    // default (`FULL`), the checkpoints that run inside a commit waited for the disk, and other disk work of the
    // machine stretched them to hundreds of ms: two states of the machine in the numbers (facts file, section 10).
    // The subject is the pool, not the disk. The environment variable `POOL_MODEL_WAIT_FOR_DISK=1` gives `FULL`, for
    // the one session that measures the pools with a writer that waits for the disk, as the product's default does.
    let synchronous = if std::env::var("POOL_MODEL_WAIT_FOR_DISK").as_deref() == Ok("1") {
        "PRAGMA synchronous = FULL"
    } else {
        "PRAGMA synchronous = OFF"
    };
    conn.execute_batch(synchronous).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;
         CREATE TABLE IF NOT EXISTS notes (id TEXT PRIMARY KEY, title TEXT NOT NULL);",
    )
    .unwrap();
    let (sender, commands) = mpsc::channel();
    std::thread::Builder::new().name("writer".into()).spawn(move || run(&conn, &commands, &counters)).unwrap();
    sender
}

fn run(conn: &Connection, commands: &mpsc::Receiver<Command>, counters: &Counters) {
    while let Ok(command) = commands.recv() {
        match command {
            Command::Write { ops, session, limit, reply } => {
                let outcome = write(conn, &ops, session.as_ref(), limit, counters);
                let _ = reply.send(outcome);
            }
            Command::Get { tag, id, reply } => {
                counters.statement(tag);
                let _ = reply.send(get(conn, &id));
            }
            Command::Put { tag, id, title, reply } => {
                counters.statement(tag);
                let _ = reply.send(put(conn, &id, &title));
            }
            #[cfg(test)]
            Command::Ping { reply } => {
                let _ = reply.send(());
            }
        }
    }
}

fn get(conn: &Connection, id: &str) -> Result<Option<String>, String> {
    let mut statement = conn.prepare_cached("SELECT title FROM notes WHERE id = ?1").map_err(|e| e.to_string())?;
    statement.query_row([id], |row| row.get(0)).optional().map_err(|e| e.to_string())
}

fn put(conn: &Connection, id: &str, title: &str) -> Result<(), String> {
    let mut statement = conn.prepare_cached("INSERT OR REPLACE INTO notes (id, title) VALUES (?1, ?2)").map_err(|e| e.to_string())?;
    statement.execute([id, title]).map(|_| ()).map_err(|e| e.to_string())
}

fn rollback(conn: &Connection, counters: &Counters, outcome: WriteOutcome) -> WriteOutcome {
    conn.execute_batch("ROLLBACK").unwrap();
    counters.rollbacks.fetch_add(1, Ordering::SeqCst);
    outcome
}

fn write(conn: &Connection, ops: &[Op], session: Option<&(Mailbox, &'static str)>, limit: Duration, counters: &Counters) -> WriteOutcome {
    conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    let begun = Instant::now();
    for op in ops {
        if let Some((mailbox, hook)) = session {
            let deadline = (Instant::now() + limit).min(begun + TRANSACTION_HOOK_LIMIT);
            let (tx, requests) = mpsc::channel();
            if mailbox.send(Job::Hook(HookCall { call: op.call, kind: hook, id: op.id.clone(), deadline, tx })).is_err() {
                return rollback(conn, counters, WriteOutcome::SessionGone);
            }
            if let Some(outcome) = serve(conn, &requests, deadline, op.call, counters) {
                return rollback(conn, counters, outcome);
            }
        }
        put(conn, &op.id, "title").unwrap();
    }
    conn.execute_batch("COMMIT").unwrap();
    WriteOutcome::Committed
}

/// Serves the requests of one hook call until its result. `None` lets the write go on.
fn serve(
    conn: &Connection,
    requests: &mpsc::Receiver<TxRequest>,
    deadline: Instant,
    call: u64,
    counters: &Counters,
) -> Option<WriteOutcome> {
    loop {
        match requests.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(TxRequest::Get { tag, id, reply }) => {
                counters.statement(tag);
                let _ = reply.send(get(conn, &id));
            }
            Ok(TxRequest::Put { tag, id, title, reply }) => {
                counters.statement(tag);
                let _ = reply.send(put(conn, &id, &title));
            }
            Ok(TxRequest::Done { result: Ok(()) }) => return None,
            Ok(TxRequest::Done { result: Err(message) }) => return Some(WriteOutcome::Rejected(message)),
            Ok(TxRequest::TimedOut) | Err(mpsc::RecvTimeoutError::Timeout) => {
                // The writer does not wait for the JS to stop: it rolls back and serves the next command.
                // A late request finds this channel closed.
                counters.cut(call);
                return Some(WriteOutcome::HookTimeout);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Some(WriteOutcome::SessionGone),
        }
    }
}

/// True when the table has a row with `id` (read on a new connection, after the commands before it).
#[cfg(test)]
pub fn has_row(dir: &Path, id: &str) -> bool {
    let conn = Connection::open(dir.join("harness.db")).unwrap();
    conn.query_row("SELECT count(*) FROM notes WHERE id = ?1", [id], |row| row.get::<_, i64>(0)).unwrap() == 1
}
