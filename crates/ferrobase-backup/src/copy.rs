//! The online copy of the database (ruling 6 of the plan).
//!
//! The copy uses the SQLite online backup API in steps of [`COPY_STEP_PAGES`] pages, from a connection of its own, so
//! the writer of the server goes on between the steps. SQLite restarts the copy at the next step when another
//! connection wrote to the source (fact F7); the loop counts the restarts and, after [`RESTARTS_BEFORE_WHOLE`] of them,
//! copies the rest in one step. That one step holds one read of the source until it ends, and no write can restart it,
//! so the loop ends even for a source that is written without a pause. In WAL mode the writer goes on during that read
//! (only a checkpoint waits); in rollback mode the read holds the writer back for its time.

use crate::BackupError;
use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, ErrorCode, OpenFlags};
use sha2::{Digest as _, Sha256};
use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The pages of one step (ruling 6).
pub const COPY_STEP_PAGES: i32 = 1_000;
/// The restarts before the rest is one step.
pub const RESTARTS_BEFORE_WHOLE: u32 = 4;
/// The busy or locked steps in a row before the copy fails.
pub const BUSY_TRIES: u32 = 3_000;

/// The wait after a busy step.
pub trait Pacer: Send + Sync {
    /// Waits before the next try.
    fn busy_wait(&self);
}

/// The pacer of production: 10 ms.
#[derive(Debug, Default)]
pub struct SystemPacer;

impl Pacer for SystemPacer {
    fn busy_wait(&self) {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Hooks of the tests: called after each step with the step count.
pub trait CopyHooks: Send + Sync {
    /// Called after a step that left pages to copy, with the number of steps so far (the first step is 1).
    fn after_step(&self, step: u32);
}

/// A copy that is checked and closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbCopy {
    /// The file of the copy.
    pub path: PathBuf,
    /// Its length.
    pub bytes: u64,
    /// Its SHA-256, 64 lower-case hex characters.
    pub sha256: String,
    /// The `database_id` of `_meta`, 16 lower-case hex characters.
    pub database_id: String,
    /// The steps that made progress.
    pub steps: u32,
    /// The restarts that the copy saw.
    pub restarts: u32,
}

/// Copies the main database of `source` into the new file `dest` (ruling 6). Blocking: call it on a blocking thread or
/// on the writer. `dest` is made with mode 0600; its directory must be private to the caller, because the file holds the
/// whole database.
///
/// # Errors
/// `BackupError::{Cancelled, Busy, Integrity, Sqlite(code), Io(kind)}`. On each error after the file was made, `dest`
/// (and a `-journal`, `-wal` or `-shm` file beside it) is removed. A `dest` that exists is `Io(AlreadyExists)` and is
/// not touched.
pub fn copy_database(
    source: &Connection,
    dest: &Path,
    cancel: &AtomicBool,
    pacer: &dyn Pacer,
    hooks: Option<&dyn CopyHooks>,
) -> Result<DbCopy, BackupError> {
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(dest)?;
    let result = copy_into(source, dest, cancel, pacer, hooks, true);
    if result.is_err() {
        remove_partial(dest);
    }
    result
}

/// Copies a database that has no `_meta` table (the log database of a data directory) into the new file `dest`, as
/// [`copy_database`] does: in steps, checked and closed. Its [`DbCopy::database_id`] is empty (plan 9-1, Task 6: the
/// snapshot of an org copies each database of the org).
///
/// # Errors
/// As [`copy_database`].
pub fn copy_database_without_id(source: &Connection, dest: &Path, cancel: &AtomicBool, pacer: &dyn Pacer) -> Result<DbCopy, BackupError> {
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(dest)?;
    let result = copy_into(source, dest, cancel, pacer, None, false);
    if result.is_err() {
        remove_partial(dest);
    }
    result
}

/// Opens the database file of a data directory (`<data>/db/data.sqlite`) read-only for a copy (ruling 6). A source of
/// WAL mode needs the `-shm` file that the server holds, so the server is running or the directory is writable.
///
/// # Errors
/// `Io(NotFound)` for a missing file, `Sqlite(code)` when SQLite refuses the file.
pub fn open_source(file: &Path) -> Result<Connection, BackupError> {
    std::fs::symlink_metadata(file)?;
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = ferrobase_data::connection::open_with_flags(file, flags).map_err(sqlite_error)?;
    // A busy step must come back at once: the loop of `copy_database` paces and counts the tries itself.
    conn.busy_timeout(Duration::ZERO).map_err(sqlite_error)?;
    conn.pragma_update(None, "query_only", true).map_err(sqlite_error)?;
    Ok(conn)
}

pub(crate) fn sqlite_error(error: rusqlite::Error) -> BackupError {
    match error {
        rusqlite::Error::SqliteFailure(failure, _) => BackupError::Sqlite(failure.extended_code),
        _ => BackupError::Sqlite(rusqlite::ffi::SQLITE_ERROR),
    }
}

/// Best effort: the error that the caller returns is the one that matters, and a file that stays is a private file in
/// a private directory.
fn remove_partial(dest: &Path) {
    for suffix in ["", "-journal", "-wal", "-shm"] {
        let mut name = dest.as_os_str().to_owned();
        name.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(name));
    }
}

