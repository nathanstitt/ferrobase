//! Email OTP (spec 17, D21): a sign-in method in the place of the password, off by default (`auth.otp.enabled`). R22
//! answers with a new `otpId` before it reads the user (spec 14.1); a task after the answer stores the code of a user
//! who exists, is not disabled and has accepted the invite, and mails it. R23 takes the `otpId` and the code; a right
//! code deletes the row, sets `email_verified` and goes through [`mfa::after_first_factor`](crate::mfa), so a user with
//! TOTP gets a pending step. An OTP code is never a second factor. For a user with no password, an OTP code is also the
//! first factor of R8 (spec 19.3).
use std::fmt;

use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use ferrobase_data::{Op, Row, UserId, Value as DataValue, WriteError};
use rusqlite::{OptionalExtension as _, Transaction, params};
use serde::Serialize;
use serde_json::json;
use subtle::ConstantTimeEq as _;
use tokio::sync::oneshot;
use zeroize::Zeroizing;

use crate::{
    AuthError, AuthResult,
    events::Source,
    http::address::limit_key,
    mail::{MailDraft, MailKind, MailValues},
    manage::Refusal,
    names, random,
    secrets::MacLabel,
    service::{Auth, Request, SignedIn},
    sessions::{Failed, source_of, storage},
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
    /// A wrong code of a row; it counted, and the 5th deleted the row. The user of the row, or `None` for the row of an
    /// address that is not a user's (review 27, item 1).
    Wrong(Option<String>),
    /// The right code of this user; the row is deleted.
    Right(String),
    /// The right code of a user who is disabled now; the row stays, so the code is not used (review 27, item 5).
    Disabled,
}

impl fmt::Debug for OtpCheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unknown => "Unknown",
            Self::Wrong(_) => "Wrong(..)",
            Self::Right(_) => "Right(..)",
            Self::Disabled => "Disabled",
        })
    }
}

