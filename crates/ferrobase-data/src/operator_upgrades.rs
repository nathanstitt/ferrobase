//! The record of automatic upgrades (lane D, rulings 22, 26 and 34): one row of `_operator_upgrades` for each set of
//! package versions that an attempt tried, and one for each window that an attempt used. A set that failed is not tried
//! again, and a window is used one time.
//!
//! The name starts with `_`, so raw SQL of server code cannot read it. Each statement is a static text with bound
//! values.
use rusqlite::{Connection, OptionalExtension, params};

use crate::database::{Database, QueryError, WriteError, write_storage};

/// The table of the sets and windows.
pub const OPERATOR_UPGRADES_DDL: &str = "CREATE TABLE IF NOT EXISTS _operator_upgrades (set_key TEXT NOT NULL, \
  state TEXT NOT NULL CHECK (state IN ('attempting','done','failed','refused')), run TEXT, at INTEGER NOT NULL, \
  PRIMARY KEY (set_key)) STRICT; \
  CREATE INDEX IF NOT EXISTS _operator_upgrades_state ON _operator_upgrades (state, at);";

/// The trim keeps at most this number of `done` and window rows, the newest ones.
pub const KEEP_DONE: i64 = 1_000;
/// The trim deletes a `failed`, `refused` or `attempting` set that is older than this number of days.
pub const KEEP_FAILED_DAYS: i64 = 365;

/// The start of the key of a window row, and the first text after each such key. A package name holds no `:`, so the
/// key of a set is never in this range.
const WINDOW_LOW: &str = "window:";
const WINDOW_HIGH: &str = "window;";

/// The state of a set or a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetState {
    /// An attempt works on it.
    Attempting,
    /// The attempt ended with no failure.
    Done,
    /// The attempt failed: the set is not tried again.
    Failed,
    /// The set was refused before the upgrade started.
    Refused,
}

impl SetState {
    const ALL: [SetState; 4] = [SetState::Attempting, SetState::Done, SetState::Failed, SetState::Refused];

    /// The text of the state in the table.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            SetState::Attempting => "attempting",
            SetState::Done => "done",
            SetState::Failed => "failed",
            SetState::Refused => "refused",
        }
    }

    /// The state of `text`, or `None` for a text that names no state.
    #[must_use]
    pub fn parse(text: &str) -> Option<SetState> {
        SetState::ALL.into_iter().find(|state| state.as_str() == text)
    }
}

/// The key of the window that starts at `start_ms`.
#[must_use]
pub fn window_key(start_ms: i64) -> String {
    format!("{WINDOW_LOW}{start_ms}")
}

/// The key of a set: each `name@version` of `packages`, sorted and joined by `,`. The order of `packages` does not
/// change it.
#[must_use]
pub fn set_key(packages: &[(String, String)]) -> String {
    let mut entries: Vec<String> = packages.iter().map(|(name, version)| format!("{name}@{version}")).collect();
    entries.sort();
    entries.join(",")
}

fn trim_on(conn: &Connection, now_ms: i64) -> Result<(), WriteError> {
    conn.execute(TRIM_DONE, params![WINDOW_LOW, WINDOW_HIGH, KEEP_DONE]).map_err(write_storage)?;
    let oldest = now_ms.saturating_sub(KEEP_FAILED_DAYS.saturating_mul(24 * 60 * 60 * 1000));
    conn.execute(TRIM_OTHERS, params![WINDOW_LOW, WINDOW_HIGH, oldest]).map_err(write_storage)?;
    Ok(())
}

/// The `done` and window rows past the newest `?3` of them.
const TRIM_DONE: &str = "DELETE FROM _operator_upgrades WHERE set_key IN (SELECT set_key FROM _operator_upgrades \
  WHERE state = 'done' OR (set_key >= ?1 AND set_key < ?2) ORDER BY at DESC, set_key DESC LIMIT -1 OFFSET ?3)";

/// The other rows that are older than `?3`.
const TRIM_OTHERS: &str = "DELETE FROM _operator_upgrades WHERE state IN ('attempting', 'failed', 'refused') \
  AND NOT (set_key >= ?1 AND set_key < ?2) AND at < ?3";

