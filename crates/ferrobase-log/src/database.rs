//! The log database `<data>/db/logs.sqlite` (rulings 2 to 5): how it is opened or made, and the writer that fills it.
//!
//! The text of each statement is static; each value is bound. An error holds a fixed text and a path, never a line.

use std::fs::{self, DirBuilder, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};

use ferrobase_data::Clock;
use rusqlite::{Connection, ErrorCode, OpenFlags, params};
use serde_json::{Map, Value, json};
use tracing::level_filters::LevelFilter;

use crate::line::{Line, level_name};

/// The file name of the log database.
pub const LOG_FILE: &str = "logs.sqlite";
/// The lines that the queue holds.
pub const CHANNEL_LINES: usize = 10_000;
/// The most lines that the writer puts in one transaction.
pub const BATCH_LINES: usize = 500;
/// The shortest time between two drop reports, in milliseconds of the clock.
pub const DROP_REPORT_MS: i64 = 60_000;
/// The shortest time between two trims, in milliseconds of the clock.
pub const TRIM_EVERY_MS: i64 = 3_600_000;

/// The bytes that the queue may hold (the sizes of its lines, `Line::size`); a line over it is dropped and counted.
pub const QUEUE_BYTES: usize = 64 * 1024 * 1024;
/// The rows that one transaction of the trim deletes (bound as `?2` of `TRIM_SQL`).
const TRIM_STEP: usize = 10_000;
const DAY_MS: i64 = 86_400_000;
/// The target of the lines that the delivery makes about itself.
const OWN_TARGET: &str = "ferrobase::log";
/// The text of a drop report row and of its `warn` line.
const DROP_MESSAGE: &str = "log_lines_dropped";

const SCHEMA: &str = "
    PRAGMA journal_mode = WAL;
    PRAGMA synchronous = NORMAL;
    CREATE TABLE IF NOT EXISTS logs (
        id INTEGER PRIMARY KEY,
        at INTEGER NOT NULL,
        level TEXT NOT NULL,
        target TEXT NOT NULL,
        message TEXT NOT NULL,
        fields TEXT NOT NULL,
        spans TEXT NOT NULL,
        request_id TEXT
    ) STRICT;
    CREATE INDEX IF NOT EXISTS logs_at ON logs (at);
    CREATE INDEX IF NOT EXISTS logs_request ON logs (request_id) WHERE request_id IS NOT NULL;
    PRAGMA user_version = 1;
";
const INSERT_SQL: &str = "INSERT INTO logs (at, level, target, message, fields, spans, request_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";
const TRIM_SQL: &str = "DELETE FROM logs WHERE id IN (SELECT id FROM logs WHERE at < ?1 ORDER BY id LIMIT ?2)";
const TABLES_SQL: &str = "SELECT count(*) FROM sqlite_master";
/// The flags of the checks of an existing entry: a link is not followed and a FIFO does not block the open.
const CHECK_FLAGS: i32 = libc::O_NOFOLLOW | libc::O_NONBLOCK;

/// `<data>/db/logs.sqlite`.
#[must_use]
pub fn log_file(data: &Path) -> PathBuf {
    data.join("db").join(LOG_FILE)
}

/// The settings of the log database: its lowest level (never `OFF` here) and the days that a line is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DatabaseConfig {
    /// The lowest level that is stored.
    pub level: LevelFilter,
    /// The days that a line is kept.
    pub keep_days: u32,
}

