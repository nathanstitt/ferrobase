//! Task 2 of part 1e-6: the online copy of the database (facts B4 and B5, and C1 to C7).
//!
//! No test sleeps or polls. A write between two steps comes from a `CopyHooks` of the test, so the order is fixed.

use ferrobase_backup::BackupError;
use ferrobase_backup::copy::{BUSY_TRIES, COPY_STEP_PAGES, CopyHooks, DbCopy, Pacer, RESTARTS_BEFORE_WHOLE, copy_database, open_source};
use ferrobase_data::connection;
use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest as _, Sha256};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The longest that a copy may take in a test. It is a guard against a hang, never a measure of speed.
const HANG_GUARD: Duration = Duration::from_secs(60);

const PAGE_SIZE: u64 = 1024;

/// The writer of a source database: each write adds the same `n` to `a` and to `b` in one transaction.
struct PairWriter {
    conn: Mutex<Connection>,
    next: AtomicI64,
}

impl PairWriter {
    fn add_pair(&self) {
        let n = self.next.fetch_add(1, Ordering::SeqCst);
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction().unwrap();
        tx.execute("INSERT INTO a (n, pad) VALUES (?1, zeroblob(900))", [n]).unwrap();
        tx.execute("INSERT INTO b (n, pad) VALUES (?1, zeroblob(900))", [n]).unwrap();
        tx.commit().unwrap();
    }
}

/// A source database file `data.sqlite` with `rows` pairs, and its open writer.
fn source_db(dir: &Path, rows: i64, wal: bool) -> (PathBuf, Arc<PairWriter>) {
    let file = dir.join("data.sqlite");
    let conn = connection::open(&file).unwrap();
    conn.execute_batch("PRAGMA page_size = 1024; PRAGMA synchronous = OFF;").unwrap();
    if wal {
        conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get::<_, String>(0)).unwrap();
    }
    conn.execute_batch(
        "CREATE TABLE _meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);
         INSERT INTO _meta (key, value) VALUES ('database_id', 0x0102030405060708);
         CREATE TABLE a (n INTEGER, pad BLOB);
         CREATE TABLE b (n INTEGER, pad BLOB);",
    )
    .unwrap();
    let writer = Arc::new(PairWriter { conn: Mutex::new(conn), next: AtomicI64::new(0) });
    for _ in 0..rows {
        writer.add_pair();
    }
    (file, writer)
}

/// Counts the waits and does not wait.
#[derive(Default)]
struct CountPacer {
    calls: AtomicU32,
}

impl Pacer for CountPacer {
    fn busy_wait(&self) {
        self.calls.fetch_add(1, Ordering::SeqCst);
    }
}

/// Counts the waits, and at the wait number `at` ends the transaction of a second connection.
struct CommitAt {
    at: u32,
    calls: AtomicU32,
    other: Mutex<Option<Connection>>,
}

impl Pacer for CommitAt {
    fn busy_wait(&self) {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if call == self.at {
            let other = self.other.lock().unwrap().take().unwrap();
            other.execute_batch("COMMIT").unwrap();
        }
    }
}

/// Commits a pair after each step in `steps` (after every step when `steps` is `None`).
struct WriteAfter {
    writer: Arc<PairWriter>,
    steps: Option<Vec<u32>>,
}

impl CopyHooks for WriteAfter {
    fn after_step(&self, step: u32) {
        if self.steps.as_ref().is_none_or(|steps| steps.contains(&step)) {
            self.writer.add_pair();
        }
    }
}

/// Sets the cancel flag after the step `step`.
struct CancelAfter {
    step: u32,
    flag: Arc<AtomicBool>,
}

impl CopyHooks for CancelAfter {
    fn after_step(&self, step: u32) {
        if step == self.step {
            self.flag.store(true, Ordering::SeqCst);
        }
    }
}

/// Runs the copy on its own thread, so a hang ends the test with a message.
fn copy(
    source: Connection,
    dest: &Path,
    cancel: Arc<AtomicBool>,
    pacer: Arc<dyn Pacer>,
    hooks: Option<Arc<dyn CopyHooks>>,
) -> Result<DbCopy, BackupError> {
    let dest = dest.to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    ferrobase_spawn::spawn_thread(move || {
        let result = copy_database(&source, &dest, &cancel, &*pacer, hooks.as_deref());
        let _ = tx.send(result);
    });
    rx.recv_timeout(HANG_GUARD).expect("the copy ends")
}

fn plain_copy(file: &Path, dest: &Path, hooks: Option<Arc<dyn CopyHooks>>) -> Result<DbCopy, BackupError> {
    copy(open_source(file).unwrap(), dest, Arc::new(AtomicBool::new(false)), Arc::new(CountPacer::default()), hooks)
}