impl Database {
    /// The state and the run of the row `key`, or `None` when no row has this key.
    ///
    /// # Errors
    /// `QueryError` of SQLite, also for a state that this version does not know.
    pub fn upgrade_set(&self, key: &str) -> Result<Option<(SetState, Option<String>)>, QueryError> {
        self.with_reader(|conn| {
            conn.query_row("SELECT state, run FROM _operator_upgrades WHERE set_key = ?1", [key], |row| {
                let text: String = row.get(0)?;
                let state = SetState::parse(&text).ok_or_else(|| {
                    let cause = format!("unknown set state {text:?}");
                    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, cause.into())
                })?;
                Ok((state, row.get(1)?))
            })
            .optional()
            .map_err(crate::database::storage)
        })
    }

    /// Writes the row `key` (a new row, or the new state and run of the row), and trims old rows.
    ///
    /// # Errors
    /// `WriteError` of the writer.
    pub fn upgrade_put(&self, key: &str, state: SetState, run: Option<&str>) -> Result<(), WriteError> {
        let now_ms = self.now_ms();
        let (key, run) = (key.to_string(), run.map(str::to_string));
        self.system_write(Vec::new(), move |tx| {
            tx.execute(
                "INSERT INTO _operator_upgrades (set_key, state, run, at) VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT (set_key) DO UPDATE SET state = excluded.state, run = excluded.run, at = excluded.at",
                params![key, state.as_str(), run, now_ms],
            )
            .map_err(write_storage)?;
            trim_on(tx, now_ms)
        })?;
        Ok(())
    }

    /// Writes the row `key` as `attempting`, with no run, when no row has this key, and then trims old rows. True when it
    /// wrote the row. One statement decides, so of two callers only one gets true.
    ///
    /// # Errors
    /// `WriteError` of the writer.
    pub fn upgrade_claim(&self, key: &str) -> Result<bool, WriteError> {
        let now_ms = self.now_ms();
        let key = key.to_string();
        let (_, claimed) = self.system_write(Vec::new(), move |tx| {
            let added = tx
                .execute(
                    "INSERT INTO _operator_upgrades (set_key, state, at) VALUES (?1, ?2, ?3) ON CONFLICT (set_key) DO NOTHING",
                    params![key, SetState::Attempting.as_str(), now_ms],
                )
                .map_err(write_storage)?;
            trim_on(tx, now_ms)?;
            Ok(added > 0)
        })?;
        Ok(claimed)
    }

    /// Deletes the row `key` of a set that ended for a transient cause (ruling 34). True when a row was deleted.
    ///
    /// # Errors
    /// `WriteError` of the writer.
    pub fn upgrade_remove(&self, key: &str) -> Result<bool, WriteError> {
        let key = key.to_string();
        let (_, removed) = self.system_write(Vec::new(), move |tx| {
            tx.execute("DELETE FROM _operator_upgrades WHERE set_key = ?1", [key]).map_err(write_storage)
        })?;
        Ok(removed > 0)
    }

    /// Ends each row that a stop left `attempting` (ruling 22): a set becomes `failed`, and a window becomes `done`
    /// (that window was used). Gives the key and the run of each set that became `failed`. Then trims old rows.
    ///
    /// # Errors
    /// `WriteError` of the writer.
    pub fn upgrades_at_start(&self) -> Result<Vec<(String, Option<String>)>, WriteError> {
        let now_ms = self.now_ms();
        let (_, sets) = self.system_write(Vec::new(), move |tx| {
            // A window keeps its time: the trim counts windows by it.
            tx.execute(
                "UPDATE _operator_upgrades SET state = 'done' WHERE state = 'attempting' AND set_key >= ?1 AND set_key < ?2",
                params![WINDOW_LOW, WINDOW_HIGH],
            )
            .map_err(write_storage)?;
            // Each window has ended, so each `attempting` row that stays is a set.
            let sets: Vec<(String, Option<String>)> = tx
                .prepare("SELECT set_key, run FROM _operator_upgrades WHERE state = 'attempting' ORDER BY at, set_key")
                .map_err(write_storage)?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(write_storage)?
                .collect::<rusqlite::Result<_>>()
                .map_err(write_storage)?;
            tx.execute("UPDATE _operator_upgrades SET state = 'failed', at = ?1 WHERE state = 'attempting'", [now_ms])
                .map_err(write_storage)?;
            trim_on(tx, now_ms)?;
            Ok(sets)
        })?;
        Ok(sets)
    }
}
