//! The read session of a user (`Database::begin_user_read`, design section 7 of plan user-sql-read): one reader and one
//! snapshot for the life of the read, statements and streams served in order, and a clean end at `end`, a drop of the
//! handle, the end of the hold, a stop round of the WAL ceiling, and a shutdown.
//!
//! Test rules: no sleep and no bound on time, except `HANG_GUARD` on a failure path. Time moves only on the clock of
//! `ReadTimer`, which the test moves.
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use ferrobase_data::{
    Authority, CollectionName, Database, DbError, Durability, HookLimits, HookTimer, Op, Options, PackageAccess, PackageName, Piece,
    ReadOptions, Row, Schema, SqlRow, SqlScope, SqlValue, User, UserRead, Value, test_id, test_user,
};

use crate::{events, support};

/// The longest wait for an event that must come; a test that waits longer has hung, and fails.
const HANG_GUARD: Duration = Duration::from_secs(60);

const MIB: usize = 1024 * 1024;

/// The hold of a read of the tests: the default `read_hold_max`.
const HOLD: Duration = Duration::from_secs(600);

/// A statement that never ends: only an interrupt or the progress handler stops it.
const FOR_EVER: &str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) AS n FROM c";

/// `notes` (no rule), `lines` (no rule), `mine` (its read rule reads `grants` with an `exists`), `grants`, `other`.
const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": { "body": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "lines": {
            "fields": { "n": { "type": "int", "required": false } },
            "indexes": [],
            "rules": { "read": {} }
        },
        "mine": {
            "fields": { "owner": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": { "_exists": { "_collection": "grants", "_on": { "member": { "_user": "id" }, "target": { "_field": "owner" } } } } }
        },
        "grants": {
            "fields": { "member": { "type": "text", "required": false }, "target": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {} }
        },
        "other": {
            "fields": { "x": { "type": "int", "required": false } },
            "indexes": [],
            "rules": { "read": {} }
        }
    }
}"#;

fn books() -> PackageName {
    PackageName::parse("books").unwrap()
}

fn name(address: &str) -> CollectionName {
    CollectionName::parse(address).unwrap()
}

fn schema() -> Schema {
    Schema::from_compiled(&books(), SCHEMA).unwrap()
}

fn scope() -> SqlScope {
    SqlScope { package: books(), access: Arc::new(PackageAccess::single(books())) }
}

fn alice() -> User {
    test_user(test_id("alice"), "member")
}

fn text(part: &str) -> Piece {
    Piece::Text(part.to_string())
}

fn table(address: &str) -> Piece {
    Piece::Table(name(address))
}

/// A clock of tests: its time moves only when the test moves it (`advance`), or by `step` at each read when the test
/// sets a step. Each read sends a tick when the test asked for ticks. Its limits are held: no wait ends by real time.
struct ReadTimer {
    base: Instant,
    wall: Mutex<Duration>,
    step: Mutex<Duration>,
    ticks: Mutex<Option<mpsc::Sender<()>>>,
    gate: Mutex<Option<Gate>>,
}

/// A stop of the clock: the `calls`-th read of the clock after `ReadTimer::gate` tells `at` and waits for `release`.
struct Gate {
    calls: usize,
    at: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
}

impl ReadTimer {
    fn new() -> Arc<ReadTimer> {
        Arc::new(ReadTimer {
            base: Instant::now(),
            wall: Mutex::default(),
            step: Mutex::default(),
            ticks: Mutex::default(),
            gate: Mutex::default(),
        })
    }

    /// Stops the `calls`-th read of the clock from now: the first receiver gets a message when the reader waits there,
    /// and a send on the sender lets it go on.
    fn gate(&self, calls: usize) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (at, reached) = mpsc::channel();
        let (release, released) = mpsc::channel();
        *self.gate.lock().unwrap() = Some(Gate { calls, at, release: released });
        (reached, release)
    }

    fn advance(&self, by: Duration) {
        *self.wall.lock().unwrap() += by;
    }

    fn set_step(&self, step: Duration) {
        *self.step.lock().unwrap() = step;
    }

    fn ticks(&self) -> mpsc::Receiver<()> {
        let (sent, ticked) = mpsc::channel();
        *self.ticks.lock().unwrap() = Some(sent);
        ticked
    }
}

