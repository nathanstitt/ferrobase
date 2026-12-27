//! The controlled WAL checkpoint (plan 2d-3 ruling 30): the writer connection runs no checkpoint; a commit of 1,000 frames
//! or more asks the checkpoint task of its own database, which runs `PASSIVE`, or `RESTART` from 4,000 frames. Each wait is
//! on a notice of `on_checkpoint` (or `on_checkpoint_busy`) or on the return of a write; `HANG_GUARD` bounds a wait only on
//! the failure path. Each frame count comes from the page size of the database, and each WAL size is the length of the
//! `-wal` file in frames of page size + 24 bytes.
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use ferrobase_data::{
    Authority, CheckpointEvent, CheckpointMode, CollectionName, Database, Durability, Op, Options, PackageName, Row, Schema, Value, test_id,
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

/// The longest wait for an event that must come; a test that waits longer has hung, and fails.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// The bytes of the WAL header, before the first frame.
const WAL_HEADER: u64 = 32;

/// The bytes of a frame header, before its page.
const FRAME_HEADER: u64 = 24;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("wal").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("wal/notes").unwrap()
}

/// A database with the notices of its checkpoint task, of its busy calls, and the sender of its gate.
struct Fx {
    db: Option<Arc<Database>>,
    dir: tempfile::TempDir,
    rows: Arc<AtomicUsize>,
    notices: mpsc::Receiver<CheckpointEvent>,
    busy: mpsc::Receiver<()>,
    gate: Option<mpsc::Sender<()>>,
    /// With `hold_notices`: each notice waits for one message here before the task goes on to its drain.
    release: Option<mpsc::Sender<()>>,
    page: u64,
}

/// What a test sets on the database.
#[derive(Clone, Copy)]
struct Setup {
    gated: bool,
    mode: CheckpointMode,
    busy_timeout_ms: Option<u32>,
    /// The bound of the writer's wait behind a `RESTART`; `None`: the busy wait of the checkpoint connection.
    restart_wait_ms: Option<u32>,
    /// Each notice of the task waits for [`Fx::release_notice`], so that a test acts between a checkpoint and the drain
    /// of the asks after it.
    hold_notices: bool,
}

const PLAIN: Setup =
    Setup { gated: false, mode: CheckpointMode::Controlled, busy_timeout_ms: None, restart_wait_ms: None, hold_notices: false };
/// A task that runs a checkpoint only at `open_gate`. The writer does not wait behind its `RESTART`: a held task would
/// hold each commit from 4,000 frames for the whole bound.
const GATED: Setup = Setup { gated: true, restart_wait_ms: Some(0), ..PLAIN };

