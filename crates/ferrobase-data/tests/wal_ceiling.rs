//! The ceiling of the WAL (spec section 8.10, "A long read and the WAL"): above it, the writer stops the reads that
//! run on reader connections, and each stopped read is `server_busy`.
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use ferrobase_data::{
    Authority, CheckpointMode, CollectionName, DEFAULT_WAL_CEILING, Database, DbError, Durability, HookLimits, HookTimer, Op, Options,
    Origin, PackageName, QueryError, Row, Schema, Value, test_id,
};

use crate::events;
use crate::support;

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": { "body": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// A statement that never ends: only an interrupt or the progress handler stops it.
const FOR_EVER: &str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c";

/// The longest wait for an event that must come; a test that waits longer has hung, and fails.
const HANG_GUARD: Duration = Duration::from_secs(60);

const MIB: u64 = 1024 * 1024;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("notes/notes").unwrap()
}

struct Fx {
    db: Arc<Database>,
    dir: tempfile::TempDir,
    rows: std::sync::atomic::AtomicUsize,
}

impl Fx {
    fn wal(&self) -> PathBuf {
        self.dir.path().join("data.sqlite-wal")
    }

    fn wal_size(&self) -> u64 {
        std::fs::metadata(self.wal()).map_or(0, |m| m.len())
    }

    /// `count` notes with a body of 64 KiB, one commit for each.
    fn commit_rows(&self, count: usize) {
        for _ in 0..count {
            let next = self.rows.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.db.write_as(&Authority::Full, vec![row(next)]).unwrap();
        }
    }

    /// The `reads_stopped` events of this database.
    fn rounds(&self) -> Vec<events::Logged> {
        events::with_field("wal", &self.wal().display().to_string())
            .into_iter()
            .filter(|e| e.fields.get("event").is_some_and(|v| v == "reads_stopped"))
            .collect()
    }
}

fn row(number: usize) -> Op {
    let id = test_id(&format!("n{number}"));
    let row: Row = [("id".to_string(), Value::Text(id)), ("body".to_string(), Value::Text("x".repeat(64 * 1024)))].into_iter().collect();
    Op::Insert { collection: notes(), row }
}

fn open(wal_ceiling: u64, timer: Option<Arc<dyn HookTimer>>) -> Fx {
    open_with(wal_ceiling, timer, CheckpointMode::Controlled)
}

