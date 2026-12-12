//! The key-value table of a package (docs/plans/2026-12-12-js-runtime-3b.md, rulings 20 and 21).
//!
//! The rows are in the table `_kv` of the main database. The name starts with `_`, so the change capture ignores the
//! table, raw SQL of server code cannot read or write it (the raw layer of the authorizer chain), and no client
//! collection names it. A server primitive is the only way in. Each row belongs to one package (`package`), and each
//! operation names its package. The statements are constants with bound values.
//!
//! A set or a delete inside a transaction is part of it (`Batch::kv_written` makes it a change of the transaction, as
//! `jobs_added` does for an enqueue). Outside a transaction, a write is its own small write transaction with no
//! sequence number and no `Commit`, and a read is on a reader connection. A row whose `expires_at` is not after the
//! writer's clock is not live: a read does not see it, a set replaces it, and the trim deletes it.
use rusqlite::{Connection, params};

use crate::session::DbError;

/// The most bytes of a key.
pub const MAX_KV_KEY_BYTES: usize = 512;
/// The most bytes of a value (JSON text).
pub const MAX_KV_VALUE_BYTES: usize = 64 * 1024;
/// The most keys that one list gives.
pub const MAX_KV_LIST: usize = 1000;
/// The bytes of keys and values after which a list stops adding rows (a ruling of Task 8): the answer is held in memory
/// outside the limit of the call, so it is a page, and the caller goes on with `after`.
pub const MAX_KV_LIST_BYTES: usize = 4 * 1024 * 1024;
/// The longest time to live: 30 days.
pub const MAX_KV_TTL_MS: i64 = 30 * 86_400_000;

/// The table of ruling 20.
pub(crate) const KV_DDL: &str = "CREATE TABLE IF NOT EXISTS _kv (
    package TEXT NOT NULL,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    expires_at INTEGER,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (package, key)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS _kv_expires ON _kv (expires_at) WHERE expires_at IS NOT NULL;";

/// One KV operation of the package `package` (ruling 21).
#[derive(Debug, Clone, PartialEq)]
pub enum KvOp {
    /// The value of `key`, if a live row has it.
    Get {
        /// The package whose rows the operation sees.
        package: String,
        /// The key: 1 to [`MAX_KV_KEY_BYTES`] bytes.
        key: String,
    },
    /// Sets the value of `key`.
    Set {
        /// The package whose rows the operation sees.
        package: String,
        /// The key: 1 to [`MAX_KV_KEY_BYTES`] bytes.
        key: String,
        /// JSON text of at most [`MAX_KV_VALUE_BYTES`] bytes.
        value: String,
        /// The time to live in milliseconds, 1 to [`MAX_KV_TTL_MS`], or none.
        ttl_ms: Option<i64>,
        /// Set only when no live row has the key.
        if_absent: bool,
    },
    /// Deletes the row of `key`.
    Delete {
        /// The package whose rows the operation sees.
        package: String,
        /// The key: 1 to [`MAX_KV_KEY_BYTES`] bytes.
        key: String,
    },
    /// Keys that start with `prefix` and sort after `after`, in key order, at most `limit`.
    List {
        /// The package whose rows the operation sees.
        package: String,
        /// The start of each key, at most [`MAX_KV_KEY_BYTES`] bytes; empty for each key.
        prefix: String,
        /// Only keys after this one, at most [`MAX_KV_KEY_BYTES`] bytes.
        after: Option<String>,
        /// The most keys: 1 to [`MAX_KV_LIST`].
        limit: usize,
    },
}

impl KvOp {
    /// True for a set and a delete: the operations that write.
    #[must_use]
    pub fn writes(&self) -> bool {
        matches!(self, KvOp::Set { .. } | KvOp::Delete { .. })
    }
}