fn read_only(file: &Path) -> Connection {
    connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

fn count_and_sum(conn: &Connection, table: &str) -> (i64, i64) {
    let sql = match table {
        "a" => "SELECT count(*), coalesce(sum(n), 0) FROM a",
        _ => "SELECT count(*), coalesce(sum(n), 0) FROM b",
    };
    conn.query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?))).unwrap()
}

fn assert_consistent(file: &Path) {
    let conn = read_only(file);
    assert_eq!(count_and_sum(&conn, "a"), count_and_sum(&conn, "b"));
    let check: String = conn.query_row("PRAGMA integrity_check", [], |row| row.get(0)).unwrap();
    assert_eq!(check, "ok");
}

fn sha_hex(file: &Path) -> String {
    let mut bytes = Vec::new();
    std::fs::File::open(file).unwrap().read_to_end(&mut bytes).unwrap();
    data_encoding::HEXLOWER.encode(&Sha256::digest(&bytes))
}

fn side_files(dest: &Path) -> Vec<PathBuf> {
    ["-wal", "-shm", "-journal"]
        .iter()
        .map(|suffix| {
            let mut name = dest.as_os_str().to_owned();
            name.push(suffix);
            PathBuf::from(name)
        })
        .filter(|path| path.exists())
        .collect()
}

#[test]
fn b4_a_write_between_steps_restarts_the_copy() {
    let dir = ferrobase_testlog::private_tempdir();
    let (file, writer) = source_db(dir.path(), 50, true);
    let source = open_source(&file).unwrap();
    let mut dest = connection::open(dir.path().join("b4.sqlite")).unwrap();
    let backup = Backup::new(&source, &mut dest).unwrap();
    assert!(matches!(backup.step(1).unwrap(), StepResult::More));
    let after_first = backup.progress();
    assert!(matches!(backup.step(1).unwrap(), StepResult::More));
    let without_write = backup.progress();
    assert_eq!(without_write.remaining, after_first.remaining - 1, "a step with no write only moves forward");
    writer.add_pair();
    let result = backup.step(1).unwrap();
    assert!(matches!(result, StepResult::More), "a write does not make the step busy or locked");
    let restarted = backup.progress();
    assert!(restarted.remaining > without_write.remaining, "the copy restarted: {restarted:?} after {without_write:?}");
    assert!(restarted.pagecount > after_first.pagecount, "the write grew the file");
}

#[test]
fn b5_the_copy_needs_no_wal() {
    let dir = ferrobase_testlog::private_tempdir();
    let (file, _writer) = source_db(dir.path(), 20, true);
    let source = open_source(&file).unwrap();
    let dest_file = dir.path().join("b5.sqlite");
    let mut dest = connection::open(&dest_file).unwrap();
    {
        let backup = Backup::new(&source, &mut dest).unwrap();
        assert!(matches!(backup.step(-1).unwrap(), StepResult::Done));
    }
    dest.query_row("PRAGMA journal_mode = DELETE", [], |row| row.get::<_, String>(0)).unwrap();
    dest.close().unwrap();
    let mut header = [0_u8; 20];
    std::fs::File::open(&dest_file).unwrap().read_exact(&mut header).unwrap();
    assert_eq!((header[18], header[19]), (1, 1));
    assert!(side_files(&dest_file).is_empty());
}