/// An error of the log database: a fixed text and the path, never a line.
#[derive(Debug, thiserror::Error)]
pub enum LogError {
    /// The file or its directory breaks a rule of ruling 3.
    #[error("{path}: {rule}")]
    File {
        /// The path that breaks the rule.
        path: PathBuf,
        /// The rule, as a fixed text.
        rule: &'static str,
    },
    /// SQLite refuses the file.
    #[error("the log database {path} cannot be used: {message}")]
    Sqlite {
        /// The file.
        path: PathBuf,
        /// The text of SQLite (it names no value of a line).
        message: String,
    },
    /// There is no file.
    #[error("no log database at {0}: serve writes it when log.sqliteLevel is not off")]
    Missing(PathBuf),
    /// A refusal with a fixed text.
    #[error("{0}")]
    Query(&'static str),
}

/// What a writer takes from the queue.
pub(crate) enum Message {
    Line(Line),
    /// The writer answers on the channel when each line before this message is written.
    Flush(SyncSender<()>),
    Stop,
}

/// A line that the open makes about the file; the layer emits it when the database is on.
#[derive(Clone, Copy)]
pub(crate) enum Note {
    ModeFixed,
    Replaced,
}

impl Note {
    pub(crate) fn emit(self) {
        match self {
            Note::ModeFixed => tracing::warn!(target: "ferrobase::log", "log_file_mode_fixed"),
            Note::Replaced => tracing::warn!(target: "ferrobase::log", "log_database_replaced"),
        }
    }
}

/// An opened log database.
pub(crate) struct Opened {
    pub(crate) conn: Connection,
    pub(crate) notes: Vec<Note>,
}

pub(crate) fn file_error(path: &Path, rule: &'static str) -> LogError {
    LogError::File { path: path.to_path_buf(), rule }
}

pub(crate) fn sqlite_error(path: &Path, error: &rusqlite::Error) -> LogError {
    LogError::Sqlite { path: path.to_path_buf(), message: error.to_string() }
}

/// Checks `db/`, or makes it with mode 0700. `owner` is the user id of the data directory. An existing `db/` with group
/// or other bits gets mode 0700 through the open handle, as the file does.
fn check_directory(db: &Path, owner: u32, notes: &mut Vec<Note>) -> Result<(), LogError> {
    let meta = match fs::symlink_metadata(db) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return DirBuilder::new().mode(0o700).create(db).map_err(|_| file_error(db, "cannot be made"));
        }
        Err(_) => return Err(file_error(db, "cannot be read")),
        Ok(meta) => meta,
    };
    if meta.file_type().is_symlink() {
        return Err(file_error(db, "is a link; a link is never followed"));
    }
    if !meta.is_dir() {
        return Err(file_error(db, "is not a directory"));
    }
    if meta.uid() != owner {
        return Err(file_error(db, "belongs to another user than the data directory"));
    }
    let handle = OpenOptions::new()
        .read(true)
        .custom_flags(CHECK_FLAGS | libc::O_DIRECTORY)
        .open(db)
        .map_err(|_| file_error(db, "cannot be read"))?;
    let opened = handle.metadata().map_err(|_| file_error(db, "cannot be read"))?;
    if !opened.is_dir() || opened.dev() != meta.dev() || opened.ino() != meta.ino() {
        return Err(file_error(db, "changed while it was checked"));
    }
    if opened.mode() & 0o077 != 0 {
        handle.set_permissions(fs::Permissions::from_mode(0o700)).map_err(|_| file_error(db, "cannot get mode 0700"))?;
        notes.push(Note::ModeFixed);
    }
    Ok(())
}

/// Makes the file, never through a link (`O_EXCL`), with mode 0600.
fn create_file(file: &Path) -> Result<(), LogError> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)
        .map(drop)
        .map_err(|_| file_error(file, "cannot be made; it exists already or the directory is not writable"))
}

