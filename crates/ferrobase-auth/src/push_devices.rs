//! The push devices of the users (part 1e-7, rulings 4, 5 and 16): the private table `_push_devices`. A row holds the
//! token of a phone; the token is never in an answer, a log line or a `Debug` text. A token has one owner: a
//! registration of a token that another user has moves it to the caller with a new id.
use ferrobase_data::WriteError;
use ferrobase_sync::auth::AuthRefusal;
use rusqlite::{OptionalExtension as _, Transaction, params};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{AuthError, AuthResult, random, service::Auth, sessions::refusal};

/// A fault of the table gets one fixed text; the database error goes in `cause`, for the log of the caller (it holds no
/// value of a request: SQLite names the table or the statement, never a bound value).
fn storage(error: impl std::fmt::Display) -> AuthError {
    AuthError::storage("the push devices cannot be read or written").with_cause(error.to_string())
}

/// The most characters of a bundle (ruling 5): one first character and 154 more.
const BUNDLE_MAX: usize = 155;

/// The fewest and the most characters of an iOS token (hex).
const IOS_TOKEN: std::ops::RangeInclusive<usize> = 64..=200;

/// The most characters of an Android token.
const ANDROID_TOKEN_MAX: usize = 1024;

fn invalid_request(message: &str) -> AuthError {
    AuthError::new("invalid_request", 400, message.to_string())
}

/// One select of the devices to send to, with `$which` as the column that `?1` names. A device goes out only while its
/// session or API token is live at `?3` (idle: last used after `?4`): a session past a limit gets no push before a
/// refresh or the sweep ends it. The filter is in SQL, so that `?2` counts live rows only.
macro_rules! targets_sql {
    ($which:literal) => {
        concat!(
            "SELECT d.id, d.user, d.platform, d.environment, d.bundle, d.token FROM _push_devices AS d \
             JOIN users AS u ON u.id = d.user WHERE ",
            $which,
            " IN (SELECT value FROM json_each(?1)) AND d.disabled_at IS NULL AND u.disabled = 0 \
             AND (EXISTS (SELECT 1 FROM _sessions AS s WHERE s.id = d.session AND s.user = d.user AND s.ended_at IS NULL \
             AND s.expires_at > ?3 AND s.last_used_at > ?4) \
             OR EXISTS (SELECT 1 FROM _api_tokens AS t WHERE t.id = d.session AND t.user = d.user AND t.revoked_at IS NULL \
             AND (t.expires_at IS NULL OR t.expires_at > ?3))) \
             ORDER BY d.id LIMIT ?2"
        )
    };
}

/// The checks of ruling 5, in the order platform, environment, bundle, token. Each message names the field and holds
/// no value of the request. Returns the token as it is stored (an iOS token in lower case).
fn checked(device: &NewPushDevice, apns_topic: Option<&str>) -> AuthResult<String> {
    let ios = match device.platform.as_str() {
        "ios" => true,
        "android" => false,
        _ => return Err(invalid_request("platform is ios or android")),
    };
    match (device.environment.as_str(), ios) {
        ("production", _) | ("sandbox", true) => {}
        ("sandbox", false) => return Err(invalid_request("environment is production for android")),
        _ => return Err(invalid_request("environment is production or sandbox")),
    }
    let bundle = device.bundle.as_bytes();
    let first = bundle.first().is_some_and(u8::is_ascii_alphanumeric);
    let rest = bundle.iter().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if !first || !rest || bundle.len() > BUNDLE_MAX {
        return Err(invalid_request("bundle is 1 to 155 characters of letters, digits, dot, underscore and hyphen"));
    }
    if ios && apns_topic.is_some_and(|topic| topic != device.bundle) {
        return Err(invalid_request("bundle is not the topic of this server"));
    }
    if ios {
        let hex = device.token.bytes().all(|byte| byte.is_ascii_hexdigit());
        if !hex || !IOS_TOKEN.contains(&device.token.len()) {
            return Err(invalid_request("token is 64 to 200 hex characters for ios"));
        }
        return Ok(device.token.to_ascii_lowercase());
    }
    let fits = device.token.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b':' | b'-'));
    if !fits || device.token.is_empty() || device.token.len() > ANDROID_TOKEN_MAX {
        return Err(invalid_request("token is 1 to 1024 characters of letters, digits, underscore, colon and hyphen for android"));
    }
    Ok(device.token.clone())
}

