//! The reader of the log database (ruling 16): it makes and changes nothing, also while the server runs.
//!
//! The text of each statement is static; each filter is a bound value.

use std::fs::{self, OpenOptions};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rusqlite::params;
use serde_json::Value;

use crate::database::{LogError, file_error, log_file, sqlite_error};

/// The flags of the checks: a link is not followed and a FIFO does not block the open.
const CHECK_FLAGS: i32 = libc::O_NOFOLLOW | libc::O_NONBLOCK;
const NOT_A_TIME: &str = "--since is not a time: give 30s, 15m, 2h, 7d or an RFC 3339 time";
const READ_SQL: &str = "SELECT id, strftime('%Y-%m-%dT%H:%M:%S', at / 1000, 'unixepoch') || printf('.%03dZ', at % 1000), \
    level, target, message, fields, spans, request_id FROM logs \
    WHERE (CASE level WHEN 'error' THEN 1 WHEN 'warn' THEN 2 WHEN 'info' THEN 3 WHEN 'debug' THEN 4 ELSE 5 END) <= ?1 \
    AND at >= ?2 AND (?3 IS NULL OR instr(message, ?3) > 0 OR instr(fields, ?3) > 0) ORDER BY id DESC LIMIT ?4";
const TIME_SQL: &str = "SELECT CAST(unixepoch(?1, 'subsec') * 1000 AS INTEGER)";

/// Where a read starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Since {
    /// Milliseconds before now.
    Ago(i64),
    /// An RFC 3339 text, as given; SQLite reads it.
    Time(String),
}

impl Since {
    /// `30s`, `15m`, `2h`, `7d` (1 to 9 digits), else an RFC 3339 text as given. Empty: error.
    ///
    /// # Errors
    ///
    /// The text is empty.
    pub fn parse(text: &str) -> Result<Since, LogError> {
        if text.is_empty() {
            return Err(LogError::Query("--since is empty: give 30s, 15m, 2h, 7d or an RFC 3339 time"));
        }
        let unit_ms = |unit: char| match unit {
            's' => Some(1_000),
            'm' => Some(60_000),
            'h' => Some(3_600_000),
            'd' => Some(86_400_000),
            _ => None,
        };
        let ago = text.chars().last().and_then(unit_ms).and_then(|unit| {
            let digits = &text[..text.len() - 1];
            let counted = (1..=9).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit());
            counted.then(|| digits.parse::<i64>().ok()).flatten().map(|count| count * unit)
        });
        Ok(ago.map_or_else(|| Since::Time(text.to_owned()), Since::Ago))
    }
}

/// What a read asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    /// The lowest level that is read.
    pub min_level: tracing::Level,
    /// Where the read starts; none reads from the first row.
    pub since: Option<Since>,
    /// A text that the message or the fields hold (case-sensitive).
    pub grep: Option<String>,
    /// The most rows that are given.
    pub limit: u32,
}

/// One row, for print.
#[derive(Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadLine {
    /// The row id.
    pub id: i64,
    /// The time, RFC 3339 with milliseconds.
    pub at: String,
    /// The level name.
    pub level: String,
    /// The target.
    pub target: String,
    /// The message.
    pub message: String,
    /// The fields.
    pub fields: Value,
    /// The spans.
    pub spans: Value,
    /// The request id.
    pub request_id: Option<String>,
}

// A line holds the text of a log: the debug form names the row and its level only.
impl std::fmt::Debug for ReadLine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadLine").field("id", &self.id).field("level", &self.level).finish_non_exhaustive()
    }
}