/// The answer to a [`KvOp`].
#[derive(Debug, Clone, PartialEq)]
pub enum KvAnswer {
    /// The answer of `Get`: the JSON text of the value.
    Value(Option<String>),
    /// The answer of `Set`: true when it set.
    Set(bool),
    /// The answer of `Delete`: true when a live row was deleted.
    Deleted(bool),
    /// The answer of `List`.
    Keys {
        /// (key, JSON text of the value), in key order. A list stops once its rows hold [`MAX_KV_LIST_BYTES`] of keys and
        /// values (it has at least one row, when one is live).
        rows: Vec<(String, String)>,
        /// True when a live row is left after the last of `rows` (the limit or the byte cap ended the list): the next page
        /// starts after the last key.
        more: bool,
    },
}

fn refused(field: &str, message: String) -> DbError {
    DbError { code: "invalid_row", message, field: Some(field.to_string()), reason: None }
}

fn storage(error: &rusqlite::Error) -> DbError {
    DbError { code: "storage", message: format!("the key-value table failed: {error}"), field: None, reason: None }
}

fn check_key(field: &str, key: &str, least: usize) -> Result<(), DbError> {
    if key.len() < least || key.len() > MAX_KV_KEY_BYTES {
        return Err(refused(field, format!("a {field} is a text of {least} to {MAX_KV_KEY_BYTES} bytes")));
    }
    Ok(())
}

/// The checks of the operation (the JS half makes them first): a key of 1 to 512 bytes, a value of JSON text of at most 64
/// KiB, a time to live of 1 ms to 30 days, a limit of 1 to 1,000, a prefix and an after of at most 512 bytes.
fn check(op: &KvOp) -> Result<(), DbError> {
    match op {
        KvOp::Get { key, .. } | KvOp::Delete { key, .. } => check_key("key", key, 1),
        KvOp::Set { key, value, ttl_ms, .. } => {
            check_key("key", key, 1)?;
            if value.len() > MAX_KV_VALUE_BYTES || serde_json::from_str::<serde::de::IgnoredAny>(value).is_err() {
                return Err(refused("value", format!("a value is JSON of at most {MAX_KV_VALUE_BYTES} bytes")));
            }
            if ttl_ms.is_some_and(|ttl| !(1..=MAX_KV_TTL_MS).contains(&ttl)) {
                return Err(refused("ttl", format!("a time to live is 1 to {MAX_KV_TTL_MS} milliseconds")));
            }
            Ok(())
        }
        KvOp::List { prefix, after, limit, .. } => {
            check_key("prefix", prefix, 0)?;
            if let Some(after) = after {
                check_key("after", after, 0)?;
            }
            if !(1..=MAX_KV_LIST).contains(limit) {
                return Err(refused("limit", format!("a limit is 1 to {MAX_KV_LIST}")));
            }
            Ok(())
        }
    }
}