fn view_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<PushDeviceView> {
    Ok(PushDeviceView {
        id: row.get(0)?,
        platform: row.get(1)?,
        bundle: row.get(2)?,
        environment: row.get(3)?,
        created_at: row.get(4)?,
        last_seen_at: row.get(5)?,
        disabled_at: row.get(6)?,
        disabled_reason: row.get(7)?,
    })
}

/// Who registers: the user, and the session (or the API token) that the device is bound to.
struct Owner<'a> {
    user: &'a str,
    session: &'a str,
}

/// The time of a write, and the last use that a session must be newer than ([`Auth::idle_cut`]).
#[derive(Clone, Copy)]
struct Times {
    now: i64,
    idle_cut: i64,
}

/// The one write of a registration. Returns the row, and whether a token moved from another user; `None`, with no write,
/// when the session of `owner` is not a live one of the user. The check is in the write: an end of the session that ran
/// since the bearer check is seen.
fn register_in(
    tx: &Transaction<'_>,
    owner: &Owner<'_>,
    device: &NewPushDevice,
    token: &str,
    new_id: &str,
    Times { now, idle_cut }: Times,
) -> Result<Option<(PushDeviceView, bool)>, WriteError> {
    let Owner { user, session } = *owner;
    let live: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM _sessions WHERE id = ?1 AND user = ?2 AND ended_at IS NULL AND expires_at > ?3 \
         AND last_used_at > ?4) \
         OR EXISTS (SELECT 1 FROM _api_tokens WHERE id = ?1 AND user = ?2 AND revoked_at IS NULL \
         AND (expires_at IS NULL OR expires_at > ?3))",
        params![session, user, now, idle_cut],
        |row| row.get(0),
    )?;
    if !live {
        return Ok(None);
    }
    let found: Option<(String, String)> = tx
        .query_row("SELECT id, user FROM _push_devices WHERE platform = ?1 AND token = ?2", params![device.platform, token], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    let mut moved = false;
    let id = match found {
        Some((id, owner)) if owner == user => {
            tx.execute(
                "UPDATE _push_devices SET bundle = ?2, environment = ?3, last_seen_at = ?4, disabled_at = NULL, disabled_reason = NULL, \
                 session = ?5 WHERE id = ?1",
                params![id, device.bundle, device.environment, now, session],
            )?;
            id
        }
        other => {
            if let Some((old, _)) = other {
                tx.execute("DELETE FROM _push_devices WHERE id = ?1", [old])?;
                moved = true;
            }
            let count: i64 = tx.query_row("SELECT count(*) FROM _push_devices WHERE user = ?1", [user], |row| row.get(0))?;
            if count >= MAX_DEVICES_PER_USER {
                tx.execute(
                    "DELETE FROM _push_devices WHERE id = (SELECT id FROM _push_devices WHERE user = ?1 ORDER BY last_seen_at, id LIMIT 1)",
                    [user],
                )?;
            }
            tx.execute(
                "INSERT INTO _push_devices (id, user, platform, token, bundle, environment, created_at, last_seen_at, session) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8)",
                params![new_id, user, device.platform, token, device.bundle, device.environment, now, session],
            )?;
            new_id.to_string()
        }
    };
    let view = tx.query_row(
        "SELECT id, platform, bundle, environment, created_at, last_seen_at, disabled_at, disabled_reason FROM _push_devices WHERE id = ?1",
        [id],
        view_of,
    )?;
    Ok(Some((view, moved)))
}

/// The most devices of one user (ruling 5).
pub const MAX_DEVICES_PER_USER: i64 = 20;

/// The body of `POST /api/push/devices`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewPushDevice {
    /// `ios` or `android`.
    pub platform: String,
    /// The token of the device.
    pub token: String,
    /// The bundle id (iOS) or the package name (Android).
    pub bundle: String,
    /// `production` or `sandbox`.
    pub environment: String,
}

