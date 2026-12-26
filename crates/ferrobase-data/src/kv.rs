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
//!
//! The fixed-window counters of `KvOp::Limit` are in a second table, `_kv_limits` (docs/plans/2026-12-23-client-addr-frames-1.md,
//! Task 3). They are not KV rows: a get, a list or a set never sees a counter, and a set cannot reset one (R8). A hit is
//! one statement on the writer, so parallel hits cannot pass `max`; a refused hit does not change the row. A counter
//! lives until its window ends: then the next hit starts a new window, or the trim deletes it. An uninstall deletes the
//! counters of the package.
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
/// The most hits that one window of a limit allows. The longest window is [`MAX_KV_TTL_MS`].
pub const MAX_KV_LIMIT_MAX: i64 = 1_000_000;

/// The table of ruling 20.
pub(crate) const KV_DDL: &str = "CREATE TABLE IF NOT EXISTS _kv (
    package TEXT NOT NULL,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    expires_at INTEGER,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (package, key)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS _kv_expires ON _kv (expires_at) WHERE expires_at IS NOT NULL;
CREATE TABLE IF NOT EXISTS _kv_limits (
    package TEXT NOT NULL,
    key TEXT NOT NULL,
    count INTEGER NOT NULL,
    window_end INTEGER NOT NULL,
    PRIMARY KEY (package, key)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS _kv_limits_end ON _kv_limits (window_end);";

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
    /// One hit on the fixed-window counter `key` that counts `cost` hits: it counts only when the window has room for the
    /// cost (its count plus `cost` is at most `max`). A refused hit counts nothing.
    Limit {
        /// The package whose counters the operation sees.
        package: String,
        /// The key of the counter: 1 to [`MAX_KV_KEY_BYTES`] bytes.
        key: String,
        /// The most hits in one window: 1 to [`MAX_KV_LIMIT_MAX`].
        max: i64,
        /// The length of a window in milliseconds: 1 to [`MAX_KV_TTL_MS`].
        window_ms: i64,
        /// The hits that this one hit counts: 0 to [`MAX_KV_LIMIT_MAX`]; 1 for a plain hit.
        cost: i64,
    },
}