fn open(setup: Setup) -> Fx {
    events::start();
    let dir = ferrobase_testlog::private_tempdir();
    let (noticed, notices) = mpsc::channel();
    let (busied, busy) = mpsc::channel();
    let (gate, held) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let released = setup.hold_notices.then_some(Mutex::new(released));
    let noticed = Mutex::new(noticed);
    let busied = Mutex::new(busied);
    let options = Options {
        durability: Durability::Off,
        on_checkpoint: Some(Box::new(move |event: &CheckpointEvent| {
            let _ = noticed.lock().unwrap().send(*event);
            // A closed release channel does not hold the task.
            if let Some(released) = &released {
                let _ = released.lock().unwrap().recv();
            }
        })),
        on_checkpoint_busy: Some(Box::new(move || {
            let _ = busied.lock().unwrap().send(());
        })),
        checkpoint_gate: setup.gated.then_some(held),
        checkpoint: setup.mode,
        checkpoint_busy_timeout_ms: setup.busy_timeout_ms,
        checkpoint_restart_wait_ms: setup.restart_wait_ms,
        ..Options::default()
    };
    let db = Database::open(dir.path(), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let page: i64 = db.with_writer(|conn| conn.query_row("PRAGMA page_size", [], |r| r.get(0))).unwrap().unwrap();
    let page = u64::try_from(page).unwrap();
    Fx {
        db: Some(Arc::new(db)),
        dir,
        rows: Arc::new(AtomicUsize::new(0)),
        notices,
        busy,
        gate: setup.gated.then_some(gate),
        release: setup.hold_notices.then_some(release),
        page,
    }
}

/// The length of the WAL file `wal` in frames of `page` bytes.
fn frames_of(wal: &Path, page: u64) -> u64 {
    let length = std::fs::metadata(wal).map_or(0, |m| m.len());
    length.saturating_sub(WAL_HEADER) / (page + FRAME_HEADER)
}

/// One commit of one small row, the row numbered by `rows`.
fn commit_on(db: &Database, rows: &AtomicUsize) {
    let next = rows.fetch_add(1, Ordering::SeqCst);
    let row: Row =
        [("id".to_string(), Value::Text(test_id(&format!("n{next}")))), ("body".to_string(), Value::Text(format!("row {next}")))]
            .into_iter()
            .collect();
    db.write_as(&Authority::Full, vec![Op::Insert { collection: notes(), row }]).unwrap();
}

impl Fx {
    fn db(&self) -> &Database {
        self.db.as_deref().unwrap()
    }

    fn wal(&self) -> PathBuf {
        self.dir.path().join("data.sqlite-wal")
    }

    /// The length of the `-wal` file in frames.
    fn frames(&self) -> u64 {
        frames_of(&self.wal(), self.page)
    }

    /// One commit of one small row. When it returns, the writer has not yet asked for its frames: see [`Fx::settle`].
    fn commit(&self) {
        commit_on(self.db(), &self.rows);
    }

    /// [`Fx::fill`] on a thread of its own: a commit that waits for the checkpoint task fails the test by `HANG_GUARD`
    /// and not by a hang. Gives the frames, or the error of the wait.
    fn fill_off_thread(&self, frames: u64, bound: usize) -> Result<u64, mpsc::RecvTimeoutError> {
        let (db, rows, wal, page) = (self.db.clone().unwrap(), self.rows.clone(), self.wal(), self.page);
        let (filled, done) = mpsc::channel();
        let _thread = ferrobase_spawn::spawn_thread(move || {
            for _ in 0..bound {
                if frames_of(&wal, page) >= frames {
                    break;
                }
                commit_on(&db, &rows);
            }
            // The fixture closes the database: this thread holds it no longer when the test goes on.
            drop(db);
            let _ = filled.send(());
        });
        done.recv_timeout(HANG_GUARD)?;
        self.settle();
        Ok(self.frames())
    }

    /// Waits until the writer has handled the last commit, its ask included: a writer command runs after it. The command
    /// commits nothing (a store write of a document that is not there rolls back); a `with_writer` closure would commit
    /// its own marker frames after the ask, and the next ask would count them.
    fn settle(&self) {
        let none = ferrobase_data::yjs::DocumentId::from(test_id("no-document"));
        let answer = self.db().yjs_mark_text(&none, 0);
        assert!(matches!(answer, Err(ferrobase_data::yjs::StoreError::UnknownDocument(_))), "{answer:?}");
    }

    /// Commits until the WAL file holds at least `frames` frames, at most `bound` commits; gives the frames.
    fn fill(&self, frames: u64, bound: usize) -> u64 {
        for _ in 0..bound {
            if self.frames() >= frames {
                break;
            }
            self.commit();
        }
        self.settle();
        self.frames()
    }

    /// Lets the held task run one checkpoint.
    fn open_gate(&self) {
        self.gate.as_ref().unwrap().send(()).unwrap();
    }

    /// Lets the task go on after the notice that it holds.
    fn release_notice(&self) {
        self.release.as_ref().unwrap().send(()).unwrap();
    }

    /// The next notice of the task; none within `HANG_GUARD` fails the test by an assertion.
    fn notice(&self) -> CheckpointEvent {
        let notice = self.notices.recv_timeout(HANG_GUARD);
        assert!(notice.is_ok(), "no checkpoint notice came: {notice:?}");
        notice.unwrap_or_else(|_| unreachable!())
    }

    /// A connection of the test to the database file, which runs no checkpoint of its own.
    fn connection(&self) -> rusqlite::Connection {
        let conn = ferrobase_data::connection::open(self.dir.path().join("data.sqlite")).unwrap();
        conn.execute_batch("PRAGMA wal_autocheckpoint = 0").unwrap();
        conn
    }
}

impl Drop for Fx {
    fn drop(&mut self) {
        // A held task waits on its gate: the gate closes before the database joins the task.
        self.gate = None;
        self.release = None;
        self.db = None;
    }
}

/// The frames of `event`'s result: busy, log, checkpointed.
fn result(event: &CheckpointEvent) -> (i32, i32, i32) {
    assert!(event.result.is_some(), "the checkpoint failed: {event:?}");
    event.result.unwrap_or_default()
}

#[test]
fn a_writer_commit_runs_no_checkpoint() {
    let fx = open(GATED);
    assert_eq!(fx.db().writer_autocheckpoint_read_back(), 0);
    let filled = fx.fill_off_thread(3_000, 3_000);
    assert!(filled.is_ok(), "a commit waited for the held task: {filled:?}");
    let frames = filled.unwrap_or_default();
    assert!(frames >= 3_000, "the writer ran no checkpoint, so the WAL holds each frame: {frames}");
    assert!(fx.notices.try_recv().is_err(), "the held task ran no checkpoint");
}

/// The refuse case of WC1: SQLite's own auto-checkpoint keeps the WAL below 3,000 frames over the same commits.
#[test]
fn the_sqlite_default_checkpoints_on_commit() {
    let fx = open(Setup { mode: CheckpointMode::SqliteDefault, ..GATED });
    assert_eq!(fx.db().writer_autocheckpoint_read_back(), 1_000);
    let frames = fx.fill(3_000, 3_000);
    assert!(frames < 3_000, "{frames}");
    assert!(fx.notices.try_recv().is_err(), "SQLite's own mode has no task");
}

#[test]
fn a_commit_of_1000_frames_asks_for_a_passive_checkpoint() {
    let fx = open(PLAIN);
    let mut before = fx.frames();
    while fx.frames() < 1_000 {
        before = fx.frames();
        fx.commit();
    }
    fx.settle();
    let after = fx.frames();
    assert!(before < 1_000, "{before}");
    // The probe: the first notice is the ask of the commit that passed 1,000 frames, so no commit below asked.
    let event = fx.notice();
    let asked = u64::try_from(event.asked_frames).unwrap();
    assert!((1_000..=after).contains(&asked), "{asked} {after}");
    assert!(!event.restart);
    assert_eq!(result(&event).0, 0);
}

#[test]
fn a_restart_runs_from_4000_frames_and_the_wal_starts_again() {
    let fx = open(GATED);
    let frames = fx.fill(4_000, 10_000);
    assert!(frames >= 4_000, "{frames}");
    fx.open_gate();
    let event = fx.notice();
    assert_eq!(u64::try_from(event.asked_frames).unwrap(), frames);
    assert!(event.restart);
    let (busy, log, checkpointed) = result(&event);
    assert_eq!((busy, log), (0, checkpointed));
    let length = fx.frames();
    fx.commit();
    assert_eq!(fx.frames(), length, "the WAL starts again from its beginning");
}

/// The twin of WC3: below 4,000 frames the checkpoint is `PASSIVE`.
#[test]
fn below_4000_frames_the_checkpoint_is_passive() {
    let fx = open(GATED);
    let frames = fx.fill(3_950, 10_000);
    assert!((3_950..4_000).contains(&frames), "{frames}");
    fx.open_gate();
    let event = fx.notice();
    assert_eq!(u64::try_from(event.asked_frames).unwrap(), frames);
    assert!(!event.restart);
}

/// The task runs a `RESTART` while a write of a test connection holds the lock. The test commits its write when the
/// `RESTART` waits on the lock, or (`commit_after_the_checkpoint`) only after the checkpoint ended, so that a `RESTART`
/// that gave up cannot see the write in either order. Gives the notice, and the WAL length in frames before and after
/// the next writer commit.
fn restart_through_a_write(setup: Setup, commit_after_the_checkpoint: bool) -> (CheckpointEvent, u64, u64) {
    let fx = open(setup);
    assert!(fx.fill(4_000, 10_000) >= 4_000);
    let writer = fx.connection();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    writer.execute("INSERT INTO wal_notes (id, body) VALUES (?1, 'held')", [test_id("held")]).unwrap();
    fx.open_gate();
    let waited = fx.busy.recv_timeout(HANG_GUARD);
    assert!(waited.is_ok(), "the RESTART waits on the lock: {waited:?}");
    let event = if commit_after_the_checkpoint {
        let event = fx.notice();
        writer.execute_batch("COMMIT").unwrap();
        event
    } else {
        writer.execute_batch("COMMIT").unwrap();
        fx.notice()
    };
    let length = fx.frames();
    fx.commit();
    (event, length, fx.frames())
}

#[test]
fn a_restart_waits_for_a_write_and_then_resets_the_wal() {
    let (event, before, after) = restart_through_a_write(GATED, false);
    assert!(event.restart);
    let (busy, log, checkpointed) = result(&event);
    assert_eq!((busy, log), (0, checkpointed));
    assert_eq!(after, before, "the next commit writes from the start of the WAL file");
}

/// The refuse twin of WC4: with no busy wait the `RESTART` gives up while the write holds the lock, and the WAL does not
/// start again. The write commits after the checkpoint ended: a `RESTART` with no wait ends before the test could commit.
#[test]
fn a_restart_with_no_busy_wait_does_not_reset_the_wal() {
    let (event, before, after) = restart_through_a_write(Setup { busy_timeout_ms: Some(0), ..GATED }, true);
    assert!(event.restart);
    assert_eq!(result(&event).0, 1);
    assert!(after > before, "the WAL grows: {before} {after}");
}

#[test]
fn each_database_owns_its_checkpoint_task() {
    let a = open(GATED);
    let b = open(PLAIN);
    let a_frames = a.fill(3_000, 10_000);
    let b_frames = b.fill(1_000, 10_000);
    assert!(a_frames >= 3_000 && b_frames < 2_000, "{a_frames} {b_frames}");
    let event = b.notice();
    let asked = u64::try_from(event.asked_frames).unwrap();
    assert!((1_000..=b_frames).contains(&asked), "B's notice names B's frames: {asked} {b_frames}");
    assert!(a.notices.try_recv().is_err(), "A's task is held: {a_frames}");
    // The drop of A ends A's task: its notice callback is dropped with it. The closed gate lets the task run the checkpoint
    // that it held.
    let mut a = a;
    let a_notices = std::mem::replace(&mut a.notices, mpsc::channel().1);
    drop(a);
    let ended = loop {
        if let Err(end) = a_notices.recv_timeout(HANG_GUARD) {
            break end;
        }
    };
    assert_eq!(ended, mpsc::RecvTimeoutError::Disconnected, "A's task ended");
    b.fill(b_frames + 1_000, 10_000);
    let event = b.notice();
    assert!(event.asked_frames >= 1_000);
}

#[test]
fn a_restart_that_a_reader_holds_returns_busy_after_the_wait_and_the_writer_goes_on() {
    let fx = open(GATED);
    assert!(fx.fill(4_000, 10_000) >= 4_000);
    let reader = fx.connection();
    reader.execute_batch("BEGIN").unwrap();
    let _: i64 = reader.query_row("SELECT count(*) FROM wal_notes", [], |r| r.get(0)).unwrap();
    fx.commit();
    fx.settle();
    fx.open_gate();
    let event = fx.notice();
    assert!(event.restart);
    assert_eq!(result(&event).0, 1, "the RESTART gave up at the end of its busy wait");
    fx.commit();
    reader.execute_batch("COMMIT").unwrap();
}

/// The pass twin of WC6: with no reader the `RESTART` checkpoints the whole WAL.
#[test]
fn a_restart_with_no_reader_checkpoints_the_whole_wal() {
    let fx = open(GATED);
    assert!(fx.fill(4_000, 10_000) >= 4_000);
    fx.open_gate();
    let event = fx.notice();
    assert!(event.restart);
    let (busy, log, checkpointed) = result(&event);
    assert_eq!((busy, log), (0, checkpointed));
}

/// The most commits of each thread of the test of nonstop writes: some cycles of 4,000 frames of small rows.
const NONSTOP_COMMITS: usize = 10_000;

/// The threads of the test of nonstop writes: with more than one, the queue of the writer is never empty.
const NONSTOP_THREADS: usize = 4;

/// The frames above 4,000 that the test of nonstop writes allows: the commits of the writer commands that the queue
/// holds when the `RESTART` is asked, a few frames each.
const NONSTOP_SLACK: u64 = 64;

/// Ruling 91: from 4,000 frames the writer waits before its next command until the `RESTART` has run. Writes from
/// [`NONSTOP_THREADS`] threads, so that the writer always has a command, do not keep the `RESTART` from the lock: the
/// WAL starts again each cycle, and its file stays near 4,000 frames.
#[test]
fn nonstop_writes_start_the_wal_again_near_4000_frames() {
    let fx = open(PLAIN);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let largest = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (ended, ends) = mpsc::channel();
    for _ in 0..NONSTOP_THREADS {
        let (db, rows, wal, page) = (fx.db.clone().unwrap(), fx.rows.clone(), fx.wal(), fx.page);
        let (stop, largest, ended) = (stop.clone(), largest.clone(), ended.clone());
        let _thread = ferrobase_spawn::spawn_thread(move || {
            for _ in 0..NONSTOP_COMMITS {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                commit_on(&db, &rows);
                largest.fetch_max(frames_of(&wal, page), Ordering::SeqCst);
            }
            drop(db);
            let _ = ended.send(());
        });
    }
    drop(ended);
    let mut restarts = 0;
    while restarts < 2 {
        let Ok(event) = fx.notices.recv_timeout(HANG_GUARD) else { break };
        if event.restart && event.result.is_some_and(|(busy, _, _)| busy == 0) {
            restarts += 1;
        }
    }
    stop.store(true, Ordering::SeqCst);
    while ends.recv_timeout(HANG_GUARD).is_ok() {}
    let largest = largest.load(Ordering::SeqCst);
    assert!(restarts >= 2, "the WAL started again {restarts} times; it has {largest} frames");
    assert!(largest <= 4_000 + NONSTOP_SLACK, "the WAL file has {largest} frames");
}

/// Ruling 91 (I2 of its review): the commit after the one that passed 4,000 frames does not run before the `RESTART`,
/// and then writes from the start of the WAL. The task is held, so the order does not rest on the speed of the platform.
#[test]
fn the_next_commit_waits_for_the_restart_and_the_wal_starts_again() {
    let fx = open(Setup { gated: true, restart_wait_ms: Some(5_000), ..PLAIN });
    fill_to_restart(&fx);
    let length = fx.frames();
    let (db, rows) = (fx.db.clone().unwrap(), fx.rows.clone());
    let (done, ended) = mpsc::channel();
    let _thread = ferrobase_spawn::spawn_thread(move || {
        commit_on(&db, &rows);
        drop(db);
        let _ = done.send(());
    });
    assert_eq!(ended.recv_timeout(Duration::from_millis(200)), Err(mpsc::RecvTimeoutError::Timeout), "the commit ran before the RESTART");
    fx.open_gate();
    let event = fx.notice();
    assert!(event.restart, "{event:?}");
    assert_eq!(result(&event).0, 0, "{event:?}");
    assert!(ended.recv_timeout(HANG_GUARD).is_ok(), "the commit ran after the RESTART");
    assert_eq!(fx.frames(), length, "the commit wrote from the start of the WAL");
    assert!(restart_waits_ended(&fx).is_empty());
}

/// Ruling 91 (M5 of its review): an ask that the drain after a `PASSIVE` drops, while the writer waits for its
/// `RESTART`, still gets the `RESTART`: no commit comes to ask again.
#[test]
fn a_dropped_ask_of_a_waiting_writer_gets_its_restart() {
    let fx = open(Setup { restart_wait_ms: Some(30_000), hold_notices: true, ..PLAIN });
    // The first notice is a `PASSIVE` below 4,000 frames; the task holds it, and drains only after the release.
    for _ in 0..10_000 {
        if fx.frames() >= 1_000 {
            break;
        }
        fx.commit();
    }
    let passive = fx.notice();
    assert!(!passive.restart, "{passive:?}");
    // These commits ask while the task holds its notice; the last one passes 4,000 frames, and the writer waits.
    fill_to_restart(&fx);
    let length = fx.frames();
    let (db, rows) = (fx.db.clone().unwrap(), fx.rows.clone());
    let (done, ended) = mpsc::channel();
    let _thread = ferrobase_spawn::spawn_thread(move || {
        commit_on(&db, &rows);
        drop(db);
        let _ = done.send(());
    });
    fx.release_notice();
    let event = fx.notice();
    assert!(event.restart, "the task ran the RESTART of the dropped ask: {event:?}");
    fx.release_notice();
    assert!(ended.recv_timeout(HANG_GUARD).is_ok());
    assert_eq!(fx.frames(), length, "the commit wrote from the start of the WAL");
    assert!(restart_waits_ended(&fx).is_empty());
}

/// The warnings of `fx`'s writer that its wait behind a `RESTART` ended with no new start of the WAL.
fn restart_waits_ended(fx: &Fx) -> Vec<events::Logged> {
    events::with_field("wal", &fx.wal().display().to_string())
        .into_iter()
        .filter(|e| e.level == tracing::Level::WARN && e.fields.get("event").is_some_and(|v| v == "wal_restart_wait_ended"))
        .collect()
}

/// Commits until the WAL file holds 4,000 frames: the last commit asks for a `RESTART`, and the writer then waits.
fn fill_to_restart(fx: &Fx) {
    for _ in 0..10_000 {
        if fx.frames() >= 4_000 {
            break;
        }
        fx.commit();
    }
    assert!(fx.frames() >= 4_000);
}

/// Ruling 91: with a reader that holds the `RESTART`, the writer's wait ends at its bound (the busy wait of the
/// checkpoint connection, as the `RESTART` gives up at the same time), with a warning, and the writes go on.
#[test]
fn the_writer_waits_behind_a_restart_that_a_reader_holds_up_to_its_bound() {
    let fx = open(Setup { busy_timeout_ms: Some(1_000), ..PLAIN });
    let reader = fx.connection();
    reader.execute_batch("BEGIN").unwrap();
    let _: i64 = reader.query_row("SELECT count(*) FROM wal_notes", [], |r| r.get(0)).unwrap();
    fill_to_restart(&fx);
    let started = Instant::now();
    fx.commit();
    let waited = started.elapsed();
    assert!(waited < Duration::from_secs(4), "the writer went on after the bound of 1 s: {waited:?}");
    let ended = restart_waits_ended(&fx);
    assert_eq!(ended.len(), 1, "the writer waited, and warned that the WAL did not start again: {ended:?}");
    // No new wait before 4,000 more frames: not after a commit, and not after a command that commits nothing (I1 of the
    // review of ruling 91).
    fx.commit();
    fx.settle();
    fx.commit();
    fx.settle();
    let ended = restart_waits_ended(&fx);
    assert_eq!(ended.len(), 1, "the writer waited again: {ended:?}");
    reader.execute_batch("COMMIT").unwrap();
}

/// Ruling 91: the wait has a bound also when the `RESTART` does not run at all (a held task). The commit runs on a
/// thread of its own, so that a wait with no bound fails by `HANG_GUARD` and not by a hang.
#[test]
fn the_writer_wait_ends_at_its_bound_when_no_restart_runs() {
    let bound = Duration::from_millis(300);
    let fx = open(Setup { gated: true, restart_wait_ms: Some(300), ..PLAIN });
    fill_to_restart(&fx);
    let (db, rows) = (fx.db.clone().unwrap(), fx.rows.clone());
    let (done, ended) = mpsc::channel();
    let started = Instant::now();
    let _thread = ferrobase_spawn::spawn_thread(move || {
        commit_on(&db, &rows);
        drop(db);
        let _ = done.send(());
    });
    let answer = ended.recv_timeout(HANG_GUARD);
    let waited = started.elapsed();
    assert!(answer.is_ok(), "the commit waited for the held task with no bound: {answer:?}");
    // The wait began when the last commit of the fill returned, a little before `started`.
    assert!(waited >= bound - Duration::from_millis(50), "the writer waited behind the RESTART: {waited:?}");
    assert_eq!(restart_waits_ended(&fx).len(), 1);
}