/// As `open`, with the checkpoint mode `checkpoint`.
fn open_with(wal_ceiling: u64, timer: Option<Arc<dyn HookTimer>>, checkpoint: CheckpointMode) -> Fx {
    events::start();
    let dir = ferrobase_testlog::private_tempdir();
    let mut options = Options {
        durability: Durability::Off,
        wal_ceiling,
        hook_limits: HookLimits { db_transaction: Duration::from_secs(3600), ..HookLimits::default() },
        checkpoint,
        ..Options::default()
    };
    if let Some(timer) = timer {
        options.hook_timer = timer;
    }
    let db = Database::open(dir.path(), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    Fx { db: Arc::new(db), dir, rows: std::sync::atomic::AtomicUsize::new(0) }
}

fn count(conn: &rusqlite::Connection) -> rusqlite::Result<i64> {
    conn.query_row("SELECT count(*) FROM notes_notes", [], |r| r.get(0))
}

#[test]
fn a_read_that_holds_the_wal_above_the_ceiling_is_stopped_with_server_busy() {
    // SQLite's own checkpoint: it runs on the writer after each commit from 1,000 pages, so the start of the WAL below is
    // a fixed point of the commits. The checkpoint task of ruling 30 runs beside the writer, and its `RESTART` gets the
    // lock only in a pause of the writes, which this test does not make (the task is tested in wal_checkpoint.rs).
    let fx = open_with(MIB, None, CheckpointMode::SqliteDefault);
    let (began, running) = mpsc::channel();
    let (result, ended) = mpsc::channel();
    let db = fx.db.clone();
    let thread = ferrobase_spawn::spawn_thread(move || {
        let read = db.read_for_tests(|conn| {
            count(conn)?;
            began.send(()).unwrap();
            conn.query_row(FOR_EVER, [], |r| r.get::<_, i64>(0))
        });
        result.send(read).unwrap();
    });
    running.recv_timeout(HANG_GUARD).expect("the read began");
    fx.commit_rows(64);
    let read = ended.recv_timeout(HANG_GUARD).expect("the stop round ends the read");
    thread.join().unwrap();
    assert_eq!(read, Err(QueryError::Stopped));
    assert_eq!(QueryError::Stopped.code(), "server_busy");
    let rounds = fx.rounds();
    assert!(rounds.iter().any(|e| e.level == tracing::Level::WARN && e.fields.get("reads").is_some_and(|n| n == "1")), "{rounds:?}");
    // With no read that holds it, the automatic checkpoint starts the WAL again within 1,000 pages (one commit here is
    // about 21 pages, so 64 commits are more than one cycle), and SQLite then cuts the file back to the ceiling. The
    // ceiling of this test is below the size of one cycle, so the file grows past it again after the cut: the test
    // asserts the smallest size, not the last one.
    let mut sizes = Vec::new();
    for _ in 0..64 {
        fx.commit_rows(1);
        sizes.push(fx.wal_size());
    }
    let smallest = sizes.iter().copied().min().unwrap_or(u64::MAX);
    assert!(smallest <= MIB, "the WAL is cut back to the ceiling when it starts again: {sizes:?}");
}

#[test]
fn a_read_below_the_ceiling_is_not_stopped() {
    let fx = open(DEFAULT_WAL_CEILING, None);
    let (began, running) = mpsc::channel();
    let (gate, opened) = mpsc::channel::<()>();
    let (result, ended) = mpsc::channel();
    let db = fx.db.clone();
    let thread = ferrobase_spawn::spawn_thread(move || {
        let read = db.read_for_tests(|conn| {
            count(conn)?;
            began.send(()).unwrap();
            opened.recv().unwrap();
            count(conn)
        });
        result.send(read).unwrap();
    });
    running.recv_timeout(HANG_GUARD).expect("the read began");
    fx.commit_rows(64);
    gate.send(()).unwrap();
    let read = ended.recv_timeout(HANG_GUARD).expect("the read ends");
    thread.join().unwrap();
    assert_eq!(read, Ok(0), "the read keeps its view from before the commits");
    assert!(fx.rounds().is_empty(), "{:?}", fx.rounds());
}

/// Spec section 8.10: a read that is between two statements at a stop round is not stopped by it. Its next
/// statement that fails for its own cause gives that cause, not `server_busy`; and a next statement that works
/// gives its rows.
#[test]
fn a_read_between_two_statements_at_a_stop_round_keeps_its_own_result() {
    let fx = open(MIB, None);
    let (began, running) = mpsc::channel();
    let (gate, opened) = mpsc::channel::<()>();
    let (result, ended) = mpsc::channel();
    let db = fx.db.clone();
    let thread = ferrobase_spawn::spawn_thread(move || {
        let read = db.read_for_tests(|conn| {
            count(conn)?;
            began.send(()).unwrap();
            opened.recv().unwrap();
            // The round came while no statement ran: this statement runs, and the next one fails by its own cause.
            let rows = count(conn)?;
            conn.query_row("SELECT * FROM no_such_table", [], |_| Ok(()))?;
            Ok(rows)
        });
        result.send(read).unwrap();
    });
    running.recv_timeout(HANG_GUARD).expect("the read began");
    fx.commit_rows(64);
    let rounds = fx.rounds();
    assert!(rounds.iter().any(|e| e.fields.get("reads").is_some_and(|n| n == "1")), "a round found the read: {rounds:?}");
    gate.send(()).unwrap();
    let read = ended.recv_timeout(HANG_GUARD).expect("the read ends");
    thread.join().unwrap();
    match read {
        Err(QueryError::Storage(text)) => assert!(text.contains("no such table"), "{text}"),
        other => panic!("the read's own error, not server_busy: {other:?}"),
    }
}

/// Sends one message for each call of `now`.
struct Ticking {
    ticks: Mutex<mpsc::Sender<()>>,
}

impl HookTimer for Ticking {
    fn now(&self) -> Instant {
        let _ = self.ticks.lock().unwrap().send(());
        Instant::now()
    }

    /// The real CPU clock, as `now` is the real clock.
    fn thread_cpu(&self) -> Option<Duration> {
        ferrobase_data::SystemTimer.thread_cpu()
    }
}

#[test]
fn a_stopped_raw_read_of_server_code_is_server_busy_and_not_a_time_out() {
    let (ticks, ticked) = mpsc::channel();
    let fx = open(MIB, Some(Arc::new(Ticking { ticks: Mutex::new(ticks) })));
    let (result, ended) = mpsc::channel();
    let db = fx.db.clone();
    let thread = ferrobase_spawn::spawn_thread(move || {
        let origin = Origin::new("raw".into(), None);
        result.send(db.sql(origin, FOR_EVER, &[])).unwrap();
    });
    for _ in 0..8 {
        ticked.recv_timeout(HANG_GUARD).expect("the raw read runs");
    }
    fx.commit_rows(64);
    let answer = ended.recv_timeout(HANG_GUARD).expect("the stop round ends the raw read");
    thread.join().unwrap();
    let error = answer.unwrap_err();
    assert_eq!(error.code, "server_busy", "{error:?}");
}

#[test]
fn stopped_has_the_code_server_busy() {
    assert_eq!(QueryError::Stopped.code(), "server_busy");
    let error = DbError::from(&QueryError::Stopped);
    assert_eq!(error.code, "server_busy");
    assert_eq!(error.message, "the server stopped this read; send it again");
}