impl std::fmt::Debug for NewPushDevice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewPushDevice").field("platform", &self.platform).field("environment", &self.environment).finish_non_exhaustive()
    }
}

/// A device as its owner sees it: never the token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushDeviceView {
    /// The id of the row.
    pub id: String,
    /// `ios` or `android`.
    pub platform: String,
    /// The bundle.
    pub bundle: String,
    /// `production` or `sandbox`.
    pub environment: String,
    /// When the row was made, in milliseconds.
    pub created_at: i64,
    /// When the app last registered the token, in milliseconds.
    pub last_seen_at: i64,
    /// When a service called the token invalid, in milliseconds.
    pub disabled_at: Option<i64>,
    /// Why the device is disabled.
    pub disabled_reason: Option<String>,
}

/// A device to send to.
#[derive(Clone)]
pub struct PushDeviceRow {
    /// The id of the row.
    pub id: String,
    /// The owner.
    pub user: String,
    /// `ios` or `android`.
    pub platform: String,
    /// `production` or `sandbox`.
    pub environment: String,
    /// The bundle.
    pub bundle: String,
    /// The token.
    pub token: Zeroizing<String>,
}

impl std::fmt::Debug for PushDeviceRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushDeviceRow").field("id", &self.id).field("platform", &self.platform).finish_non_exhaustive()
    }
}

/// Which devices a send names.
pub enum PushTargets<'a> {
    /// The devices of these users.
    Users(&'a [String]),
    /// These devices.
    Devices(&'a [String]),
}

/// A device to disable (ruling 16).
pub struct Disable {
    /// The id of the row.
    pub id: String,
    /// The token that the service called invalid.
    pub token: Zeroizing<String>,
    /// Why: `unregistered` or `bad_token`.
    pub reason: &'static str,
}

impl std::fmt::Debug for Disable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Disable").field("id", &self.id).field("reason", &self.reason).finish_non_exhaustive()
    }
}

impl Auth {
    /// Ruling 5: checks `device` (`apns_topic` is `push.apns.topic` when it is set), and adds, keeps or moves the row.
    /// The row is bound to `session`, the session or the API token of the caller, and goes when that one ends.
    ///
    /// # Errors
    ///
    /// `invalid_request` (400) with the name of the field and no value; `session_ended`; `storage`.
    pub fn push_device_register(
        &self,
        user: &str,
        session: &str,
        device: NewPushDevice,
        apns_topic: Option<&str>,
    ) -> AuthResult<PushDeviceView> {
        let token = Zeroizing::new(checked(&device, apns_topic)?);
        // The liveness check reads `last_used_at`: the uses that are still in memory go to the rows first.
        self.flush_last_used()?;
        let now = self.timer.now_ms();
        let times = Times { now, idle_cut: self.idle_cut(now) };
        let (user, session, new_id) = (user.to_string(), session.to_string(), random::ulid(now)?);
        let made = self
            .db
            .system_write(Vec::new(), move |tx| register_in(tx, &Owner { user: &user, session: &session }, &device, &token, &new_id, times))
            .map_err(storage)?
            .1;
        let Some((view, moved)) = made else { return Err(refusal(&AuthRefusal::SessionEnded)) };
        if moved {
            tracing::debug!("push device moved");
        }
        Ok(view)
    }

    /// The rows of `user`, by `created_at` then `id`.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn push_devices(&self, user: &str) -> AuthResult<Vec<PushDeviceView>> {
        let user = user.to_string();
        self.db
            .auth_read(move |conn| {
                conn.prepare(
                    "SELECT id, platform, bundle, environment, created_at, last_seen_at, disabled_at, disabled_reason \
                     FROM _push_devices WHERE user = ?1 ORDER BY created_at, id",
                )?
                .query_map([user], view_of)?
                .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(storage)
    }

    /// Deletes the row `id` (of `user` when it is `Some`; any row for the operator). True when a row went.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn push_device_remove(&self, user: Option<&str>, id: &str) -> AuthResult<bool> {
        let (user, id) = (user.map(str::to_string), id.to_string());
        let (_, removed) = self
            .db
            .system_write(Vec::new(), move |tx| {
                match &user {
                    Some(user) => tx.execute("DELETE FROM _push_devices WHERE id = ?1 AND user = ?2", [&id, user]),
                    None => tx.execute("DELETE FROM _push_devices WHERE id = ?1", [&id]),
                }
                .map_err(WriteError::from)
            })
            .map_err(storage)?;
        Ok(removed > 0)
    }

