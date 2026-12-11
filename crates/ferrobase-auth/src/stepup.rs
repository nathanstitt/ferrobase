//! Step-up (spec 19.3): R8 proves the user again, and a `step` route requires a proof of the last
//! `auth.stepUpMinutes`. Tasks 26, 27 and 33 add the other factors of R8.
use ferrobase_sync::auth::SessionKind;
use rusqlite::{OptionalExtension as _, params};
use serde::Serialize;
use serde_json::json;

use crate::{
    AuthError, AuthResult,
    http::address::limit_key,
    password::{QueueKeys, Verified},
    secrets::MacLabel,
    service::{Auth, Caller, Request},
    sessions::{invalid_credentials, source_of, storage},
    settings::SignInWith,
    throttle::{LimitClass, ThrottleKey},
};

/// The answer of R8: when the proof was made, and until when a `step` route takes it, in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Proof {
    /// The time of the proof.
    pub proved_at: i64,
    /// The end of the step-up time.
    pub valid_until: i64,
}

fn not_allowed() -> AuthError {
    AuthError::new("not_allowed", 403, "this kind of session cannot prove the user again")
}

fn session_ended() -> AuthError {
    AuthError::new("session_ended", 401, "the session ended")
}

impl Auth {
    /// The step-up time, in milliseconds.
    fn step_up_ms(&self) -> i64 {
        i64::from(self.settings.step_up_minutes) * 60 * 1000
    }

    /// R8 with the password (spec 19.3): the password of the caller's user sets `proved_at` of the caller's session.
    /// Class A counts a failure by the account name and by the client address, and a failure is the event
    /// `sign_in.failed`. An impersonation session and an API token cannot prove.
    ///
    /// # Errors
    ///
    /// `not_allowed`, `invalid_request` (a password of more than 256 bytes), `rate_limited`, `busy`,
    /// `invalid_credentials`, `session_ended`, `storage`.
    pub async fn reauth_password(&self, caller: &Caller, password: &str, request: &Request<'_>) -> AuthResult<Proof> {
        if caller.kind != SessionKind::User {
            return Err(not_allowed());
        }
        if password.len() > crate::password::MAX_PASSWORD_BYTES {
            return Err(AuthError::new("invalid_request", 400, "a password has at most 256 bytes"));
        }
        let user = caller.user.to_string();
        let by_email = self.settings.sign_in_with == SignInWith::Email;
        let found: Option<(Option<String>, Option<String>)> = self
            .blocking({
                let user = user.clone();
                move |auth| {
                    let sql = if by_email {
                        "SELECT email, password FROM _credentials WHERE user = ?1"
                    } else {
                        "SELECT username, password FROM _credentials WHERE user = ?1"
                    };
                    auth.db
                        .auth_read(move |conn| conn.query_row(sql, [user], |row| Ok((row.get(0)?, row.get(1)?))).optional())
                        .map_err(storage)
                }
            })
            .await?;
        let (name, phc) = found.unwrap_or((None, None));
        // The account counter of class A is the one of the sign-in name, so that R2 and R8 share it.
        let key_text = name.unwrap_or_else(|| user.clone());
        let name_hash = self.master().mac_key(MacLabel::Throttle).mac(&[b"name", key_text.as_bytes()]);
        let address = limit_key(request.ip);
        let (address_key, name_key) = (ThrottleKey::Address(address), ThrottleKey::Name(name_hash));
        self.throttle.check(LimitClass::A, &address_key)?;
        self.throttle.check(LimitClass::A, &name_key)?;
        let ticket = self.hasher.admit(&QueueKeys { name: Some(name_hash), address: Some(address) })?;
        if !matches!(self.hasher.verify_with(ticket, password, phc.as_deref()).await?, Verified::Right { .. }) {
            self.throttle.fail(LimitClass::A, &address_key);
            self.throttle.fail(LimitClass::A, &name_key);
            self.failed_first_factor(&user, "password", json!({"purpose": "reauth"}), source_of(request)).await;
            return Err(invalid_credentials());
        }
        let now = self.timer.now_ms();
        let session = caller.session.clone();
        let changed = self
            .blocking(move |auth| {
                auth.db
                    .system_write(Vec::new(), move |tx| {
                        Ok(tx.execute(
                            "UPDATE _sessions SET proved_at = ?1 WHERE id = ?2 AND user = ?3 AND ended_at IS NULL",
                            params![now, session, user],
                        )?)
                    })
                    .map(|(_, changed)| changed)
                    .map_err(storage)
            })
            .await?;
        if changed == 0 {
            return Err(session_ended());
        }
        Ok(Proof { proved_at: now, valid_until: now.saturating_add(self.step_up_ms()) })
    }

    /// The check of a `step` route (spec 19.3): the caller's session proved the user in the last
    /// `auth.stepUpMinutes`. A refresh does not renew the proof. An impersonation session and an API token never pass.
    ///
    /// # Errors
    ///
    /// `reauth_required`, `session_ended`, `storage`.
    pub fn require_step_up(&self, caller: &Caller) -> AuthResult<()> {
        if caller.kind != SessionKind::User {
            return Err(AuthError::new("reauth_required", 403, "this kind of session has no proof of the user"));
        }
        let (session, user) = (caller.session.clone(), caller.user.to_string());
        let proved_at: Option<i64> = self
            .db
            .auth_read(move |conn| {
                conn.query_row(
                    "SELECT proved_at FROM _sessions WHERE id = ?1 AND user = ?2 AND ended_at IS NULL",
                    params![session, user],
                    |row| row.get(0),
                )
                .optional()
            })
            .map_err(storage)?;
        let proved_at = proved_at.ok_or_else(session_ended)?;
        // A proof "in the future" (the clock went back after it) is no proof: its age is never negative (review 10,
        // item 5).
        let age = self.timer.now_ms().saturating_sub(proved_at);
        if !(0..=self.step_up_ms()).contains(&age) {
            return Err(AuthError::new("reauth_required", 403, "the route needs a proof of the last minutes; call /reauth"));
        }
        Ok(())
    }
}