impl KvOp {
    /// True for a set, a delete and a limit: the operations that write.
    #[must_use]
    pub fn writes(&self) -> bool {
        matches!(self, KvOp::Set { .. } | KvOp::Delete { .. } | KvOp::Limit { .. })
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
    /// The answer of `Limit`.
    Limit {
        /// True when the hit counted.
        allowed: bool,
        /// The hits that the window still allows after this one; for a refusal, the hits that the live window still allows
        /// (`max` when no window is live).
        remaining: i64,
        /// For a refusal, the milliseconds until the window ends (at least 1); 0 when the hit counted, and 0 for a cost above
        /// `max`, which no window allows.
        retry_after_ms: i64,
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
/// KiB, a time to live of 1 ms to 30 days, a limit of 1 to 1,000, a prefix and an after of at most 512 bytes, a max of 1 to
/// 1,000,000, a window of 1 ms to 30 days and a cost of 0 to 1,000,000.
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
        KvOp::Limit { key, max, window_ms, cost, .. } => {
            check_key("key", key, 1)?;
            if !(1..=MAX_KV_LIMIT_MAX).contains(max) {
                return Err(refused("max", format!("a max is 1 to {MAX_KV_LIMIT_MAX}")));
            }
            if !(1..=MAX_KV_TTL_MS).contains(window_ms) {
                return Err(refused("window", format!("a window is 1 to {MAX_KV_TTL_MS} milliseconds")));
            }
            if !(0..=MAX_KV_LIMIT_MAX).contains(cost) {
                return Err(refused("cost", format!("a cost is 0 to {MAX_KV_LIMIT_MAX}")));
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
/// `invalid_row` for a key, a value, a time to live, a limit, a prefix, an after, a max, a window or a cost that is out of its
/// limit; `storage` for a failure of SQLite.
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
        KvOp::Limit { package, key, max, window_ms, cost } => {
            // One statement counts the hit with its cost: a new counter, a counter whose window ended (a new window), or a
            // live counter with room for the cost. Else the `WHERE` of the insert (a cost of 0, or a cost above `max`) or of
            // the update is false, so no row is made or changed and no row returns: a probe of cost 0 writes nothing and
            // starts no window. The `WHERE` of the `SELECT` comes before `ON CONFLICT`, so SQLite parses the upsert.
            let mut statement = conn
                .prepare_cached(
                    "INSERT INTO _kv_limits (package, key, count, window_end) SELECT ?1, ?2, ?6, ?3 + ?4 WHERE ?6 > 0 AND ?6 <= ?5 \
                     ON CONFLICT (package, key) DO UPDATE SET \
                     count = CASE WHEN _kv_limits.window_end <= ?3 THEN ?6 ELSE _kv_limits.count + ?6 END, \
                     window_end = CASE WHEN _kv_limits.window_end <= ?3 THEN ?3 + ?4 ELSE _kv_limits.window_end END \
                     WHERE (_kv_limits.window_end <= ?3 AND ?6 <= ?5) OR (_kv_limits.window_end > ?3 AND _kv_limits.count + ?6 <= ?5) \
                     RETURNING count, window_end",
                )
                .map_err(|error| storage(&error))?;
            let mut rows = statement.query(params![package, key, now_ms, window_ms, max, cost]).map_err(|error| storage(&error))?;
            let counted: Option<i64> =
                rows.next().map_err(|error| storage(&error))?.map(|row| row.get(0)).transpose().map_err(|error| storage(&error))?;
            drop(rows);
            if let Some(count) = counted {
                return Ok(KvAnswer::Limit { allowed: true, remaining: max.saturating_sub(count).max(0), retry_after_ms: 0 });
            }
            // A refusal (ruling 4) or a probe: the live counter, read in the same transaction of the writer.
            let mut statement = conn
                .prepare_cached("SELECT count, window_end FROM _kv_limits WHERE package = ?1 AND key = ?2 AND window_end > ?3")
                .map_err(|error| storage(&error))?;
            let mut rows = statement.query(params![package, key, now_ms]).map_err(|error| storage(&error))?;
            let live: Option<(i64, i64)> = rows
                .next()
                .map_err(|error| storage(&error))?
                .map(|row| Ok::<_, rusqlite::Error>((row.get(0)?, row.get(1)?)))
                .transpose()
                .map_err(|error| storage(&error))?;
            let remaining = live.map_or(*max, |(count, _)| max.saturating_sub(count).max(0));
            // A probe (cost 0) passes when the live window is not above `max` (a lowered max), or when no window is live.
            if *cost == 0 && live.is_none_or(|(count, _)| count <= *max) {
                return Ok(KvAnswer::Limit { allowed: true, remaining, retry_after_ms: 0 });
            }
            // No window allows a cost above `max`: a retry does not help.
            if cost > max {
                return Ok(KvAnswer::Limit { allowed: false, remaining, retry_after_ms: 0 });
            }
            let Some((_, window_end)) = live else {
                return Err(DbError {
                    code: "storage",
                    message: "the counter of a refused limit hit is not in the key-value table".into(),
                    field: None,
                    reason: None,
                });
            };
            Ok(KvAnswer::Limit { allowed: false, remaining, retry_after_ms: window_end.saturating_sub(now_ms).max(1) })
        }
    }
}

/// Deletes each counter whose window ended at `now_ms` (the trim). Returns the count.
pub(crate) fn trim_ended_limits(conn: &Connection, now_ms: i64) -> rusqlite::Result<usize> {
    conn.execute("DELETE FROM _kv_limits WHERE window_end <= ?1", [now_ms])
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
