//! Step-up (spec 19.3): R8 proves the user again, and a `step` route requires a proof of the last
//! `auth.stepUpMinutes`. For a user with a complete TOTP enrolment, R8 needs the second factor too (a TOTP code or a
//! recovery code); such a proof also sets the session's `mfa_at`, so R27 and R28 take it. A user with no password
//! proves with an OTP code while OTP is on (Task 27); Task 33 adds the provider flow.
use std::fmt;

use ferrobase_data::UserId;
use ferrobase_sync::auth::SessionKind;
use rusqlite::{OptionalExtension as _, params};
use serde::Serialize;
use serde_json::json;

use crate::{
    AuthError, AuthResult,
    events::{EventFields, record_in},
    http::address::limit_key,
    mail::MailKind,
    mfa::{Proved, SecondFactor, SecondFactorCheck, check_second_factor},
    otp::{OtpCheck, check_in},
    password::{QueueKeys, Verified},
    recovery,
    secrets::{MacLabel, WrapLabel},
    service::{Auth, Caller, Request},
    sessions::{invalid_credentials, source_of, storage},
    settings::SignInWith,
    throttle::{LimitClass, ThrottleKey, limited},
};

/// The first factor of a proof of R8.
#[derive(Clone, Copy)]
pub enum FirstFactor<'a> {
    /// The password of the user.
    Password(&'a str),
    /// A code of R22, for a user with no password while OTP is on (spec 19.3).
    Otp {
        /// The `otpId` of R22.
        otp_id: &'a str,
        /// The 6 digits of the mail.
        code: &'a str,
    },
    /// The identity of a provider flow of the purpose `reauth` (R37; spec 19.3). It must be linked to the caller's
    /// user, with or without a password (review 33, item 3).
    Provider {
        /// The issuer of the identity.
        issuer: &'a str,
        /// The subject of the identity.
        subject: &'a str,
    },
}

impl fmt::Debug for FirstFactor<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Password(_) => "Password(..)",
            Self::Otp { .. } => "Otp(..)",
            Self::Provider { .. } => "Provider(..)",
        })
    }
}

/// The proof of R8 (spec 19.3): a first factor, and the second factor when the user has TOTP.
#[derive(Debug, Clone, Copy)]
pub struct ReauthProof<'a> {
    /// The first factor.
    pub first: FirstFactor<'a>,
    /// The second factor: required when the user has a complete TOTP enrolment.
    pub second: Option<SecondFactor<'a>>,
}

/// What the write of R8 found.
enum Reauthed {
    /// The proof is made; with a recovery code, the count of the codes left; true when the session's MFA state became
    /// true (its sockets then connect again: review 30, item 2).
    Proved(Option<i64>, bool),
    /// The session ended.
    Ended,
    /// The user has TOTP and the proof has no second factor.
    NoSecondFactor,
    /// The second factor is wrong; it counted.
    Wrong,
    /// The wrong second-factor codes of the user are at the limit: the wait in milliseconds.
    Locked(i64),
    /// As `Locked`, and the factor was a wrong recovery code: it counts in class A (review 27, item 3).
    LockedWrong(i64),
    /// The OTP code of the first factor is not right; true when it was a wrong code of the caller's row (it counted).
    OtpRefused(bool),
    /// The user is disabled now.
    Disabled,
    /// The identity of the provider flow is not linked to the caller's user.
    NotLinked,
}

/// `forbidden` of a provider proof that is not the caller's (spec 20.3).
pub(crate) fn forbidden_provider() -> AuthError {
    AuthError::new("forbidden", 403, "the identity of the provider is not this user's")
}