impl HookTimer for ReadTimer {
    fn now(&self) -> Instant {
        let reached = {
            let mut gate = self.gate.lock().unwrap();
            match gate.as_mut() {
                Some(waiting) if waiting.calls > 1 => {
                    waiting.calls -= 1;
                    None
                }
                _ => gate.take(),
            }
        };
        if let Some(gate) = reached {
            let _ = gate.at.send(());
            // A failure path only: a test that never lets the clock go on fails at its own wait.
            let _ = gate.release.recv_timeout(HANG_GUARD);
        }
        if let Some(ticks) = self.ticks.lock().unwrap().as_ref() {
            let _ = ticks.send(());
        }
        let step = *self.step.lock().unwrap();
        let mut wall = self.wall.lock().unwrap();
        let at = self.base + *wall;
        *wall += step;
        at
    }

    fn thread_cpu(&self) -> Option<Duration> {
        Some(Duration::ZERO)
    }

    fn held(&self) -> bool {
        true
    }
}

struct Fx {
    db: Arc<Database>,
    dir: tempfile::TempDir,
    timer: Arc<ReadTimer>,
    rt: tokio::runtime::Runtime,
    rows: AtomicUsize,
}

impl Fx {
    /// A read of alice with the longest hold (10 min) and a cap of 16 MiB.
    fn begin(&self) -> UserRead {
        self.begin_with(ReadOptions { hold: HOLD, cap_bytes: 16 * MIB })
    }

    fn begin_with(&self, options: ReadOptions) -> UserRead {
        let _runtime = self.rt.enter();
        self.db.begin_user_read(alice(), scope(), options).unwrap()
    }

    fn run<T>(&self, work: impl Future<Output = T>) -> T {
        self.rt.block_on(work)
    }

    fn all(&self, read: &UserRead, pieces: Vec<Piece>) -> Result<Vec<SqlRow>, DbError> {
        self.run(read.all(pieces, vec![], Duration::from_secs(30)))
    }

    fn count(&self, read: &UserRead) -> i64 {
        self.count_result(read).unwrap()
    }

    fn count_result(&self, read: &UserRead) -> Result<i64, DbError> {
        let rows = self.all(read, vec![text("SELECT count(*) AS n FROM"), table("books/notes"), text("AS t")])?;
        Ok(rows[0]["n"].as_i64().unwrap())
    }

    /// One note, in its own commit.
    fn write_note(&self) {
        let next = self.rows.fetch_add(1, Ordering::SeqCst);
        self.db.write_as(&Authority::Full, vec![note(next, "x")]).unwrap();
    }

    /// `count` notes with a body of 64 KiB, one commit for each: they grow the WAL.
    fn grow_wal(&self, count: usize) {
        for _ in 0..count {
            let next = self.rows.fetch_add(1, Ordering::SeqCst);
            self.db.write_as(&Authority::Full, vec![note(next, &"x".repeat(64 * 1024))]).unwrap();
        }
    }

    fn wal(&self) -> String {
        self.dir.path().join("data").join("data.sqlite-wal").display().to_string()
    }

    /// The events of this database named `event`.
    fn events(&self, event: &str) -> Vec<events::Logged> {
        events::with_field("wal", &self.wal()).into_iter().filter(|e| e.fields.get("event").is_some_and(|v| v == event)).collect()
    }

    /// Waits until no read holds a reader of the database.
    fn wait_for_the_readers(&self) {
        assert!(self.db.wait_readers_free_for_tests(HANG_GUARD), "a reader is still in use");
    }
}

