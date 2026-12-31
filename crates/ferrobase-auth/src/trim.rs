//! The timers of a session (spec 8, 10): the trim each hour, the write of `last_used_at` each 5 minutes, and the
//! reload of the signing keys each 60 s. Each waits on the [`Timer`](ferrobase_sync::time::Timer) of the service, so a
//! test moves the time with its clock; each run sends a [`TimerReport`].
use std::{
    collections::HashMap,
    pin::Pin,
    sync::{Arc, PoisonError, Weak, atomic::Ordering},
    time::Duration,
};

use ferrobase_sync::time::every;
use rusqlite::params;
use serde_json::json;

use crate::{
    AuthError, AuthResult,
    events::{EventFields, Source, record_in},
    service::{Actor, Auth},
    sessions::{Which, storage},
};

/// The period of the trim (spec 8).
pub const TRIM_PERIOD: Duration = Duration::from_secs(60 * 60);
/// The period of the write of `last_used_at` (spec 8, D8).
pub const LAST_USED_PERIOD: Duration = Duration::from_secs(5 * 60);
/// The period of the reload of the signing keys (spec 10).
pub const KEYS_PERIOD: Duration = Duration::from_secs(60);
/// How long an API token stays after it expired or was revoked (spec 8).
const API_TOKEN_KEEP_MS: i64 = 30 * DAY_MS;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// What one trim did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrimReport {
    /// The time of the trim, in milliseconds.
    pub at: i64,
    /// The sessions that it ended at their idle or absolute limit.
    pub sessions_ended: usize,
    /// The ended sessions that it deleted.
    pub sessions_deleted: usize,
    /// The expired rows of `_auth_tokens`, `_pending`, `_otp` and `_oauth_flows`, and the TOTP enrolments that ended
    /// before they were complete (review 25, item 2), that it deleted.
    pub tokens_deleted: usize,
    /// The API tokens that it deleted.
    pub api_tokens_deleted: usize,
    /// The retired signing keys that it deleted.
    pub keys_deleted: usize,
    /// The events that it deleted.
    pub events_deleted: usize,
    /// The impersonation marks that it deleted.
    pub marks_deleted: usize,
    /// The step-up grants that it deleted: each grant whose end is more than a day old.
    pub grants_deleted: usize,
    /// The dead pairs whose access tokens all expired, that it deleted.
    pub dead_pairs_deleted: usize,
}

/// One run of a timer of [`Auth::open`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimerReport {
    /// The trim ran.
    Trim(TrimReport),
    /// The uses of access tokens were written: the count of sessions.
    LastUsed(usize),
    /// The signing keys were loaded again.
    KeysReloaded,
    /// A run failed; the log has the detail, and the timer goes on.
    Failed {
        /// The name of the timer.
        task: &'static str,
        /// The error code.
        code: &'static str,
    },
}

/// A live session at a limit: the id, the user, the last use, the absolute limit, and the source of the session.
type AtLimit = (String, String, i64, i64, String, String);

impl Auth {
    /// Starts the three timers. They hold the service weakly, and stop when it is dropped.
    pub(crate) fn start_timers(self: &Arc<Self>) -> AuthResult<()> {
        if tokio::runtime::Handle::try_current().is_err() {
            return Err(AuthError::storage("the auth service starts its timers on a tokio runtime; open it inside one"));
        }
        let timers = [
            timer(self, "auth.trim", TRIM_PERIOD, |auth| auth.trim().map(TimerReport::Trim)),
            timer(self, "auth.last_used", LAST_USED_PERIOD, |auth| auth.flush_last_used().map(TimerReport::LastUsed)),
            timer(self, "auth.keys", KEYS_PERIOD, |auth| auth.reload_keys().map(|()| TimerReport::KeysReloaded)),
        ];
        let mut started = Vec::with_capacity(timers.len());
        for timer in timers {
            started.push(timer.map_err(|error| AuthError::storage(error.to_string()))?);
        }
        *self.timers.lock().unwrap_or_else(PoisonError::into_inner) = started;
        Ok(())
    }

