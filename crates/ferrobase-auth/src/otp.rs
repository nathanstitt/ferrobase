//! Email OTP (spec 17, D21): a sign-in method in the place of the password, off by default (`auth.otp.enabled`). R22
//! answers with a new `otpId` before it reads the user (spec 14.1); a task after the answer stores the code of a user
//! who exists, is not disabled and has accepted the invite, and mails it. R23 takes the `otpId` and the code; a right
//! code deletes the row, sets `email_verified` and goes through [`mfa::after_first_factor`](crate::mfa), so a user with
//! TOTP gets a pending step. An OTP code is never a second factor. For a user with no password, an OTP code is also the
//! first factor of R8 (spec 19.3).
use std::fmt;

use data_encoding::BASE64URL_NOPAD;
use ferrobase_data::{Op, Row, UserId, Value as DataValue, WriteError};
use rusqlite::{OptionalExtension as _, Transaction, params};
use serde::Serialize;
use serde_json::json;
use subtle::ConstantTimeEq as _;
use tokio::sync::oneshot;
use zeroize::Zeroizing;

use crate::{
    AuthError, AuthResult,
    http::address::limit_key,
    mail::{Mail, MailKind, text_for},
    manage::Refusal,
    names, random,
    secrets::MacLabel,
    service::{Auth, Request, SignedIn},
    sessions::{source_of, storage},
    settings::SignInWith,
    throttle::{LimitClass, ThrottleKey},
};

/// The wrong codes that end an OTP code (spec 17).
pub const OTP_TRIES: i64 = 5;

/// The length of an `otpId`: 16 random bytes in base64url.
pub const OTP_ID_LENGTH: usize = 22;

/// The bound of the rejection draw of a code: the largest multiple of 1 000 000 that a `u32` holds, so that each code
/// of 6 digits has the same chance.
const DRAW_BOUND: u32 = 4_294_000_000;

/// The answer of R22: the id of the code and its end, in milliseconds. It is the same for each address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OtpIssued {
    /// The id of the code: R23 takes it.
    pub otp_id: String,
    /// The end of the code.
    pub expires_at: i64,
}

/// What a check of an OTP code found.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum OtpCheck {
    /// No live row has the id (or the row is of another user than the one asked for).
    Unknown,
    /// A wrong code of the row of this user; it counted, and the 5th deleted the row.
    Wrong(String),
    /// The right code of this user; the row is deleted.
    Right(String),
}

impl fmt::Debug for OtpCheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unknown => "Unknown",
            Self::Wrong(_) => "Wrong(..)",
            Self::Right(_) => "Right(..)",
        })
    }
}

fn invalid_code() -> AuthError {
    AuthError::new("invalid_code", 401, "the code is wrong, used or expired")
}

fn user_disabled() -> AuthError {
    AuthError::new("user_disabled", 403, "the user is disabled")
}

fn otp_off() -> AuthError {
    AuthError::new("not_found", 404, "OTP sign-in is off")
}

/// A new code of 6 digits from `getrandom`, with rejection: a draw at or above [`DRAW_BOUND`] is refused.
fn new_code() -> AuthResult<Zeroizing<String>> {
    loop {
        let draw = u32::from_be_bytes(random::bytes::<4>()?);
        if draw < DRAW_BOUND {
            return Ok(Zeroizing::new(format!("{:06}", draw % 1_000_000)));
        }
    }
}

/// The keyed hash of `code` for the id `otp_id` (spec 5.2, 17).
fn code_mac(auth: &Auth, otp_id: &str, code: &str) -> [u8; 32] {
    auth.master().mac_key(MacLabel::Code).mac(&[otp_id.as_bytes(), code.as_bytes()])
}