fn copy_into(
    source: &Connection,
    dest: &Path,
    cancel: &AtomicBool,
    pacer: &dyn Pacer,
    hooks: Option<&dyn CopyHooks>,
    with_id: bool,
) -> Result<DbCopy, BackupError> {
    let mut target = ferrobase_data::connection::open(dest).map_err(sqlite_error)?;
    target.busy_timeout(Duration::ZERO).map_err(sqlite_error)?;
    let (steps, restarts) = run_steps(source, &mut target, cancel, pacer, hooks)?;
    check_integrity(&target)?;
    let database_id = if with_id { read_database_id(&target)? } else { String::new() };
    target.query_row("PRAGMA journal_mode = DELETE", [], |row| row.get::<_, String>(0)).map_err(sqlite_error)?;
    target.close().map_err(|(_, error)| sqlite_error(error))?;
    let (bytes, sha256) = seal_file(dest)?;
    Ok(DbCopy { path: dest.to_path_buf(), bytes, sha256, database_id, steps, restarts })
}

fn run_steps(
    source: &Connection,
    target: &mut Connection,
    cancel: &AtomicBool,
    pacer: &dyn Pacer,
    hooks: Option<&dyn CopyHooks>,
) -> Result<(u32, u32), BackupError> {
    let mut backup = Backup::new(source, &mut *target).map_err(sqlite_error)?;
    let mut steps = 0_u32;
    let mut restarts = 0_u32;
    let mut busy_in_row = 0_u32;
    // Real progress always lowers `remaining`, so a step that does not lower it is a restart.
    let mut last_remaining = i32::MAX;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(BackupError::Cancelled);
        }
        let pages = if restarts >= RESTARTS_BEFORE_WHOLE { -1 } else { COPY_STEP_PAGES };
        let step = match backup.step(pages) {
            // rusqlite names `Busy` and `Locked` only for the two primary codes. An extended code of them, such as
            // `SQLITE_BUSY_RECOVERY`, comes as an error, and SQLite keeps it in the backup object: each later step of
            // that object gives it back and copies nothing. So the next try needs a new object, which starts at the
            // first page. Progress that is lost counts as a restart, so the loop still ends.
            Err(error) if is_busy(&error) => {
                drop(backup);
                backup = Backup::new(source, &mut *target).map_err(sqlite_error)?;
                if last_remaining != i32::MAX {
                    restarts += 1;
                    last_remaining = i32::MAX;
                }
                StepResult::Busy
            }
            step => step.map_err(sqlite_error)?,
        };
        match step {
            StepResult::Done => return Ok((steps + 1, restarts)),
            StepResult::More => {
                busy_in_row = 0;
                steps += 1;
                let remaining = backup.progress().remaining;
                if remaining >= last_remaining {
                    restarts += 1;
                }
                last_remaining = remaining;
                if let Some(hooks) = hooks {
                    hooks.after_step(steps);
                }
            }
            // `StepResult` is non-exhaustive: Busy, Locked and any later kind are tried again, within the bound.
            _ => {
                if busy_in_row >= BUSY_TRIES {
                    return Err(BackupError::Busy);
                }
                busy_in_row += 1;
                pacer.busy_wait();
            }
        }
    }
}

/// Whether the primary code of `error` is `SQLITE_BUSY` or `SQLITE_LOCKED`.
fn is_busy(error: &rusqlite::Error) -> bool {
    matches!(error.sqlite_error_code(), Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked))
}

pub(crate) fn check_integrity(target: &Connection) -> Result<(), BackupError> {
    let rows = integrity_rows(target).map_err(|error| match error {
        rusqlite::Error::SqliteFailure(failure, _) if matches!(failure.code, ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => {
            BackupError::Integrity
        }
        other => sqlite_error(other),
    })?;
    if rows.len() == 1 && rows[0] == "ok" { Ok(()) } else { Err(BackupError::Integrity) }
}

fn integrity_rows(target: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut statement = target.prepare("PRAGMA integrity_check(16)")?;
    statement.query_map([], |row| row.get::<_, String>(0))?.collect()
}

pub(crate) fn read_database_id(target: &Connection) -> Result<String, BackupError> {
    let value: i64 = target.query_row("SELECT value FROM _meta WHERE key = 'database_id'", [], |row| row.get(0)).map_err(sqlite_error)?;
    Ok(format!("{:016x}", value.cast_unsigned()))
}

/// Makes the file durable, then reads it once for its length and SHA-256. The data of the file is synced, but not its
/// directory entry: the work copy is not durable by itself. It counts only after `put_set_file` has stored it (that call
/// syncs its own copy and its directory), and a work file that a crash leaves is removed at the next open of the target.
fn seal_file(path: &Path) -> Result<(u64, String), BackupError> {
    let mut file = std::fs::File::open(path)?;
    file.sync_all()?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut bytes = 0_u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        bytes += u64::try_from(read).unwrap_or(u64::MAX);
    }
    Ok((bytes, data_encoding::HEXLOWER.encode(&hasher.finalize())))
}