/// What R22 gives its task for the row: the id, the class A name of the address (its form for the sign-in mode, and
/// its keyed hash), and the end.
struct OtpRow<'a> {
    otp_id: &'a str,
    name_form: Option<&'a str>,
    name_key: [u8; 32],
    expires_at: i64,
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
/// write, so requests at once test at most [`OTP_TRIES`] codes of one row. A right code deletes the row, but a right
/// code of a user who is disabled now leaves it ([`OtpCheck::Disabled`], review 27, item 5). With `owner`, a row of
/// another user (or of no user) is [`OtpCheck::Unknown`] and does not count. The row of an address that is not a user's
/// holds a random hash that no code matches, and counts as any row.
pub(crate) fn check_in(tx: &Transaction<'_>, otp_id: &str, mac: &[u8; 32], owner: Option<&str>, now: i64) -> rusqlite::Result<OtpCheck> {
    let row: Option<(Option<String>, Vec<u8>)> = tx
        .query_row("SELECT user, code_mac FROM _otp WHERE id = ?1 AND expires_at > ?2", params![otp_id, now], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    let Some((user, stored)) = row else { return Ok(OtpCheck::Unknown) };
    if owner.is_some_and(|owner| user.as_deref() != Some(owner)) {
        return Ok(OtpCheck::Unknown);
    }
    if let Some(user) = &user
        && bool::from(stored.as_slice().ct_eq(mac.as_slice()))
    {
        let disabled: Option<bool> = tx.query_row("SELECT disabled FROM users WHERE id = ?1", [user], |row| row.get(0)).optional()?;
        return match disabled {
            Some(false) => {
                tx.execute("DELETE FROM _otp WHERE id = ?1", [otp_id])?;
                Ok(OtpCheck::Right(user.clone()))
            }
            Some(true) => Ok(OtpCheck::Disabled),
            None => Ok(OtpCheck::Unknown),
        };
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
    /// when the task after the answer ends. Class M counts the request by the client address and by the address first.
    /// The task stores a row for each request (review 27, item 1): for a user who exists, is not disabled and has
    /// accepted the invite, inside the limits, a code (a new code replaces the old row) that it mails; else a row with
    /// no user, a random hash that no code matches, and no mail. Each row holds the class A name of the address, so R23
    /// does the same work for each address. The task runs outside the mail queue, and only a mail of a code enters it
    /// (the ruling after Task 28; review 28, item 1). The route checks that OTP is on.
    ///
    /// # Errors
    ///
    /// `storage` when the system gives no random bytes.
    pub fn otp_request(&self, email: &str, request: &Request<'_>) -> AuthResult<(OtpIssued, oneshot::Receiver<()>)> {
        let now = self.timer.now_ms();
        let otp_id = BASE64URL_NOPAD.encode(&random::bytes::<16>()?);
        let issued = OtpIssued { otp_id: otp_id.clone(), expires_at: now.saturating_add(i64::from(self.settings.otp_minutes) * 60_000) };
        let normal = names::email(email).ok();
        let allowed = self.mail_limit(request.ip, normal.as_deref(), crate::mail::MailKind::Otp).is_ok();
        if allowed && normal.is_none() {
            self.drop_mail(None, crate::mail::MailKind::Otp, crate::mail::DropReason::UnknownTarget);
        }
        let mail_to = normal.filter(|_| allowed);
        let crate::sessions::SignInName { form, name_hash: name_key, .. } = self.sign_in_name(email);
        let expires_at = issued.expires_at;
        let note_to = mail_to.clone();
        let receiver = self.after_answer(request.ip, note_to.as_deref(), move |auth| {
            auth.otp_lookup_step();
            let row = OtpRow { otp_id: &otp_id, name_form: form.as_deref(), name_key, expires_at };
            if let Err(error) = auth.otp_for_address(mail_to.as_deref(), &row) {
                tracing::warn!(code = error.code, "an OTP request failed");
                // A request with no address that a mail may go to has its note already: class M or no valid address.
                if let Some(to) = mail_to {
                    auth.drop_mail(Some(to), crate::mail::MailKind::Otp, crate::mail::DropReason::Failed);
                }
            }
        });
        Ok((issued, receiver))
    }

    /// The lookup, the row and the mail of R22. `mail_to` is the normal form of the address when a mail may go.
    fn otp_for_address(&self, mail_to: Option<&str>, row: &OtpRow<'_>) -> AuthResult<()> {
        let code = new_code()?;
        let mac = code_mac(self, row.otp_id, &code);
        let no_code = random::bytes::<32>()?;
        let by_email = self.settings.sign_in_with == SignInWith::Email;
        let target = mail_to.map(str::to_string);
        let (mail_to, otp_id, form) = (target.clone(), row.otp_id.to_string(), row.name_form.map(str::to_string));
        let (name_key, expires_at) = (row.name_key, row.expires_at);
        let (_, found) = self
            .db
            .system_write(Vec::new(), move |tx| {
                // Known as R2 reads it: a credentials row with the name, whatever the state of the user.
                let known: bool = match &form {
                    Some(form) => {
                        let sql = if by_email {
                            "SELECT EXISTS (SELECT 1 FROM _credentials WHERE email = ?1)"
                        } else {
                            "SELECT EXISTS (SELECT 1 FROM _credentials WHERE username = ?1)"
                        };
                        tx.query_row(sql, [form], |row| row.get(0))?
                    }
                    None => false,
                };
                let user: Option<(String, String, String)> = match &mail_to {
                    Some(email) => tx
                        .query_row(
                            "SELECT u.id, u.email, u.name FROM _credentials c JOIN users u ON u.id = c.user \
                             WHERE c.email = ?1 AND u.disabled = 0 AND u.email IS NOT NULL \
                             AND (c.password IS NOT NULL OR c.lost_method_at IS NOT NULL \
                             OR EXISTS (SELECT 1 FROM _oauth_identities WHERE user = u.id))",
                            [email],
                            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                        )
                        .optional()?,
                    None => None,
                };
                let Some((user, to, name)) = user else {
                    tx.execute(
                        "INSERT INTO _otp (id, user, code_mac, tries, name_key, known, expires_at) VALUES (?1, NULL, ?2, 0, ?3, ?4, ?5)",
                        params![otp_id, no_code.as_slice(), name_key.as_slice(), known, expires_at],
                    )?;
                    return Ok(None);
                };
                // One live code for each user: a new request replaces the old row (spec 17).
                tx.execute("DELETE FROM _otp WHERE user = ?1", [&user])?;
                tx.execute(
                    "INSERT INTO _otp (id, user, code_mac, tries, name_key, known, expires_at) VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6)",
                    params![otp_id, user, mac.as_slice(), name_key.as_slice(), known, expires_at],
                )?;
                Ok(Some((to, name)))
            })
            .map_err(storage)?;
        // Only a real send takes a place in the mail queue (the ruling after Task 28).
        let Some((to, name)) = found else {
            // An address that class M allowed and no user can take: noted after the answer, so the note cannot change it
            // (plan test-e2e, Task 5c).
            if let Some(target) = target {
                self.drop_mail(Some(target), crate::mail::MailKind::Otp, crate::mail::DropReason::UnknownTarget);
            }
            return Ok(());
        };
        let values = MailValues {
            code: Some(code),
            minutes: Some(i64::from(self.settings.otp_minutes)),
            user_name: Some(name),
            ..MailValues::default()
        };
        self.send_mail(MailDraft { kind: MailKind::Otp, to, values, link: None });
        Ok(())
    }

    /// The keyed hash of `code` for the row `otp_id`, or `None` for a text that has not the form of an id. A code that
    /// is not 6 digits matches no row, but it counts as a wrong code of a row that exists.
    pub(crate) fn otp_mac(&self, otp_id: &str, code: &str) -> Option<[u8; 32]> {
        (otp_id.len() == OTP_ID_LENGTH).then(|| code_mac(self, otp_id, if well_formed(otp_id, code) { code } else { "" }))
    }

    /// The write of R23: [`check_in`], and for a wrong code the event `sign_in.failed` in the same transaction
    /// (review 27, item 1): of the user of the row, or for the row of an address of no user, of the hash `log_name` of
    /// its class A name (the ruling after Task 28: the same write for each address).
    fn otp_check_for_sign_in(&self, otp_id: &str, code: &str, log_name: Option<String>, source: Source) -> AuthResult<OtpCheck> {
        let Some(mac) = self.otp_mac(otp_id, code) else { return Ok(OtpCheck::Unknown) };
        let (now, otp_id, bound) = (self.timer.now_ms(), otp_id.to_string(), self.failure_bound());
        let (_, checked) = self
            .db
            .system_write(Vec::new(), move |tx| {
                let checked = check_in(tx, &otp_id, &mac, None, now)?;
                let failed = match (&checked, &log_name) {
                    (OtpCheck::Wrong(Some(user)), _) => Some(Failed::User(user)),
                    (OtpCheck::Wrong(None), Some(name)) => Some(Failed::UnknownName(name)),
                    _ => None,
                };
                if let Some(failed) = failed {
                    bound.record_in(tx, failed, "otp", json!({}), &source, now)?;
                }
                Ok(checked)
            })
            .map_err(storage)?;
        Ok(checked)
    }

    /// R23 (spec 17, 19.1): the sign-in with the code of R22. Class A counts a failure by the client address, and a
    /// wrong code of a row also by the class A name of the row's address, in the map of known or of unknown names as R2
    /// counts it (review 27, item 1). A wrong code of a user's row is the event `sign_in.failed`. The work is the same
    /// for each address: one read of the row, then one write that checks and counts. A right code deletes the row
    /// (unless the user is disabled now: then the row stays), sets `email_verified`, and then
    /// [`mfa::after_first_factor`](crate::mfa) gives a session or a pending step. An unknown, used or expired code and
    /// an unknown id give one answer.
    ///
    /// # Errors
    ///
    /// `not_found` (OTP is off), `insecure_transport`, `rate_limited`, `invalid_code`, `user_disabled`, `storage`.
    pub async fn otp_verify(&self, otp_id: &str, code: &str, request: &Request<'_>) -> AuthResult<SignedIn> {
        if !self.settings.otp_enabled {
            return Err(otp_off());
        }
        self.secure_transport(request)?;
        let address_key = ThrottleKey::Address(limit_key(request.ip));
        self.throttle.check(LimitClass::A, &address_key)?;
        // The name counter of the row is checked before the match, as R2 checks it before the hash.
        let (id, now) = (otp_id.to_string(), self.timer.now_ms());
        self.otp_step("row_read");
        let name: Option<(Vec<u8>, bool)> = self
            .blocking(move |auth| {
                auth.db
                    .auth_read(move |conn| {
                        conn.query_row("SELECT name_key, known FROM _otp WHERE id = ?1 AND expires_at > ?2", params![id, now], |row| {
                            Ok((row.get(0)?, row.get(1)?))
                        })
                        .optional()
                    })
                    .map_err(storage)
            })
            .await?;
        let hashed = name.and_then(|(hash, known)| Some((<[u8; 32]>::try_from(hash.as_slice()).ok()?, known)));
        // The event of an address of no user holds a hash of the name with the log label: a log never holds a key of
        // the throttle maps (review 10, item 8).
        let log_name = hashed
            .map(|(hash, _)| HEXLOWER.encode(&self.master().mac_key(MacLabel::LogName).mac(&[b"otp-name".as_slice(), hash.as_slice()])));
        let name_key = hashed.map(|(hash, known)| if known { ThrottleKey::Name(hash) } else { ThrottleKey::UnknownName(hash) });
        if let Some(key) = &name_key {
            self.throttle.check(LimitClass::A, key)?;
        }
        let (id, guess, source) = (otp_id.to_string(), Zeroizing::new(code.to_string()), source_of(request));
        self.otp_step("check_write");
        let checked = self.blocking(move |auth| auth.otp_check_for_sign_in(&id, &guess, log_name, source)).await?;
        let user = match checked {
            OtpCheck::Right(user) => user,
            OtpCheck::Disabled => return Err(user_disabled()),
            OtpCheck::Unknown => {
                self.throttle.fail(LimitClass::A, &address_key);
                return Err(invalid_code());
            }
            OtpCheck::Wrong(_) => {
                self.throttle.fail(LimitClass::A, &address_key);
                if let Some(key) = &name_key {
                    self.throttle.fail(LimitClass::A, key);
                }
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
                refusal.or(error, |error| {
                    if matches!(error, WriteError::NotFound { .. }) { invalid_code() } else { crate::ops::storage_or_seat(error) }
                })
            })?;
        Ok(())
    }
}