/// Checks `code` for the row `otp_id` in `tx`. The read of the row, the match and the count of a wrong code are one
/// write, so requests at once test at most [`OTP_TRIES`] codes of one row. A right code deletes the row. With `owner`,
/// a row of another user is [`OtpCheck::Unknown`] and does not count.
pub(crate) fn check_in(tx: &Transaction<'_>, otp_id: &str, mac: &[u8; 32], owner: Option<&str>, now: i64) -> rusqlite::Result<OtpCheck> {
    let row: Option<(String, Vec<u8>)> = tx
        .query_row("SELECT user, code_mac FROM _otp WHERE id = ?1 AND expires_at > ?2", params![otp_id, now], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    let Some((user, stored)) = row else { return Ok(OtpCheck::Unknown) };
    if owner.is_some_and(|owner| owner != user) {
        return Ok(OtpCheck::Unknown);
    }
    if bool::from(stored.as_slice().ct_eq(mac.as_slice())) {
        tx.execute("DELETE FROM _otp WHERE id = ?1", [otp_id])?;
        return Ok(OtpCheck::Right(user));
    }
    tx.execute("UPDATE _otp SET tries = tries + 1 WHERE id = ?1", [otp_id])?;
    tx.execute("DELETE FROM _otp WHERE id = ?1 AND tries >= ?2", params![otp_id, OTP_TRIES])?;
    Ok(OtpCheck::Wrong(user))
}

/// True when `otp_id` and `code` have the form of an id and a code; another text matches no row.
fn well_formed(otp_id: &str, code: &str) -> bool {
    otp_id.len() == OTP_ID_LENGTH && code.len() == 6 && code.bytes().all(|byte| byte.is_ascii_digit())
}

impl Auth {
    /// R22 (spec 14.1, 17): a new `otpId` and its end, made before any read of the user, and a receiver that fires
    /// when the task after the answer ends. Class M counts the request by the client address and by the address first;
    /// past a limit no task runs and no mail goes (the answer stays the same). The task stores a code for a user who
    /// exists, is not disabled and has accepted the invite (a new code replaces the old row), and mails it; for an
    /// unknown address no row gets the id. The route checks that OTP is on.
    ///
    /// # Errors
    ///
    /// `storage` when the system gives no random bytes.
    pub fn otp_request(&self, email: &str, request: &Request<'_>) -> AuthResult<(OtpIssued, oneshot::Receiver<()>)> {
        let now = self.timer.now_ms();
        let otp_id = BASE64URL_NOPAD.encode(&random::bytes::<16>()?);
        let issued = OtpIssued { otp_id: otp_id.clone(), expires_at: now.saturating_add(i64::from(self.settings.otp_minutes) * 60_000) };
        let normal = names::email(email).ok();
        let allowed = self.mail_limit(request.ip, normal.as_deref()).is_ok();
        let Some(email) = normal.filter(|_| allowed) else {
            let (done, receiver) = oneshot::channel();
            let _ = done.send(());
            return Ok((issued, receiver));
        };
        let expires_at = issued.expires_at;
        let receiver = self.after_commit(MailKind::Otp, move |auth| {
            auth.otp_lookup_step();
            if let Err(error) = auth.otp_for_address(&email, &otp_id, expires_at) {
                tracing::warn!(code = error.code, "an OTP request failed");
            }
        });
        Ok((issued, receiver))
    }

    /// The lookup, the row and the mail of R22 for the normal form `email`.
    fn otp_for_address(&self, email: &str, otp_id: &str, expires_at: i64) -> AuthResult<()> {
        let code = new_code()?;
        let mac = code_mac(self, otp_id, &code);
        let (email, otp_id) = (email.to_string(), otp_id.to_string());
        let (_, found) = self
            .db
            .system_write(Vec::new(), move |tx| {
                let user: Option<(String, String)> = tx
                    .query_row(
                        "SELECT u.id, u.email FROM _credentials c JOIN users u ON u.id = c.user \
                         WHERE c.email = ?1 AND u.disabled = 0 AND u.email IS NOT NULL \
                         AND (c.password IS NOT NULL OR EXISTS (SELECT 1 FROM _oauth_identities WHERE user = u.id))",
                        [&email],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let Some((user, to)) = user else { return Ok(None) };
                // One live code for each user: a new request replaces the old row (spec 17).
                tx.execute("DELETE FROM _otp WHERE user = ?1", [&user])?;
                tx.execute(
                    "INSERT INTO _otp (id, user, code_mac, tries, expires_at) VALUES (?1, ?2, ?3, 0, ?4)",
                    params![otp_id, user, mac.as_slice(), expires_at],
                )?;
                Ok(Some(to))
            })
            .map_err(storage)?;
        if let Some(to) = found {
            let (subject, text) = text_for(MailKind::Otp, &self.settings.issuer_name, &code);
            self.deliver(Mail { to, kind: MailKind::Otp, subject, text, link: None });
        }
        Ok(())
    }

    /// The check of an OTP code on the writer: [`check_in`] with the keyed hash of the code. A text that has not the
    /// form of an id or a code is [`OtpCheck::Unknown`] with no read.
    pub(crate) fn otp_check(&self, otp_id: &str, code: &str, owner: Option<&str>) -> AuthResult<OtpCheck> {
        if otp_id.len() != OTP_ID_LENGTH {
            return Ok(OtpCheck::Unknown);
        }
        // A code that is not 6 digits matches no row, but it counts as a wrong code of a row that exists.
        let mac = code_mac(self, otp_id, if well_formed(otp_id, code) { code } else { "" });
        let (now, otp_id, owner) = (self.timer.now_ms(), otp_id.to_string(), owner.map(str::to_string));
        let (_, checked) =
            self.db.system_write(Vec::new(), move |tx| Ok(check_in(tx, &otp_id, &mac, owner.as_deref(), now)?)).map_err(storage)?;
        Ok(checked)
    }

    /// The account key of class A of `user`: the keyed hash of its sign-in name, as R2 and R8 count it.
    pub(crate) fn account_key(&self, user: &str) -> AuthResult<ThrottleKey> {
        let by_email = self.settings.sign_in_with == SignInWith::Email;
        let id = user.to_string();
        let name: Option<String> = self
            .db
            .auth_read(move |conn| {
                let sql = if by_email {
                    "SELECT email FROM _credentials WHERE user = ?1"
                } else {
                    "SELECT username FROM _credentials WHERE user = ?1"
                };
                conn.query_row(sql, [id], |row| row.get(0)).optional().map(Option::flatten)
            })
            .map_err(storage)?;
        let text = name.unwrap_or_else(|| user.to_string());
        Ok(ThrottleKey::Name(self.master().mac_key(MacLabel::Throttle).mac(&[b"name", text.as_bytes()])))
    }

    /// R23 (spec 17, 19.1): the sign-in with the code of R22. Class A counts a failure by the client address, and a
    /// wrong code of a known row also by the user's account name, with the event `sign_in.failed`. A right code deletes
    /// the row and sets `email_verified` in one write, then [`mfa::after_first_factor`](crate::mfa) gives a session or a
    /// pending step. An unknown, used or expired code and an unknown id give one answer.
    ///
    /// # Errors
    ///
    /// `not_found` (OTP is off), `insecure_transport`, `rate_limited`, `invalid_code`, `user_disabled`, `storage`.
    pub async fn otp_verify(&self, otp_id: &str, code: &str, request: &Request<'_>) -> AuthResult<SignedIn> {
        if !self.settings.otp_enabled {
            return Err(otp_off());
        }
        if request.browser && !self.cookie_allowed() {
            return Err(AuthError::new(
                "insecure_transport",
                403,
                "a browser signs in only over https or on a local host; this server's public URL is plain http",
            ));
        }
        let address_key = ThrottleKey::Address(limit_key(request.ip));
        self.throttle.check(LimitClass::A, &address_key)?;
        // The account counter of the row's user is checked before the match, as R2 checks it before the hash.
        let (id, now) = (otp_id.to_string(), self.timer.now_ms());
        let owner: Option<String> = self
            .blocking(move |auth| {
                auth.db
                    .auth_read(move |conn| {
                        conn.query_row("SELECT user FROM _otp WHERE id = ?1 AND expires_at > ?2", params![id, now], |row| row.get(0))
                            .optional()
                    })
                    .map_err(storage)
            })
            .await?;
        let name_key = match &owner {
            Some(user) => {
                let user = user.clone();
                let key = self.blocking(move |auth| auth.account_key(&user)).await?;
                self.throttle.check(LimitClass::A, &key)?;
                Some(key)
            }
            None => None,
        };
        let (id, guess) = (otp_id.to_string(), Zeroizing::new(code.to_string()));
        let checked = self.blocking(move |auth| auth.otp_check(&id, &guess, None)).await?;
        let user = match checked {
            OtpCheck::Right(user) => user,
            OtpCheck::Unknown => {
                self.throttle.fail(LimitClass::A, &address_key);
                return Err(invalid_code());
            }
            OtpCheck::Wrong(user) => {
                self.throttle.fail(LimitClass::A, &address_key);
                if let Some(key) = &name_key {
                    self.throttle.fail(LimitClass::A, key);
                }
                self.failed_first_factor(&user, "otp", json!({}), source_of(request)).await;
                return Err(invalid_code());
            }
        };
        self.blocking({
            let user = user.clone();
            move |auth| auth.otp_proved_address(&user)
        })
        .await?;
        if let Some(key) = &name_key {
            self.throttle.clear(LimitClass::A, key);
        }
        let (ip, user_agent, browser) = (request.ip, request.user_agent.to_string(), request.browser);
        self.blocking(move |auth| {
            let request = Request { ip, user_agent: &user_agent, browser };
            crate::mfa::after_first_factor(auth, &UserId::from(user), "otp", &request)
        })
        .await
    }

    /// `email_verified` of `user` becomes true after a right OTP code (spec 17): the code proved the address. A disabled
    /// user is refused in the write, and nothing changes.
    fn otp_proved_address(&self, user: &str) -> AuthResult<()> {
        let set: Row = [("email_verified".to_string(), DataValue::Bool(true))].into_iter().collect();
        let refusal = Refusal::default();
        let (kept, id) = (refusal.clone(), user.to_string());
        let first = move |tx: &Transaction<'_>| {
            let disabled: Option<bool> = tx.query_row("SELECT disabled FROM users WHERE id = ?1", [&id], |row| row.get(0)).optional()?;
            match disabled {
                None => Err(kept.refuse(invalid_code())),
                Some(true) => Err(kept.refuse(user_disabled())),
                Some(false) => Ok(()),
            }
        };
        self.db
            .system_write_checked(first, vec![Op::Update { collection: crate::ops::users()?, id: user.to_string().into(), set }], |_| {
                Ok::<(), WriteError>(())
            })
            .map_err(|error| {
                refusal.or(error, |error| if matches!(error, WriteError::NotFound { .. }) { invalid_code() } else { storage(error) })
            })?;
        Ok(())
    }
}