#[test]
fn a_copy_is_whole_and_checked() {
    let dir = ferrobase_testlog::private_tempdir();
    let (file, _writer) = source_db(dir.path(), 3_000, true);
    let dest = dir.path().join("copy.sqlite");
    let done = plain_copy(&file, &dest, None).unwrap();
    assert!(done.steps > 1, "{done:?}");
    assert_eq!(done.restarts, 0);
    assert_eq!(done.path, dest);
    let conn = read_only(&dest);
    assert_eq!(count_and_sum(&conn, "a").0, 3_000);
    assert_eq!(count_and_sum(&conn, "b").0, 3_000);
    assert_eq!(done.database_id, "0102030405060708");
    assert_eq!(done.bytes, std::fs::metadata(&dest).unwrap().len());
    assert!(done.bytes > 3_000 * PAGE_SIZE);
    assert_eq!(done.sha256, sha_hex(&dest));
    assert!(side_files(&dest).is_empty());
    assert_eq!(std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(COPY_STEP_PAGES, 1_000);
}

#[test]
fn writes_between_steps_give_a_consistent_copy() {
    let dir = ferrobase_testlog::private_tempdir();
    let (file, writer) = source_db(dir.path(), 3_000, true);
    let hook: Arc<dyn CopyHooks> = Arc::new(WriteAfter { writer: Arc::clone(&writer), steps: Some(vec![1, 2]) });
    let dest = dir.path().join("copy.sqlite");
    let done = plain_copy(&file, &dest, Some(hook)).unwrap();
    assert!(done.restarts >= 1, "{done:?}");
    assert_consistent(&dest);
}

#[test]
fn with_no_write_there_is_no_restart() {
    let dir = ferrobase_testlog::private_tempdir();
    let (file, _writer) = source_db(dir.path(), 3_000, true);
    let done = plain_copy(&file, &dir.path().join("copy.sqlite"), None).unwrap();
    assert_eq!(done.restarts, 0);
}

#[test]
fn a_source_that_never_rests_ends_with_one_step() {
    let dir = ferrobase_testlog::private_tempdir();
    let (file, writer) = source_db(dir.path(), 3_000, true);
    let hook: Arc<dyn CopyHooks> = Arc::new(WriteAfter { writer, steps: None });
    let dest = dir.path().join("copy.sqlite");
    let done = plain_copy(&file, &dest, Some(hook)).unwrap();
    assert_eq!(done.restarts, RESTARTS_BEFORE_WHOLE);
    assert_consistent(&dest);
}

#[test]
fn busy_is_bounded() {
    let dir = ferrobase_testlog::private_tempdir();
    let (file, _writer) = source_db(dir.path(), 100, false);
    let source = open_source(&file).unwrap();
    let other = connection::open(&file).unwrap();
    other.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let dest = dir.path().join("copy.sqlite");
    let pacer = Arc::new(CountPacer::default());
    let result = copy(source, &dest, Arc::new(AtomicBool::new(false)), Arc::clone(&pacer) as Arc<dyn Pacer>, None);
    assert!(matches!(result, Err(BackupError::Busy)), "{result:?}");
    assert_eq!(pacer.calls.load(Ordering::SeqCst), BUSY_TRIES);
    assert!(!dest.exists());
    assert!(side_files(&dest).is_empty());
    drop(other);

    let source = open_source(&file).unwrap();
    let other = connection::open(&file).unwrap();
    other.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let pacer = Arc::new(CommitAt { at: 5, calls: AtomicU32::new(0), other: Mutex::new(Some(other)) });
    let done = copy(source, &dest, Arc::new(AtomicBool::new(false)), Arc::clone(&pacer) as Arc<dyn Pacer>, None).unwrap();
    assert_eq!(pacer.calls.load(Ordering::SeqCst), 5);
    assert_consistent(&done.path);
}

#[test]
fn a_cancel_stops_the_copy() {
    let dir = ferrobase_testlog::private_tempdir();
    let (file, _writer) = source_db(dir.path(), 3_000, true);
    let flag = Arc::new(AtomicBool::new(false));
    let hook: Arc<dyn CopyHooks> = Arc::new(CancelAfter { step: 1, flag: Arc::clone(&flag) });
    let dest = dir.path().join("copy.sqlite");
    let result = copy(open_source(&file).unwrap(), &dest, flag, Arc::new(CountPacer::default()), Some(hook));
    assert!(matches!(result, Err(BackupError::Cancelled)), "{result:?}");
    assert!(!dest.exists());
    assert!(side_files(&dest).is_empty());
}

#[test]
fn a_damaged_copy_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let (file, writer) = source_db(dir.path(), 200, true);
    let twin = plain_copy(&file, &dir.path().join("before.sqlite"), None);
    assert!(twin.is_ok(), "{twin:?}");

    drop(writer);
    let root: i64 =
        read_only(&file).query_row("SELECT rootpage FROM sqlite_schema WHERE type = 'index' LIMIT 1", [], |row| row.get(0)).unwrap();
    let mut raw = std::fs::OpenOptions::new().write(true).open(&file).unwrap();
    raw.seek(SeekFrom::Start((u64::try_from(root).unwrap() - 1) * PAGE_SIZE)).unwrap();
    raw.write_all(&[0_u8; 1024]).unwrap();
    raw.sync_all().unwrap();
    drop(raw);

    let dest = dir.path().join("after.sqlite");
    let result = plain_copy(&file, &dest, None);
    assert!(matches!(result, Err(BackupError::Integrity)), "{result:?}");
    assert!(!dest.exists());
    assert!(side_files(&dest).is_empty());
}

#[test]
fn the_destination_must_be_new() {
    let dir = ferrobase_testlog::private_tempdir();
    let (file, _writer) = source_db(dir.path(), 10, true);
    let dest = dir.path().join("copy.sqlite");
    std::fs::write(&dest, b"keep me").unwrap();
    let result = plain_copy(&file, &dest, None);
    assert!(matches!(result, Err(BackupError::Io(std::io::ErrorKind::AlreadyExists))), "{result:?}");
    assert_eq!(std::fs::read(&dest).unwrap(), b"keep me");
}

#[test]
fn a_missing_source_file_is_not_found() {
    let dir = ferrobase_testlog::private_tempdir();
    let result = open_source(&dir.path().join("none.sqlite"));
    assert!(matches!(result, Err(BackupError::Io(std::io::ErrorKind::NotFound))), "{:?}", result.err());
}