    /// Writes the uses of access tokens that are kept in memory to `last_used_at`, with one statement, and returns
    /// the count of sessions (spec 8, D8). `last_used_at` never goes back. Each use stays in memory until its write has
    /// committed, so a check of a session always sees it in the row or in memory (review 14, item 4); after the commit a
    /// use leaves memory unless a later use of the session came meanwhile. On an error the uses stay in memory.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn flush_last_used(&self) -> AuthResult<usize> {
        let taken: HashMap<String, i64> = self.pending_use.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if taken.is_empty() {
            return Ok(0);
        }
        let rows: Vec<(&String, &i64)> = taken.iter().collect();
        let text = serde_json::to_string(&rows).map_err(|error| AuthError::storage(format!("the uses do not serialize: {error}")))?;
        #[cfg(feature = "test-support")]
        if let Some(step) = self.take_flush_hold() {
            step.wait();
        }
        let written = self.db.system_write(Vec::new(), move |tx| {
            Ok(tx.execute(
                "UPDATE _sessions SET last_used_at = max(_sessions.last_used_at, u.at) \
                 FROM (SELECT value ->> 0 AS id, value ->> 1 AS at FROM json_each(?1)) AS u WHERE _sessions.id = u.id",
                [text],
            )?)
        });
        match written {
            Ok(_) => {
                let mut pending = self.pending_use.lock().unwrap_or_else(PoisonError::into_inner);
                for (session, at) in &taken {
                    if pending.get(session).is_some_and(|kept| kept <= at) {
                        pending.remove(session);
                    }
                }
                drop(pending);
                self.last_used_statements.fetch_add(1, Ordering::SeqCst);
                Ok(taken.len())
            }
            Err(error) => Err(storage(error)),
        }
    }

    /// A session whose last use is at this time or before it is past the idle limit at `now`.
    pub(crate) fn idle_cut(&self, now: i64) -> i64 {
        now.saturating_sub(i64::from(self.settings.session_idle_days) * DAY_MS)
    }

    /// The trim (spec 8): it ends the live sessions past their idle or absolute limit (the event `session.expired`) and
    /// the live sessions whose user is gone or in the state "deleted" (the reason `deleted`; review 10, item 1; spec 6a), and deletes the sessions 30 days (`auth.sessionKeepDays`) after their end with their refresh token families,
    /// the expired rows of `_auth_tokens`, `_pending`, `_otp` and `_oauth_flows`, the API tokens 30 days after they
    /// expired or were revoked, the old grace pairs, the dead pairs whose access tokens all expired, the retired signing
    /// keys, and the events and impersonation marks older than `auth.eventKeepDays`. Each limit is by the clock now: a clock that went back deletes less, never
    /// more.
    ///
    /// # Errors
    ///
    /// `storage`; the trim then changed nothing in its transaction.
    pub fn trim(&self) -> AuthResult<TrimReport> {
        self.flush_last_used()?;
        let auth = self.arc()?;
        let now = self.timer.now_ms();
        // A dead pair is the one row that a clock that jumps forward must not remove: after the clock goes back, the
        // access token of a dead generation has not expired, and nothing else refuses it. So its trim takes the earlier
        // of the wall clock and the time that the monotonic clock gives since the start. What stays open: a restart
        // while the clock is forward.
        let (opened_at, opened) = self.opened;
        let run_for = i64::try_from(self.timer.instant().saturating_duration_since(opened).as_millis()).unwrap_or(i64::MAX);
        let dead_cut = now.min(opened_at.saturating_add(run_for));
        let idle_cut = self.idle_cut(now);
        let keep_cut = now.saturating_sub(i64::from(self.settings.session_keep_days) * DAY_MS);
        let event_cut = now.saturating_sub(i64::from(self.settings.event_keep_days) * DAY_MS);
        let api_cut = now.saturating_sub(API_TOKEN_KEEP_MS);
        let (_, (mut report, ended)) = self
            .db
            .system_write(Vec::new(), move |tx| {
                let mut report = TrimReport { at: now, ..TrimReport::default() };
                let mut ended = Vec::new();
                // A live session whose user is gone or deleted (a delete that no op of auth ended; review 10, item 1;
                // spec 6a).
                let orphans: Vec<String> = tx
                    .prepare(
                        "SELECT s.id FROM _sessions s WHERE s.ended_at IS NULL \
                         AND NOT EXISTS (SELECT 1 FROM users u WHERE u.id = s.user AND u.deleted = 0)",
                    )?
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                for id in orphans {
                    ended.extend(auth.ended_in(tx, Which::One(&id), "deleted", now)?);
                }
                let at_limit: Vec<AtLimit> = tx
                    .prepare(
                        "SELECT id, user, last_used_at, expires_at, ip, user_agent FROM _sessions \
                         WHERE ended_at IS NULL AND (last_used_at <= ?1 OR expires_at <= ?2)",
                    )?
                    .query_map(params![idle_cut, now], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                for (id, user, last_used_at, expires_at, ip, user_agent) in at_limit {
                    let reason = if now >= expires_at {
                        "absolute"
                    } else if auth.pending_use_of(&id).is_some_and(|used| used.max(last_used_at) > idle_cut) {
                        // A use that came after the write of the uses: not idle.
                        continue;
                    } else {
                        "idle"
                    };
                    let now_ended = auth.ended_in(tx, Which::One(&id), reason, now)?;
                    if now_ended.is_empty() {
                        continue;
                    }
                    let source = Source { ip, user_agent };
                    let fields = EventFields {
                        at: now,
                        user: Some(&user),
                        actor: Some(&Actor::System),
                        session: Some(&id),
                        api_token: None,
                        source: &source,
                        detail: json!({"reason": reason}),
                    };
                    record_in(tx, "session.expired", fields)?;
                    ended.extend(now_ended);
                }
                report.sessions_ended = ended.len();
                report.sessions_deleted = tx.execute("DELETE FROM _sessions WHERE ended_at IS NOT NULL AND ended_at <= ?1", [keep_cut])?;
                tx.execute("UPDATE _sessions SET grace_pair = NULL WHERE grace_pair IS NOT NULL AND prev_until <= ?1", [now])?;
                for sql in [
                    "DELETE FROM _auth_tokens WHERE expires_at <= ?1",
                    "DELETE FROM _pending WHERE expires_at <= ?1",
                    "DELETE FROM _otp WHERE expires_at <= ?1",
                    "DELETE FROM _oauth_flows WHERE expires_at <= ?1",
                    "DELETE FROM _totp WHERE confirmed_at IS NULL AND expires_at <= ?1",
                ] {
                    report.tokens_deleted += tx.execute(sql, [now])?;
                }
                // A dead pair is kept while an access token of it can still be used (G114 spec 4.3).
                report.dead_pairs_deleted = tx.execute("DELETE FROM _session_dead_pairs WHERE until <= ?1", [dead_cut])?;
                // The devices of an expired API token go now: its row stays for some days more.
                tx.execute("DELETE FROM _push_devices WHERE session IN (SELECT id FROM _api_tokens WHERE expires_at <= ?1)", [now])?;
                // A row of a disable waits for the change worker, which closes its sockets and writes the revoke time
                // (review 29): the trim keeps it until then, and the normal retention counts from that time.
                report.api_tokens_deleted = tx.execute(
                    "DELETE FROM _api_tokens WHERE (revoked_at IS NULL OR revoked_at <> ?2) \
                     AND ((expires_at IS NOT NULL AND expires_at <= ?1) OR (revoked_at IS NOT NULL AND revoked_at <= ?1))",
                    params![api_cut, crate::schema::DISABLE_REVOKED],
                )?;
                // A grant lives at most `auth.stepUpMinutes`. A day after its expiry, no read needs it. A revoked or
                // an ended grant also goes by its expiry, which is never later than its proof. Rows that are not live
                // stay until then; each create needs a fresh proof, so this bounds them.
                report.grants_deleted = tx.execute("DELETE FROM _operator_grants WHERE expires_at <= ?1", [now.saturating_sub(DAY_MS)])?;
                report.events_deleted = tx.execute("DELETE FROM _auth_events WHERE at <= ?1", [event_cut])?;
                report.marks_deleted = tx.execute("DELETE FROM _impersonation_commits WHERE at <= ?1", [event_cut])?;
                Ok((report, ended))
            })
            .map_err(storage)?;
        self.generation_map().drop_expired(dead_cut);
        self.after_end(ended);
        report.keys_deleted = self.keys.remove_retired(&self.db)?;
        Ok(report)
    }
}