/// The rule of ruling 16 for the effective user `euid`: `db/` and the file are no link, of `euid`, and the file is a
/// regular file with no group or other bits. It changes nothing.
///
/// # Errors
///
/// `Missing` when there is no file; `File` when a rule is broken.
pub fn check_file_as(data: &Path, euid: u32) -> Result<PathBuf, LogError> {
    let db = data.join("db");
    let file = log_file(data);
    let missing = |error: &std::io::Error| error.kind() == std::io::ErrorKind::NotFound;
    let db_meta = match fs::symlink_metadata(&db) {
        Err(error) if missing(&error) => return Err(LogError::Missing(file)),
        Err(_) => return Err(file_error(&db, "cannot be read")),
        Ok(meta) => meta,
    };
    if db_meta.file_type().is_symlink() {
        return Err(file_error(&db, "is a link; a link is never followed"));
    }
    if !db_meta.is_dir() {
        return Err(file_error(&db, "is not a directory"));
    }
    if db_meta.uid() != euid {
        return Err(file_error(&db, "belongs to another user than the one that runs the command"));
    }
    let meta = match fs::symlink_metadata(&file) {
        Err(error) if missing(&error) => return Err(LogError::Missing(file)),
        Err(_) => return Err(file_error(&file, "cannot be read")),
        Ok(meta) => meta,
    };
    if meta.file_type().is_symlink() {
        return Err(file_error(&file, "is a link; a link is never followed"));
    }
    if !meta.is_file() {
        return Err(file_error(&file, "is not a regular file"));
    }
    if meta.uid() != euid {
        return Err(file_error(&file, "belongs to another user than the one that runs the command"));
    }
    // The handle of the file shows that the path did not change between the first look and the open.
    let handle = OpenOptions::new().read(true).custom_flags(CHECK_FLAGS).open(&file).map_err(|_| file_error(&file, "cannot be read"))?;
    let opened = handle.metadata().map_err(|_| file_error(&file, "cannot be read"))?;
    if !opened.is_file() || opened.dev() != meta.dev() || opened.ino() != meta.ino() {
        return Err(file_error(&file, "changed while it was checked"));
    }
    if opened.nlink() != 1 {
        return Err(file_error(&file, "has more than one name (a hard link)"));
    }
    if opened.mode() & 0o077 != 0 {
        return Err(file_error(&file, "is not private: the group or others can read or write it"));
    }
    Ok(file)
}

fn level_number(level: tracing::Level) -> i64 {
    if level == tracing::Level::ERROR {
        1
    } else if level == tracing::Level::WARN {
        2
    } else if level == tracing::Level::INFO {
        3
    } else if level == tracing::Level::DEBUG {
        4
    } else {
        5
    }
}

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()))
}

/// The newest `limit` rows that match, oldest first, and whether more rows match. `now_ms` is the time of
/// `Since::Ago`.
///
/// # Errors
///
/// SQLite refuses the file, or `since` is not a time.
pub fn read(file: &Path, query: &Query, now_ms: i64) -> Result<(Vec<ReadLine>, bool), LogError> {
    let conn = ferrobase_data::connection::open_unchanged(file).map_err(|error| sqlite_error(file, &error))?;
    let from = match &query.since {
        None => i64::MIN,
        Some(Since::Ago(ago)) => now_ms.saturating_sub(*ago),
        Some(Since::Time(text)) => conn
            .query_row(TIME_SQL, [text], |row| row.get::<_, Option<i64>>(0))
            .map_err(|error| sqlite_error(file, &error))?
            .ok_or(LogError::Query(NOT_A_TIME))?,
    };
    let limit = usize::try_from(query.limit).unwrap_or(usize::MAX);
    let fetch = i64::from(query.limit) + 1;
    let mut statement = conn.prepare(READ_SQL).map_err(|error| sqlite_error(file, &error))?;
    let rows = statement
        .query_map(params![level_number(query.min_level), from, query.grep, fetch], |row| {
            Ok(ReadLine {
                id: row.get(0)?,
                at: row.get(1)?,
                level: row.get(2)?,
                target: row.get(3)?,
                message: row.get(4)?,
                fields: json_of(&row.get::<_, String>(5)?),
                spans: json_of(&row.get::<_, String>(6)?),
                request_id: row.get(7)?,
            })
        })
        .map_err(|error| sqlite_error(file, &error))?;
    let mut lines = rows.collect::<Result<Vec<_>, _>>().map_err(|error| sqlite_error(file, &error))?;
    let more = lines.len() > limit;
    lines.truncate(limit);
    lines.reverse();
    Ok((lines, more))
}