impl Drop for Fx {
    /// The tasks of the reads of a test end before the runtime and the directory go. The shutdown ends a read that a
    /// failed test left running, so that the drop of the runtime does not wait for it: the test fails and does not hang.
    fn drop(&mut self) {
        let _ = self.db.wait_readers_free_for_tests(HANG_GUARD);
        let _ = self.db.shutdown();
    }
}

fn note(number: usize, body: &str) -> Op {
    let id = test_id(&format!("n{number}"));
    let row: Row = [("id".to_string(), Value::Text(id)), ("body".to_string(), Value::Text(body.to_string()))].into_iter().collect();
    Op::Insert { collection: name("books/notes"), row }
}

fn open_with(wal_ceiling: u64) -> Fx {
    events::start();
    let dir = ferrobase_testlog::private_tempdir();
    let timer = ReadTimer::new();
    let options = Options {
        durability: Durability::Off,
        wal_ceiling,
        hook_limits: HookLimits { db_transaction: Duration::from_secs(3600), ..HookLimits::default() },
        hook_timer: timer.clone(),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    Fx { db: Arc::new(db), dir, timer, rt, rows: AtomicUsize::new(0) }
}

fn open() -> Fx {
    open_with(ferrobase_data::DEFAULT_WAL_CEILING)
}

/// The first test of the session: a read keeps the snapshot of its first statement while other commits come, and a
/// new read after its end sees them.
#[test]
fn a_read_keeps_its_snapshot_across_a_concurrent_write() {
    let fx = open();
    fx.write_note();
    let read = fx.begin();
    assert_eq!(fx.count(&read), 1);
    fx.write_note();
    assert_eq!(fx.count(&read), 1, "the read keeps its snapshot");
    fx.run(read.end());
    let next = fx.begin();
    assert_eq!(fx.count(&next), 2);
}

/// `SELECT value AS v FROM json_each(?1)` over `items` (one bound JSON text).
fn each_of(items: &serde_json::Value) -> (Vec<Piece>, Vec<SqlValue>) {
    (vec![text("SELECT value AS v FROM json_each("), Piece::Value(0), text(")")], vec![SqlValue::Text(items.to_string())])
}

/// `count` rows `x` = 1, 2, …, with no table.
fn numbers(count: i64) -> (Vec<Piece>, Vec<SqlValue>) {
    let pieces = vec![
        text("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x <"),
        Piece::Value(0),
        text(") SELECT x, 'a text of some length' AS t FROM c"),
    ];
    (pieces, vec![SqlValue::Int(count)])
}

fn long() -> Duration {
    Duration::from_secs(30)
}

#[test]
fn a_stopped_iterator_finalizes_its_statement() {
    let fx = open();
    let read = fx.begin();
    let (pieces, values) = each_of(&serde_json::json!((0..10).collect::<Vec<_>>()));
    fx.run(read.open(pieces.clone(), values.clone(), long())).unwrap();
    let batch = fx.run(read.next(3)).unwrap().unwrap();
    assert_eq!(batch.len(), 3);
    assert!(fx.run(read.busy_for_tests()).unwrap(), "the twin: an open stream has a busy statement");
    fx.run(read.close()).unwrap();
    assert!(!fx.run(read.busy_for_tests()).unwrap(), "no statement of the reader is busy after the close");
    let (pieces, values) = each_of(&serde_json::json!(["a", "b"]));
    fx.run(read.open(pieces, values, long())).expect("a second statement opens after the close");
    let rows = fx.run(read.next(10)).unwrap().unwrap();
    assert_eq!(rows.iter().map(|row| row["v"].clone()).collect::<Vec<_>>(), [serde_json::json!("a"), serde_json::json!("b")]);
    assert_eq!(fx.run(read.next(10)).unwrap(), None, "the end of the stream");
    assert!(!fx.run(read.busy_for_tests()).unwrap(), "the end finalizes the statement");
}

#[test]
fn a_drop_mid_stream_rolls_back_and_returns_the_reader() {
    let fx = open();
    let idle = fx.db.idle_readers_for_tests();
    let connections = fx.db.open_connections();
    assert_eq!(connections, idle + 1, "the writer and the pool");
    let read = fx.begin();
    let (pieces, values) = each_of(&serde_json::json!((0..10).collect::<Vec<_>>()));
    fx.run(read.open(pieces, values, long())).unwrap();
    assert_eq!(fx.run(read.next(1)).unwrap().unwrap().len(), 1);
    drop(read);
    fx.wait_for_the_readers();
    assert_eq!(fx.db.idle_readers_for_tests(), idle, "the reader is back in the pool: its transaction rolled back");
    assert_eq!(fx.db.open_connections(), connections);
    fx.write_note();
    let next = fx.begin();
    assert_eq!(fx.count(&next), 1, "a new read sees the new commit");
}

/// A drop of the handle while a statement runs stops the statement: the reader comes back to the pool at once, not at
/// the end of the work budget. The timer is held, so only the cancel of the drop can end the statement.
#[test]
fn a_drop_mid_statement_stops_the_statement_and_returns_the_reader() {
    let fx = open();
    let idle = fx.db.idle_readers_for_tests();
    let read = fx.begin();
    let ticked = fx.timer.ticks();
    // The task owns the handle: its abort drops the request and then the handle, as the end of a call does.
    let running = ferrobase_spawn::spawn_on(fx.rt.handle(), async move { read.all(vec![text(FOR_EVER)], vec![], long()).await });
    for _ in 0..8 {
        ticked.recv_timeout(HANG_GUARD).expect("the statement runs");
    }
    drop(ticked);
    running.abort();
    assert!(fx.run(running).unwrap_err().is_cancelled());
    fx.wait_for_the_readers();
    assert_eq!(fx.db.idle_readers_for_tests(), idle, "the reader is back in the pool");
    let next = fx.begin();
    assert_eq!(fx.count(&next), 0, "a new read works");
}

/// The events of a stop round of `fx` that found one read.
fn assert_one_stopped_read(fx: &Fx) {
    let stopped = fx.events("read_stopped");
    assert_eq!(stopped.len(), 1, "{stopped:?}");
    assert_eq!(stopped[0].level, tracing::Level::WARN);
    let rounds = fx.events("reads_stopped");
    assert!(rounds.iter().any(|e| e.fields.get("reads").is_some_and(|n| n == "1")), "the round counts the read: {rounds:?}");
}

#[test]
fn a_stop_round_ends_a_running_statement_with_server_busy() {
    let fx = open_with(MIB as u64);
    let read = Arc::new(fx.begin());
    let ticked = fx.timer.ticks();
    let running = read.clone();
    let answer = ferrobase_spawn::spawn_on(fx.rt.handle(), async move { running.all(vec![text(FOR_EVER)], vec![], long()).await });
    for _ in 0..8 {
        ticked.recv_timeout(HANG_GUARD).expect("the statement runs");
    }
    drop(ticked);
    fx.grow_wal(64);
    let error =
        fx.run(async { tokio::time::timeout(HANG_GUARD, answer).await }).expect("the round ends the statement").unwrap().unwrap_err();
    assert_eq!(error.code, "server_busy", "{error:?}");
    fx.wait_for_the_readers();
    assert_one_stopped_read(&fx);
    assert_eq!(fx.count_result(&read).unwrap_err().code, "server_busy", "the read has ended");
}

#[test]
fn a_stop_round_ends_an_idle_read() {
    let fx = open_with(MIB as u64);
    let idle = fx.db.idle_readers_for_tests();
    let read = fx.begin();
    assert_eq!(fx.count(&read), 0, "the snapshot holds the WAL from here");
    fx.grow_wal(64);
    fx.wait_for_the_readers();
    assert_eq!(fx.db.idle_readers_for_tests(), idle, "the round ended the read with no request: its reader is back");
    assert_eq!(fx.count_result(&read).unwrap_err().code, "server_busy");
    assert_one_stopped_read(&fx);
}

/// `timeoutMs` counts the work of a statement: the wait between two batches does not count, and the work of all
/// batches together does.
#[test]
fn the_work_budget_ignores_the_wait_between_batches() {
    let fx = open();
    let read = fx.begin();
    let budget = Duration::from_secs(10);
    let (pieces, values) = each_of(&serde_json::json!((0..30).collect::<Vec<_>>()));
    fx.run(read.open(pieces, values, budget)).unwrap();
    assert_eq!(fx.run(read.next(3)).unwrap().unwrap().len(), 3);
    fx.timer.advance(budget * 30);
    assert_eq!(fx.run(read.next(3)).unwrap().unwrap().len(), 3, "the wait between batches is not work");
    // Each read of the clock now moves it 6 s: a batch works 6 s, from its start to its end.
    fx.timer.set_step(Duration::from_secs(6));
    assert_eq!(fx.run(read.next(3)).unwrap().unwrap().len(), 3, "6 s of work: 4 s of the budget are left");
    let error = fx.run(read.next(3)).unwrap_err();
    assert_eq!((error.code, error.reason.as_deref()), ("hook_timeout", Some("read_statement")), "{error:?}");
    assert_eq!(error.message, "the server could not do this read in time");
    assert_eq!(fx.run(read.next(3)).unwrap_err().code, "invalid_request", "the stream closed");
}

/// `all` that the progress handler stops at the end of its budget is `hook_timeout` with reason `read_statement`, logged
/// with the read's database, as a batch of a stream over its budget.
#[test]
fn read_all_over_its_budget_is_hook_timeout() {
    let fx = open();
    let read = fx.begin();
    // Each read of the clock moves it 10 s: the progress handler passes the budget of 30 s at its fourth call.
    fx.timer.set_step(Duration::from_secs(10));
    let error = fx.run(read.all(vec![text(FOR_EVER)], vec![], long())).unwrap_err();
    assert_eq!((error.code, error.reason.as_deref()), ("hook_timeout", Some("read_statement")), "{error:?}");
    assert_eq!(error.message, "the server could not do this read in time");
    let logged = fx.events("hook_timeout");
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!(logged[0].fields.get("limit").map(String::as_str), Some("read_statement"));
    assert_eq!(logged[0].fields.get("read"), Some(&read.id().to_string()));
    assert_eq!(logged[0].fields.get("wal"), Some(&fx.wal()));
    fx.timer.set_step(Duration::ZERO);
    assert_eq!(fx.count(&read), 0, "the read goes on");
}

/// A cancel of `all` beside an open stream closes the stream too: SQLite's interrupt stays set while the stream's
/// statement is open. The next `next` is `aborted`, and the read goes on.
#[test]
fn a_cancel_beside_an_open_stream_closes_it() {
    let fx = open();
    let read = Arc::new(fx.begin());
    let (pieces, values) = each_of(&serde_json::json!((0..10).collect::<Vec<_>>()));
    fx.run(read.open(pieces, values, long())).unwrap();
    assert_eq!(fx.run(read.next(2)).unwrap().unwrap().len(), 2);
    let ticked = fx.timer.ticks();
    let running = read.clone();
    let answer = ferrobase_spawn::spawn_on(fx.rt.handle(), async move { running.all(vec![text(FOR_EVER)], vec![], long()).await });
    for _ in 0..8 {
        ticked.recv_timeout(HANG_GUARD).expect("the statement runs");
    }
    drop(ticked);
    read.canceller().cancel();
    assert_eq!(fx.run(answer).unwrap().unwrap_err().code, "aborted");
    assert_eq!(fx.run(read.next(2)).unwrap_err().code, "aborted", "the stream closed with the cancel");
    assert_eq!(fx.run(read.next(2)).unwrap_err().code, "invalid_request", "no stream is open");
    assert_eq!(fx.count(&read), 0, "the read goes on");
}

#[test]
fn a_cancel_stops_the_running_statement_only() {
    let fx = open();
    let read = Arc::new(fx.begin());
    read.canceller().cancel();
    assert_eq!(fx.count(&read), 0, "a cancel with no statement that runs stops nothing, now or later");
    let ticked = fx.timer.ticks();
    let running = read.clone();
    let answer = ferrobase_spawn::spawn_on(fx.rt.handle(), async move { running.all(vec![text(FOR_EVER)], vec![], long()).await });
    for _ in 0..8 {
        ticked.recv_timeout(HANG_GUARD).expect("the statement runs");
    }
    drop(ticked);
    read.canceller().cancel();
    let error =
        fx.run(async { tokio::time::timeout(HANG_GUARD, answer).await }).expect("the cancel ends the statement").unwrap().unwrap_err();
    assert_eq!(error.code, "aborted", "{error:?}");
    assert_eq!(fx.count(&read), 0, "the read goes on");
}

/// The clock reads of a request before its statement: the first is the hold check of the request, the second the start
/// of its work, after the assembly (the grant reads) and before the prepare.
const START_OF_THE_WORK: usize = 2;

/// A cancel that lands before the prepare of a statement (after the grant reads of its assembly) is kept: the statement
/// ends `aborted`. The timer is held, so only the cancel can end the statement.
#[test]
fn a_cancel_during_the_assembly_ends_the_statement_aborted() {
    let fx = open();
    let read = Arc::new(fx.begin());
    assert_eq!(fx.count(&read), 0);
    let (reached, release) = fx.timer.gate(START_OF_THE_WORK);
    let running = read.clone();
    let answer = ferrobase_spawn::spawn_on(fx.rt.handle(), async move { running.all(vec![text(FOR_EVER)], vec![], long()).await });
    reached.recv_timeout(HANG_GUARD).expect("the request reaches the start of its work");
    read.canceller().cancel();
    release.send(()).unwrap();
    let error =
        fx.run(async { tokio::time::timeout(HANG_GUARD, answer).await }).expect("the cancel ends the statement").unwrap().unwrap_err();
    assert_eq!(error.code, "aborted", "{error:?}");
    assert_eq!(fx.count(&read), 0, "the read goes on");
}

/// A drop of the handle before the prepare of a statement ends the read at once: its reader comes back to the pool, not
/// at the end of the work budget.
#[test]
fn a_drop_during_the_assembly_returns_the_reader_at_once() {
    let fx = open();
    let idle = fx.db.idle_readers_for_tests();
    let read = fx.begin();
    assert_eq!(fx.count(&read), 0);
    let (reached, release) = fx.timer.gate(START_OF_THE_WORK);
    // The task owns the handle: its abort drops the request and then the handle, as the end of a call does.
    let running = ferrobase_spawn::spawn_on(fx.rt.handle(), async move { read.all(vec![text(FOR_EVER)], vec![], long()).await });
    reached.recv_timeout(HANG_GUARD).expect("the request reaches the start of its work");
    running.abort();
    assert!(fx.run(running).unwrap_err().is_cancelled());
    release.send(()).unwrap();
    fx.wait_for_the_readers();
    assert_eq!(fx.db.idle_readers_for_tests(), idle, "the reader is back in the pool");
}

/// A stop round that lands after the prepare of a stream and before its first step still ends the statement: SQLite
/// clears an interrupt when the step of the first active statement starts, and the progress handler reads `stopped`.
#[test]
fn a_stop_round_before_the_first_step_ends_the_stream_with_server_busy() {
    let fx = open_with(MIB as u64);
    let read = Arc::new(fx.begin());
    fx.run(read.open(vec![text(FOR_EVER)], vec![], long())).unwrap();
    let (reached, release) = fx.timer.gate(START_OF_THE_WORK);
    let running = read.clone();
    let answer = ferrobase_spawn::spawn_on(fx.rt.handle(), async move { running.next(2).await });
    reached.recv_timeout(HANG_GUARD).expect("the batch reaches the start of its work");
    fx.grow_wal(64);
    release.send(()).unwrap();
    let error =
        fx.run(async { tokio::time::timeout(HANG_GUARD, answer).await }).expect("the round ends the statement").unwrap().unwrap_err();
    assert_eq!(error.code, "server_busy", "{error:?}");
    fx.wait_for_the_readers();
    assert_one_stopped_read(&fx);
}

#[test]
fn the_hold_end_gives_read_expired() {
    let fx = open();
    let idle = fx.db.idle_readers_for_tests();
    let read = fx.begin();
    assert_eq!(fx.count(&read), 0);
    fx.timer.advance(HOLD + Duration::from_secs(1));
    assert_eq!(fx.count_result(&read).unwrap_err().code, "read_expired");
    fx.wait_for_the_readers();
    assert_eq!(fx.db.idle_readers_for_tests(), idle, "the reader is back in the pool");
    let expired = fx.events("read_expired");
    assert_eq!(expired.len(), 1, "{expired:?}");
    assert_eq!(expired[0].level, tracing::Level::DEBUG);
    assert_eq!(fx.count_result(&read).unwrap_err().code, "read_expired", "each later request too");
}

#[test]
fn shutdown_ends_an_open_user_read() {
    let fx = open();
    let read = fx.begin();
    assert_eq!(fx.count(&read), 0);
    let db = fx.db.clone();
    let (sent, done) = mpsc::channel();
    let thread = ferrobase_spawn::spawn_thread(move || sent.send(db.shutdown()).unwrap());
    done.recv_timeout(HANG_GUARD).expect("shutdown returns").unwrap();
    thread.join().unwrap();
    assert_eq!(fx.count_result(&read).unwrap_err().code, "server_busy", "the read has ended");
}

#[test]
fn read_all_over_the_byte_cap_is_too_many_rows() {
    let fx = open();
    let read = fx.begin_with(ReadOptions { hold: HOLD, cap_bytes: 1024 });
    let (pieces, values) = numbers(1000);
    let error = fx.run(read.all(pieces, values, long())).unwrap_err();
    assert_eq!(error.code, "too_many_rows");
    assert!(error.message.contains("read.stream"), "{}", error.message);
    let (pieces, values) = numbers(3);
    assert_eq!(fx.run(read.all(pieces, values, long())).unwrap().len(), 3, "the twin: a small answer");
}

/// The byte cap counts the JSON text of the answer: a text of 600 quotes is 600 bytes in SQLite and 1,202 in JSON, so
/// with a cap of 1,024 it is `too_many_rows`, in `all` and in a stream; 600 plain bytes pass.
#[test]
fn the_byte_cap_counts_the_escaped_json() {
    let fx = open();
    let read = fx.begin_with(ReadOptions { hold: HOLD, cap_bytes: 1024 });
    let one = |body: &str| (vec![text("SELECT"), Piece::Value(0), text("AS v")], vec![SqlValue::Text(body.to_string())]);
    let (pieces, values) = one(&"\"".repeat(600));
    assert_eq!(fx.run(read.all(pieces.clone(), values.clone(), long())).unwrap_err().code, "too_many_rows", "all");
    fx.run(read.open(pieces, values, long())).unwrap();
    assert_eq!(fx.run(read.next(10)).unwrap_err().code, "too_many_rows", "a stream");
    let (pieces, values) = one(&"x".repeat(600));
    assert_eq!(fx.run(read.all(pieces, values, long())).unwrap().len(), 1, "the twin: 600 plain bytes");
}

#[test]
fn read_all_has_no_row_count() {
    let fx = open();
    let read = fx.begin();
    let (pieces, values) = numbers(20_000);
    assert_eq!(fx.run(read.all(pieces, values, long())).unwrap().len(), 20_000);
}

#[test]
fn a_stream_batch_holds_at_most_batch_rows_and_1_mib() {
    let fx = open();
    let read = fx.begin();
    let (pieces, values) = each_of(&serde_json::json!((0..10).collect::<Vec<_>>()));
    fx.run(read.open(pieces, values, long())).unwrap();
    assert_eq!(fx.run(read.next(3)).unwrap().unwrap().len(), 3);
    fx.run(read.close()).unwrap();

    let row = "x".repeat(300 * 1024);
    let (pieces, values) = each_of(&serde_json::json!(vec![row; 7]));
    fx.run(read.open(pieces, values, long())).unwrap();
    let mut sizes = Vec::new();
    while let Some(batch) = fx.run(read.next(1000)).unwrap() {
        sizes.push(batch.len());
    }
    assert_eq!(sizes, [3, 3, 1], "rows of 300 KiB: three fit in 1 MiB");

    let (pieces, values) = each_of(&serde_json::json!(["x".repeat(2 * MIB), "a", "b"]));
    fx.run(read.open(pieces, values, long())).unwrap();
    let first = fx.run(read.next(1000)).unwrap().unwrap();
    assert_eq!(first.len(), 1, "a row of 2 MiB comes alone");
    assert_eq!(first[0]["v"].as_str().map(str::len), Some(2 * MIB));
    assert_eq!(fx.run(read.next(1000)).unwrap().unwrap().len(), 2);
    assert_eq!(fx.run(read.next(1000)).unwrap(), None);
}

/// The bytes of a stream row are counted before its values are copied: a row over the cap of the read is
/// `too_many_rows`, also as the first row of a batch, and the stream closes.
#[test]
fn a_stream_row_over_the_cap_is_too_many_rows() {
    let fx = open();
    let read = fx.begin_with(ReadOptions { hold: HOLD, cap_bytes: 1024 });
    let columns = |count: usize| {
        let mut pieces = vec![text("SELECT")];
        for at in 0..count {
            let separator = if at + 1 < count { "," } else { "" };
            pieces.extend([Piece::Value(at), text(&format!("AS c{at}{separator}"))]);
        }
        (pieces, vec![SqlValue::Text("x".repeat(400)); count])
    };
    let (pieces, values) = columns(2);
    fx.run(read.open(pieces, values, long())).unwrap();
    assert_eq!(fx.run(read.next(10)).unwrap().unwrap().len(), 1, "the twin: a row of 2 columns of 400 bytes fits in 1 KiB");
    fx.run(read.close()).unwrap();
    let (pieces, values) = columns(4);
    fx.run(read.open(pieces, values, long())).unwrap();
    let error = fx.run(read.next(10)).unwrap_err();
    assert_eq!(error.code, "too_many_rows", "{}", error.message);
    assert_eq!(fx.run(read.next(10)).unwrap_err().code, "invalid_request", "the stream is closed");
}

#[test]
fn a_second_open_while_a_stream_is_open_is_invalid_request() {
    let fx = open();
    let read = fx.begin();
    let (pieces, values) = each_of(&serde_json::json!((0..10).collect::<Vec<_>>()));
    fx.run(read.open(pieces.clone(), values.clone(), long())).unwrap();
    assert_eq!(fx.run(read.next(2)).unwrap().unwrap().len(), 2);
    assert_eq!(fx.run(read.open(pieces, values, long())).unwrap_err().code, "invalid_request");
    assert_eq!(fx.count(&read), 0, "all runs beside the open stream");
    assert_eq!(fx.run(read.next(100)).unwrap().unwrap().len(), 8, "the first stream goes on");
}

#[test]
fn read_collections_are_the_exact_set() {
    let fx = open();
    let read = fx.begin();
    assert!(read.collections().is_empty());
    let pieces = vec![text("SELECT count(*) AS n FROM"), table("books/notes"), text("AS a,"), table("books/mine"), text("AS b")];
    fx.run(read.all(pieces, vec![], long())).unwrap();
    let expected = [name("books/grants"), name("books/mine"), name("books/notes")];
    assert_eq!(read.collections(), expected);
    fx.run(read.explain(vec![text("SELECT count(*) AS n FROM"), table("books/other"), text("AS o")], vec![])).unwrap();
    assert_eq!(read.collections(), expected, "explain counts nothing (ruling 28)");
}