/// Checks the file, or makes it. An existing file with group or other bits gets mode 0600 through the open handle, so
/// a swap of the path between the check and the change does not move the change to another file.
fn check_file(file: &Path, owner: u32, notes: &mut Vec<Note>) -> Result<(), LogError> {
    let meta = match fs::symlink_metadata(file) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return create_file(file),
        Err(_) => return Err(file_error(file, "cannot be read")),
        Ok(meta) => meta,
    };
    if meta.file_type().is_symlink() {
        return Err(file_error(file, "is a link; a link is never followed"));
    }
    if !meta.is_file() {
        return Err(file_error(file, "is not a regular file"));
    }
    if meta.uid() != owner {
        return Err(file_error(file, "belongs to another user than the data directory"));
    }
    let handle = OpenOptions::new().read(true).custom_flags(CHECK_FLAGS).open(file).map_err(|_| file_error(file, "cannot be read"))?;
    let opened = handle.metadata().map_err(|_| file_error(file, "cannot be read"))?;
    if !opened.is_file() || opened.dev() != meta.dev() || opened.ino() != meta.ino() {
        return Err(file_error(file, "changed while it was checked"));
    }
    // A second name would let the pages of the log reach another file.
    if opened.nlink() != 1 {
        return Err(file_error(file, "has more than one name (a hard link)"));
    }
    if opened.mode() & 0o077 != 0 {
        handle.set_permissions(fs::Permissions::from_mode(0o600)).map_err(|_| file_error(file, "cannot get mode 0600"))?;
        notes.push(Note::ModeFixed);
    }
    Ok(())
}

/// The `-wal` and `-shm` files of `file` are never links.
fn check_sidecars(file: &Path) -> Result<(), LogError> {
    for suffix in ["-wal", "-shm"] {
        let mut name = file.as_os_str().to_owned();
        name.push(suffix);
        let path = PathBuf::from(name);
        if fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return Err(file_error(&path, "is a link; a link is never followed"));
        }
    }
    Ok(())
}

fn connect(file: &Path) -> Result<Connection, LogError> {
    // No `CREATE` (the file exists), no URI (the path is a name), and no link for the last part of the path.
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    ferrobase_data::connection::open_with_flags(file, flags).map_err(|error| sqlite_error(file, &error))
}

/// True for the answer of SQLite to a file that is not a database.
fn is_not_a_database(error: &rusqlite::Error) -> bool {
    error.sqlite_error_code() == Some(ErrorCode::NotADatabase)
}

/// Removes the file and its `-wal` and `-shm` files. A link is removed, never followed.
fn remove_files(file: &Path) -> Result<(), LogError> {
    for suffix in ["", "-wal", "-shm"] {
        let mut name = file.as_os_str().to_owned();
        name.push(suffix);
        let path = PathBuf::from(name);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(file_error(&path, "cannot be removed")),
        }
    }
    Ok(())
}

/// Opens or makes the log database of `data` (rulings 2 and 3).
pub(crate) fn open_file(data: &Path) -> Result<Opened, LogError> {
    // The data directory itself may sit behind a link (`secure_data_dir` checked it). SQLite's no-link flag refuses a
    // link anywhere in the path, so the path below it is the resolved one; `db/` and the file are still checked.
    let data = fs::canonicalize(data).map_err(|_| file_error(data, "cannot be read"))?;
    let owner = fs::metadata(&data).map_err(|_| file_error(&data, "cannot be read"))?.uid();
    let db = data.join("db");
    let mut notes = Vec::new();
    check_directory(&db, owner, &mut notes)?;
    let file = log_file(&data);
    check_file(&file, owner, &mut notes)?;
    check_sidecars(&file)?;
    let mut conn = connect(&file)?;
    let keep = match conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0)) {
        Ok(1) => true,
        // Version 0 is a file that this code made and did not fill yet: it holds no table. A table of another origin
        // (a `logs` that is not ours) makes it another database.
        Ok(0) => match conn.query_row(TABLES_SQL, [], |row| row.get::<_, i64>(0)) {
            Ok(tables) => tables == 0,
            Err(error) => return Err(sqlite_error(&file, &error)),
        },
        Ok(_) => false,
        Err(error) if is_not_a_database(&error) => false,
        Err(error) => return Err(sqlite_error(&file, &error)),
    };
    if !keep {
        drop(conn);
        remove_files(&file)?;
        create_file(&file)?;
        notes.push(Note::Replaced);
        conn = connect(&file)?;
    }
    conn.execute_batch(SCHEMA).map_err(|error| sqlite_error(&file, &error))?;
    Ok(Opened { conn, notes })
}