    /// Deletes the devices that `targets` names; how many rows went. `_push_devices` is a private table: no collection
    /// rules apply to it, and server code, the only caller, has full authority.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn push_devices_remove(&self, targets: PushTargets<'_>) -> AuthResult<u64> {
        let (sql, ids) = match targets {
            PushTargets::Users(ids) => ("DELETE FROM _push_devices WHERE user IN (SELECT value FROM json_each(?1))", ids),
            PushTargets::Devices(ids) => ("DELETE FROM _push_devices WHERE id IN (SELECT value FROM json_each(?1))", ids),
        };
        let ids = serde_json::to_string(ids).map_err(|_| AuthError::storage("the ids of the push targets cannot be written"))?;
        let (_, removed) = self.db.system_write(Vec::new(), move |tx| tx.execute(sql, [ids]).map_err(WriteError::from)).map_err(storage)?;
        Ok(u64::try_from(removed).unwrap_or(u64::MAX))
    }

    /// The devices that `targets` names, of users that are not disabled and of sessions and API tokens that are live now,
    /// by `id`; at most `limit` rows.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn push_targets(&self, targets: PushTargets<'_>, limit: usize) -> AuthResult<Vec<PushDeviceRow>> {
        let (by_user, ids) = match targets {
            PushTargets::Users(ids) => (true, ids),
            PushTargets::Devices(ids) => (false, ids),
        };
        let ids = serde_json::to_string(ids).map_err(|_| AuthError::storage("the ids of the push targets cannot be written"))?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let sql = if by_user { targets_sql!("d.user") } else { targets_sql!("d.id") };
        // As the register: the uses in memory go to the rows, or a session in use could lose its pushes.
        self.flush_last_used()?;
        let now = self.timer.now_ms();
        let idle_cut = self.idle_cut(now);
        self.db
            .auth_read(move |conn| {
                conn.prepare(sql)?
                    .query_map(params![ids, limit, now, idle_cut], |row| {
                        Ok(PushDeviceRow {
                            id: row.get(0)?,
                            user: row.get(1)?,
                            platform: row.get(2)?,
                            environment: row.get(3)?,
                            bundle: row.get(4)?,
                            token: Zeroizing::new(row.get(5)?),
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(storage)
    }

    /// Disables each row of `disables` whose token is the same and whose `last_seen_at < started_at` (a registration in the millisecond of the start is kept); the ids of the disabled rows.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn push_disable(&self, started_at: i64, disables: &[Disable]) -> AuthResult<Vec<String>> {
        if disables.is_empty() {
            return Ok(Vec::new());
        }
        let now = self.timer.now_ms();
        let disables: Vec<(String, Zeroizing<String>, &'static str)> =
            disables.iter().map(|disable| (disable.id.clone(), disable.token.clone(), disable.reason)).collect();
        let (_, disabled) = self
            .db
            .system_write(Vec::new(), move |tx| {
                let mut disabled = Vec::new();
                for (id, token, reason) in &disables {
                    let changed = tx.execute(
                        "UPDATE _push_devices SET disabled_at = ?1, disabled_reason = ?2 \
                         WHERE id = ?3 AND token = ?4 AND last_seen_at < ?5 AND disabled_at IS NULL",
                        params![now, reason, id, token.as_str(), started_at],
                    )?;
                    if changed > 0 {
                        disabled.push(id.clone());
                    }
                }
                Ok::<Vec<String>, WriteError>(disabled)
            })
            .map_err(storage)?;
        Ok(disabled)
    }
}