/// The least text that sorts after each text that starts with `prefix`: the prefix with its last code point raised (a code
/// point that cannot be raised is dropped first). `None` when no such text exists (an empty prefix, or only U+10FFFF).
fn upper_bound(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        // The surrogates are not code points of a `char`: the next after U+D7FF is U+E000.
        let next = match last {
            '\u{D7FF}' => Some('\u{E000}'),
            last => char::from_u32(u32::from(last) + 1),
        };
        if let Some(next) = next {
            chars.push(next);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

/// Runs `op` on `conn` at the time `now_ms`. A write needs the open transaction of the writer connection; a read runs on
/// either kind of connection.
///
/// # Errors
///
/// `invalid_row` for a key, a value, a time to live, a limit, a prefix or an after that is out of its limit; `storage` for
/// a failure of SQLite.
pub(crate) fn apply_on(conn: &Connection, op: &KvOp, now_ms: i64) -> Result<KvAnswer, DbError> {
    check(op)?;
    match op {
        KvOp::Get { package, key } => {
            let mut statement = conn
                .prepare_cached("SELECT value FROM _kv WHERE package = ?1 AND key = ?2 AND (expires_at IS NULL OR expires_at > ?3)")
                .map_err(|error| storage(&error))?;
            let mut rows = statement.query(params![package, key, now_ms]).map_err(|error| storage(&error))?;
            let value = rows.next().map_err(|error| storage(&error))?.map(|row| row.get(0)).transpose().map_err(|error| storage(&error))?;
            Ok(KvAnswer::Value(value))
        }
        KvOp::Set { package, key, value, ttl_ms, if_absent } => {
            let expires_at = ttl_ms.map(|ttl| now_ms.saturating_add(ttl));
            // With `if_absent`, the update runs only for a row that is not live; any other row stays as it is.
            let changed = conn
                .execute(
                    "INSERT INTO _kv (package, key, value, expires_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5) \
                     ON CONFLICT (package, key) DO UPDATE SET value = excluded.value, expires_at = excluded.expires_at, \
                     updated_at = excluded.updated_at \
                     WHERE ?6 = 0 OR (_kv.expires_at IS NOT NULL AND _kv.expires_at <= ?5)",
                    params![package, key, value, expires_at, now_ms, i64::from(*if_absent)],
                )
                .map_err(|error| storage(&error))?;
            Ok(KvAnswer::Set(changed > 0))
        }
        KvOp::Delete { package, key } => {
            let mut statement = conn
                .prepare_cached("DELETE FROM _kv WHERE package = ?1 AND key = ?2 RETURNING expires_at")
                .map_err(|error| storage(&error))?;
            let ends: Vec<Option<i64>> = statement
                .query_map(params![package, key], |row| row.get(0))
                .map_err(|error| storage(&error))?
                .collect::<Result<_, _>>()
                .map_err(|error| storage(&error))?;
            Ok(KvAnswer::Deleted(ends.into_iter().any(|end| end.is_none_or(|end| end > now_ms))))
        }
        KvOp::List { package, prefix, after, limit } => {
            let upper = upper_bound(prefix);
            let mut statement = conn
                .prepare_cached(
                    "SELECT key, value FROM _kv WHERE package = ?1 AND key >= ?2 AND (?3 IS NULL OR key < ?3) \
                     AND (?4 IS NULL OR key > ?4) AND (expires_at IS NULL OR expires_at > ?5) ORDER BY key LIMIT ?6",
                )
                .map_err(|error| storage(&error))?;
            // One row more than the page tells a page that ends at the limit from the last one.
            let wanted = *limit;
            let limit = i64::try_from(wanted.saturating_add(1)).unwrap_or(i64::MAX);
            let mut found = statement.query(params![package, prefix, upper, after, now_ms, limit]).map_err(|error| storage(&error))?;
            // A prefix of only U+10FFFF has no upper bound: each text at or after it starts with it.
            let mut rows = Vec::new();
            let mut bytes = 0_usize;
            let mut more = false;
            while let Some(row) = found.next().map_err(|error| storage(&error))? {
                // The row after a full page is not read into memory: only its existence counts.
                if rows.len() == wanted || bytes >= MAX_KV_LIST_BYTES {
                    more = true;
                    break;
                }
                let (key, value): (String, String) =
                    (row.get(0).map_err(|error| storage(&error))?, row.get(1).map_err(|error| storage(&error))?);
                bytes += key.len() + value.len();
                rows.push((key, value));
            }
            Ok(KvAnswer::Keys { rows, more })
        }
    }
}

/// Deletes each row that is not live at `now_ms` (the trim). Returns the count.
pub(crate) fn trim_expired(conn: &Connection, now_ms: i64) -> rusqlite::Result<usize> {
    conn.execute("DELETE FROM _kv WHERE expires_at IS NOT NULL AND expires_at <= ?1", [now_ms])
}

#[cfg(test)]
mod tests {
    use super::upper_bound;

    #[test]
    fn the_upper_bound_raises_the_last_code_point() {
        assert_eq!(upper_bound("ab").as_deref(), Some("ac"));
        assert_eq!(upper_bound("a\u{10FFFF}").as_deref(), Some("b"));
        assert_eq!(upper_bound("\u{D7FF}").as_deref(), Some("\u{E000}"));
        assert_eq!(upper_bound("\u{10FFFF}\u{10FFFF}"), None);
        assert_eq!(upper_bound(""), None);
    }
}