/// The writer thread of the log database: it owns the connection.
pub(crate) struct Writer {
    conn: Connection,
    clock: Arc<dyn Clock>,
    keep_ms: i64,
    dropped: Arc<AtomicU64>,
    /// The bytes of the lines in the queue; the writer takes a line out and releases its size.
    queued: Arc<AtomicUsize>,
    /// The part of `dropped` that a report already told.
    reported: u64,
    last_report_ms: Option<i64>,
    last_trim_ms: i64,
    /// True while a trim is due: it takes one step for each batch, so the writer never stays long in it.
    trim_due: bool,
    last_failure_ms: Option<i64>,
    #[cfg(feature = "test-support")]
    hold: Arc<crate::layer::HoldSlot>,
}

/// The messages of one batch.
#[derive(Default)]
struct Batch {
    lines: Vec<Line>,
    flushes: Vec<SyncSender<()>>,
    stop: bool,
}

impl Batch {
    fn take(&mut self, message: Message, queued: &AtomicUsize) {
        match message {
            Message::Line(line) => {
                queued.fetch_sub(line.size(), Ordering::SeqCst);
                self.lines.push(line);
            }
            Message::Flush(answer) => self.flushes.push(answer),
            Message::Stop => self.stop = true,
        }
    }
}

fn json_text(value: &Map<String, Value>) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "{}".to_owned())
}

fn spans_text(line: &Line) -> String {
    let spans: Vec<Value> = line.spans.iter().map(|span| json!({"name": span.name, "fields": span.fields})).collect();
    serde_json::to_string(&spans).unwrap_or_else(|_| "[]".to_owned())
}

impl Writer {
    pub(crate) fn new(
        conn: Connection,
        clock: Arc<dyn Clock>,
        keep_days: u32,
        dropped: Arc<AtomicU64>,
        queued: Arc<AtomicUsize>,
        #[cfg(feature = "test-support")] hold: Arc<crate::layer::HoldSlot>,
    ) -> Writer {
        let now = clock.now_ms();
        Writer {
            conn,
            clock,
            keep_ms: i64::from(keep_days).saturating_mul(DAY_MS),
            reported: dropped.load(Ordering::SeqCst),
            dropped,
            queued,
            last_report_ms: None,
            last_trim_ms: now,
            trim_due: false,
            last_failure_ms: None,
            #[cfg(feature = "test-support")]
            hold,
        }
    }

    /// One transaction of the trim: deletes at most `TRIM_STEP` rows older than the days of keeping. True when more
    /// rows are left.
    fn trim_step(&mut self, now: i64) -> bool {
        let cutoff = now.saturating_sub(self.keep_ms);
        let step = i64::try_from(TRIM_STEP).unwrap_or(i64::MAX);
        match self.conn.execute(TRIM_SQL, params![cutoff, step]) {
            Ok(deleted) => deleted >= TRIM_STEP,
            Err(error) => {
                self.failed(now, &error);
                false
            }
        }
    }

    /// The whole trim, for the open (it is synchronous there, before the writer starts).
    pub(crate) fn trim(&mut self, now: i64) {
        self.last_trim_ms = now;
        while self.trim_step(now) {}
    }

    /// After a batch: starts a trim when one is due, and does one step of the trim that is on.
    fn trim_after_batch(&mut self, now: i64) {
        if !self.trim_due && now.saturating_sub(self.last_trim_ms) >= TRIM_EVERY_MS {
            self.trim_due = true;
        }
        if self.trim_due && !self.trim_step(now) {
            self.trim_due = false;
            self.last_trim_ms = now;
        }
    }