/// A timer of `auth` that runs `run` on a blocking thread each `period`, and sends its report.
fn timer(
    auth: &Arc<Auth>,
    task: &'static str,
    period: Duration,
    run: fn(&Auth) -> AuthResult<TimerReport>,
) -> Result<ferrobase_sync::time::Every, ferrobase_sync::time::TimerError> {
    let weak: Weak<Auth> = Arc::downgrade(auth);
    every(task, auth.timer.clone(), period, move || -> Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        let weak = weak.clone();
        Box::pin(async move {
            let Some(auth) = weak.upgrade() else { return };
            let reports = auth.reports.clone();
            let outcome = ferrobase_spawn::spawn_blocking(move || run(&auth)).await;
            let report = match outcome {
                Ok(Ok(report)) => report,
                // The read-only mode refuses each write of a timer while it lasts: no fault, so no warning each period.
                Ok(Err(error)) if error.code == "read_only" => {
                    tracing::debug!(task, "a timer of auth did not write: the app is read-only; it runs again at its next period");
                    TimerReport::Failed { task, code: error.code }
                }
                Ok(Err(error)) => {
                    tracing::warn!(task, code = error.code, message = %error.message, "a timer of auth failed; it runs again at its next period");
                    TimerReport::Failed { task, code: error.code }
                }
                Err(error) => {
                    tracing::error!(task, %error, "a timer of auth did not end");
                    TimerReport::Failed { task, code: "storage" }
                }
            };
            // No receiver is no error: the reports are for the tests and the log.
            let _ = reports.send(report);
        })
    })
}