fn invalid_code() -> AuthError {
    AuthError::new("invalid_code", 401, "the code is wrong, used or expired")
}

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

    /// R8 (spec 19.3): the first factor of the caller's user, and for a user with a complete TOTP enrolment the second
    /// factor too, set `proved_at` of the caller's session; a proof with the second factor also sets `mfa_at`, so that
    /// R27 and R28 take it (review 24, item 2). The second factor is checked by `check_second_factor` in the write:
    /// a used recovery code writes `mfa.recovery_used` and sends the notice mail; a wrong code counts in the user's
    /// counter in the database (review 25, items 1 and 4). Class A counts a failure by the account name and by the
    /// client address, and a failure is the event `sign_in.failed`. An impersonation session and an API token cannot
    /// prove.
    ///
    /// # Errors
    ///
    /// `not_allowed`, `invalid_request` (a password of more than 256 bytes), `rate_limited`, `busy`,
    /// `invalid_credentials`, `invalid_code` (no second factor, or a wrong one), `session_ended`, `storage`.
    pub async fn reauth(&self, caller: &Caller, proof: ReauthProof<'_>, request: &Request<'_>) -> AuthResult<Proof> {
        if caller.kind != SessionKind::User {
            return Err(not_allowed());
        }
        if let FirstFactor::Password(password) = proof.first
            && password.len() > crate::password::MAX_PASSWORD_BYTES
        {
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
        // An OTP code of the first factor is checked in the write below, after the check for a second factor, so that a
        // proof with no second factor leaves the code unused (review 27, item 4). `Some(None)`: an id of another form.
        let mut otp: Option<(String, Option<[u8; 32]>)> = None;
        // The identity of a provider flow, checked in the write: it must be linked to the caller's user.
        let mut identity: Option<(String, String)> = None;
        match proof.first {
            FirstFactor::Provider { issuer, subject } => {
                // Also a user with a password may prove with a linked provider (review 33, item 3): a provider sign-in
                // gives a fresh session, so a refusal here bounds nothing.
                identity = Some((issuer.to_string(), subject.to_string()));
            }
            FirstFactor::Password(password) => {
                let ticket = self.hasher.admit(&QueueKeys { name: Some(name_hash), address: Some(address) })?;
                if !matches!(self.hasher.verify_with(ticket, password, phc.as_deref()).await?, Verified::Right { .. }) {
                    self.throttle.fail(LimitClass::A, &address_key);
                    self.throttle.fail(LimitClass::A, &name_key);
                    self.failed_first_factor(&user, "password", json!({"purpose": "reauth"}), source_of(request)).await;
                    return Err(invalid_credentials());
                }
            }
            FirstFactor::Otp { otp_id, code } => {
                // An OTP code is the first factor only of a user with no password, while OTP is on (spec 19.3). The
                // code of such a refusal is not checked, so it stays for a sign-in.
                if !self.settings.otp_enabled || phc.is_some() {
                    return Err(AuthError::new("invalid_code", 401, "this user proves with the password, not with a code"));
                }
                otp = Some((otp_id.to_string(), self.otp_mac(otp_id, code)));
            }
        }
        let id = UserId::from(user.clone());
        let proved = match proof.second {
            Some(second) => Some(Proved::of(self, &id, second).await?),
            None => None,
        };
        let method = proved.as_ref().map(Proved::method);
        let (now, session, limit, source) = (self.timer.now_ms(), caller.session.clone(), self.second_factor_limit(), source_of(request));
        let outcome = self
            .blocking(move |auth| {
                // The master key is read on the writer, where a rotation swaps it (plan Correction 22).
                let service = auth.arc()?;
                auth.db
                    .system_write(Vec::new(), move |tx| {
                        let live: bool = tx.query_row(
                            "SELECT EXISTS (SELECT 1 FROM _sessions WHERE id = ?1 AND user = ?2 AND ended_at IS NULL)",
                            params![session, id.as_str()],
                            |row| row.get(0),
                        )?;
                        if !live {
                            return Ok(Reauthed::Ended);
                        }
                        let enrolled =
                            crate::totp::confirmed(tx, &id).map_err(|error| ferrobase_data::WriteError::Storage(error.message))?;
                        let mut left = None;
                        if enrolled && proved.is_none() {
                            return Ok(Reauthed::NoSecondFactor);
                        }
                        if let Some((issuer, subject)) = &identity {
                            let linked: bool = tx.query_row(
                                "SELECT EXISTS (SELECT 1 FROM _oauth_identities WHERE issuer = ?1 AND subject = ?2 AND user = ?3)",
                                params![issuer, subject, id.as_str()],
                                |row| row.get(0),
                            )?;
                            if !linked {
                                return Ok(Reauthed::NotLinked);
                            }
                        }
                        if let Some((otp_id, mac)) = &otp {
                            let checked = match mac {
                                Some(mac) => check_in(tx, otp_id, mac, Some(id.as_str()), now)?,
                                None => OtpCheck::Unknown,
                            };
                            match checked {
                                OtpCheck::Right(_) => {}
                                OtpCheck::Disabled => return Ok(Reauthed::Disabled),
                                OtpCheck::Wrong(_) => return Ok(Reauthed::OtpRefused(true)),
                                OtpCheck::Unknown => return Ok(Reauthed::OtpRefused(false)),
                            }
                        }
                        if let (true, Some(proved)) = (enrolled, &proved) {
                            let master = service.master();
                            match check_second_factor(tx, master.wrap_key(WrapLabel::Totp), &id, proved, now, limit)? {
                                SecondFactorCheck::Right => {}
                                SecondFactorCheck::Wrong => return Ok(Reauthed::Wrong),
                                SecondFactorCheck::Locked(wait) => return Ok(Reauthed::Locked(wait)),
                                SecondFactorCheck::LockedWrong(wait) => return Ok(Reauthed::LockedWrong(wait)),
                            }
                            if proved.is_recovery() {
                                let codes_left = recovery::left_in(tx, id.as_str())?;
                                let fields = EventFields {
                                    at: now,
                                    user: Some(id.as_str()),
                                    actor: None,
                                    session: Some(&session),
                                    api_token: None,
                                    source: &source,
                                    detail: json!({"codesLeft": codes_left}),
                                };
                                record_in(tx, "mfa.recovery_used", fields)?;
                                left = Some(codes_left);
                            }
                        }
                        // A proof with the second factor sets `mfa_at` too: the last proof had both factors.
                        let mfa_was: Option<Option<i64>> = tx
                            .query_row("SELECT mfa_at FROM _sessions WHERE id = ?1 AND user = ?2", params![session, id.as_str()], |row| {
                                row.get(0)
                            })
                            .optional()?;
                        let mfa_changed = enrolled && matches!(mfa_was, Some(None));
                        tx.execute(
                            "UPDATE _sessions SET proved_at = ?1, mfa_at = CASE WHEN ?4 THEN ?1 ELSE mfa_at END \
                             WHERE id = ?2 AND user = ?3 AND ended_at IS NULL",
                            params![now, session, id.as_str(), enrolled],
                        )?;
                        Ok(Reauthed::Proved(left, mfa_changed))
                    })
                    .map(|(_, outcome)| outcome)
                    .map_err(storage)
            })
            .await?;
        match outcome {
            Reauthed::Proved(left, mfa_changed) => {
                if mfa_changed {
                    // `session.mfa` changed: the session's sockets connect again (spec 22a; review 30, item 2).
                    self.sockets.refresh_sessions(std::slice::from_ref(&caller.session));
                }
                if left.is_some()
                    && let Ok(view) = self.user_view(&user)
                    && let Some(email) = &view.email
                {
                    self.send_mail(self.notice_mail(MailKind::RecoveryUsed, email, Some(&view.name)));
                }
                Ok(Proof { proved_at: now, valid_until: now.saturating_add(self.step_up_ms()) })
            }
            Reauthed::Ended => Err(session_ended()),
            Reauthed::NoSecondFactor => Err(invalid_code()),
            Reauthed::Locked(wait) => Err(limited(wait)),
            Reauthed::Disabled => Err(AuthError::new("user_disabled", 403, "the user is disabled")),
            Reauthed::NotLinked => Err(forbidden_provider()),
            Reauthed::OtpRefused(counted) => {
                self.throttle.fail(LimitClass::A, &address_key);
                if counted {
                    self.throttle.fail(LimitClass::A, &name_key);
                    self.failed_first_factor(&user, "otp", json!({"purpose": "reauth"}), source_of(request)).await;
                }
                Err(invalid_code())
            }
            Reauthed::LockedWrong(wait) => {
                self.throttle.fail(LimitClass::A, &address_key);
                self.throttle.fail(LimitClass::A, &name_key);
                self.failed_first_factor(&user, "recovery_code", json!({"purpose": "reauth"}), source_of(request)).await;
                Err(limited(wait))
            }
            Reauthed::Wrong => {
                self.throttle.fail(LimitClass::A, &address_key);
                self.throttle.fail(LimitClass::A, &name_key);
                let method = method.unwrap_or("totp");
                self.failed_first_factor(&user, method, json!({"purpose": "reauth"}), source_of(request)).await;
                Err(invalid_code())
            }
        }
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
        match self.proof_check(caller)? {
            ProofCheck::Valid(_) => Ok(()),
            ProofCheck::NoSecondFactor => Err(AuthError::new(
                "reauth_required",
                403,
                "the route needs a proof of the second factor in the last minutes; call /reauth",
            )),
            ProofCheck::Stale => Err(AuthError::new("reauth_required", 403, "the route needs a proof of the last minutes; call /reauth")),
        }
    }

    /// The end of the step-up proof of `caller` (plan G16 PR 2, ruling 21). When [`Auth::require_step_up`] passes, it
    /// is `proved_at + auth.stepUpMinutes`. It is `None` when the proof is stale or has no second factor. It is also
    /// `None` when the caller is not the session of a user.
    ///
    /// # Errors
    ///
    /// `session_ended`, `storage`.
    pub fn step_up_until(&self, caller: &Caller) -> AuthResult<Option<i64>> {
        if caller.kind != SessionKind::User {
            return Ok(None);
        }
        Ok(match self.proof_check(caller)? {
            ProofCheck::Valid(until) => Some(until),
            ProofCheck::NoSecondFactor | ProofCheck::Stale => None,
        })
    }

    /// The read and the checks of a step-up proof of a session of a user.
    fn proof_check(&self, caller: &Caller) -> AuthResult<ProofCheck> {
        let (session, user) = (caller.session.clone(), caller.user.to_string());
        let found: Option<(i64, Option<i64>, bool)> = self
            .db
            .auth_read(move |conn| {
                conn.query_row(
                    "SELECT proved_at, mfa_at, \
                     EXISTS (SELECT 1 FROM _totp WHERE user = ?2 AND confirmed_at IS NOT NULL) \
                     FROM _sessions WHERE id = ?1 AND user = ?2 AND ended_at IS NULL",
                    params![session, user],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()
            })
            .map_err(storage)?;
        let (proved_at, mfa_at, enrolled) = found.ok_or_else(session_ended)?;
        // For a user with TOTP, the last proof must have had the second factor too, on each `step` route (review 26,
        // item 1): a proof of the password only, from before the enrolment, is no proof.
        if enrolled && mfa_at.is_none_or(|mfa_at| mfa_at < proved_at) {
            return Ok(ProofCheck::NoSecondFactor);
        }
        // A proof "in the future" (the clock went back after it) is no proof: its age is never negative (review 10,
        // item 5).
        let age = self.timer.now_ms().saturating_sub(proved_at);
        if !(0..=self.step_up_ms()).contains(&age) {
            return Ok(ProofCheck::Stale);
        }
        Ok(ProofCheck::Valid(proved_at.saturating_add(self.step_up_ms())))
    }
}

/// What the check of a step-up proof found.
enum ProofCheck {
    /// The proof is valid until this time, in milliseconds.
    Valid(i64),
    /// The user has TOTP, and the last proof had no second factor.
    NoSecondFactor,
    /// The proof is older than `auth.stepUpMinutes`, or in the future.
    Stale,
}