    /// One `warn` line for a failed write or trim, at most one in each `DROP_REPORT_MS`; it holds the SQLite code only.
    fn failed(&mut self, now: i64, error: &rusqlite::Error) {
        if self.last_failure_ms.is_some_and(|last| now.saturating_sub(last) < DROP_REPORT_MS) {
            return;
        }
        self.last_failure_ms = Some(now);
        let code = error.sqlite_error_code().map_or_else(|| "unknown".to_owned(), |code| format!("{code:?}"));
        tracing::warn!(target: "ferrobase::log", code = %code, "log_write_failed");
    }

    fn insert(&mut self, lines: &[Line]) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut statement = tx.prepare_cached(INSERT_SQL)?;
            for line in lines {
                statement.execute(params![
                    line.at_ms,
                    level_name(line.level),
                    line.target,
                    line.message,
                    json_text(&line.fields),
                    spans_text(line),
                    line.request_id,
                ])?;
            }
        }
        tx.commit()
    }

    fn write_batch(&mut self, lines: &[Line], now: i64) {
        if lines.is_empty() {
            return;
        }
        if let Err(error) = self.insert(lines) {
            self.dropped.fetch_add(lines.len() as u64, Ordering::SeqCst);
            self.failed(now, &error);
        }
    }

    /// Writes the row and the `warn` line of the lines that were dropped since the last report, when there are some
    /// and the minute is over (or `force`).
    fn report(&mut self, now: i64, force: bool) {
        let total = self.dropped.load(Ordering::SeqCst);
        let count = total.saturating_sub(self.reported);
        if count == 0 {
            return;
        }
        if !force && self.last_report_ms.is_some_and(|last| now.saturating_sub(last) < DROP_REPORT_MS) {
            return;
        }
        let mut fields = Map::new();
        fields.insert("count".to_owned(), Value::from(count));
        let row = Line {
            at_ms: now,
            level: tracing::Level::WARN,
            target: OWN_TARGET.to_owned(),
            message: DROP_MESSAGE.to_owned(),
            fields,
            spans: Vec::new(),
            request_id: None,
            file: None,
            source_line: None,
        };
        // A failed row is told again by the next report: `reported` moves only when the row is written.
        if let Err(error) = self.insert(&[row]) {
            self.failed(now, &error);
            return;
        }
        self.reported = total;
        self.last_report_ms = Some(now);
        tracing::warn!(target: "ferrobase::log", count, "log_lines_dropped");
    }

    /// The writer stops here, with the line that it took in its hand, while a test holds it.
    #[cfg(feature = "test-support")]
    fn wait_at_hold(&self) {
        let armed = self.hold.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(state) = armed {
            state.reach_and_wait();
        }
    }

    /// The loop of the writer thread (rulings 4 and 5). It ends at `Stop` and when each sender is gone.
    pub(crate) fn run(mut self, queue: &Receiver<Message>) {
        while let Ok(first) = queue.recv() {
            #[cfg(feature = "test-support")]
            self.wait_at_hold();
            let mut batch = Batch::default();
            batch.take(first, &self.queued);
            while batch.lines.len() < BATCH_LINES && !batch.stop {
                match queue.try_recv() {
                    Ok(message) => batch.take(message, &self.queued),
                    Err(_) => break,
                }
            }
            let now = self.clock.now_ms();
            self.write_batch(&batch.lines, now);
            self.report(now, false);
            self.trim_after_batch(now);
            for answer in batch.flushes {
                // A test that gave up on the flush is gone; nothing waits.
                let _ = answer.send(());
            }
            if batch.stop {
                break;
            }
        }
        let now = self.clock.now_ms();
        self.report(now, true);
        // A checkpoint that fails leaves the WAL file for the next open; the rows are committed. No busy wait: a
        // `ferrobase logs` that holds a read transaction must not make the stop wait for it.
        let _ = self.conn.busy_timeout(std::time::Duration::ZERO);
        let _ = self.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
    }
}

/// The lock of a mutex whose holder panicked still gives its value.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
