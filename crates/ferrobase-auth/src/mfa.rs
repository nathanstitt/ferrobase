//! The step after a first factor and the MFA policy (spec 18, 19; decision P12). This module is the only place that
//! builds the grants of a sign-in by a factor: the first factor when no second factor is necessary, and the second
//! factor of a pending step. After a correct first factor, a user with a complete TOTP enrolment gets a pending step
//! `mfa_verify`, else a user gets a pending step `mfa_enrol` while the org setting `requireMfa` is on, else a session;
//! the decision and its write are one transaction. A pending step is a row of `_pending`, not a session: only R24 to R26
//! take its token, each for its purpose, and 5 wrong codes end it.
use std::fmt;

use data_encoding::BASE32_NOPAD;
use ferrobase_data::{UserId, WriteError};
use ferrobase_sync::auth::SessionKind;
use rusqlite::{OptionalExtension as _, Transaction, params};
use serde::Serialize;
use serde_json::{Value, json};
use subtle::ConstantTimeEq as _;
use zeroize::Zeroizing;

use crate::{
    AuthError, AuthResult,
    events::{EventFields, Source, record_in},
    mail::MailKind,
    random, recovery,
    secrets::{WrapLabel, row_parts},
    service::{Auth, Caller, PendingAnswer, PendingPurpose, Request, SessionAnswer, SignedIn},
    sessions::{Grant, NewSession, Started, source_of, storage, user_row},
    throttle::limited,
    totp,
};

/// The prefix of a pending token (spec 7).
pub const PENDING_PREFIX: &str = "fb_mfa_";

/// The length of a pending token: the prefix and 32 random bytes in base64url.
pub const PENDING_TOKEN_BYTES: usize = PENDING_PREFIX.len() + 43;

/// The wrong codes that end a pending step (spec 14.2, class P).
pub const PENDING_TRIES: i64 = 5;

/// The table of the pending steps: also the table name in the associated data of a sealed enrolment secret.
const PENDING_TABLE: &str = "_pending";

/// A second factor (spec 18): a TOTP code, or a recovery code.
#[derive(Clone, Copy)]
pub enum SecondFactor<'a> {
    /// Six digits of TOTP.
    Totp(&'a str),
    /// A recovery code, `N-XXXXX-XXXXX` or another form of it.
    Recovery(&'a str),
}

impl fmt::Debug for SecondFactor<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Totp(_) => "Totp(..)",
            Self::Recovery(_) => "Recovery(..)",
        })
    }
}

/// Who enrols (R25, R26): the token of a pending step `mfa_enrol`, or the caller of a session.
#[derive(Clone, Copy)]
pub enum EnrolWho<'a> {
    /// A pending step.
    Pending(&'a str),
    /// A session.
    Caller(&'a Caller),
}

/// The answer of R25: the new secret in base32, and its `otpauth://` URL. It is shown one time.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrolStart {
    /// The secret, base32 with no padding.
    pub secret: String,
    /// The `otpauth://totp/…` URL of spec 18.
    pub otpauth_url: String,
}

impl fmt::Debug for EnrolStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnrolStart").finish_non_exhaustive()
    }
}

/// The answer of R26.
pub enum EnrolDone {
    /// With a pending step: the session, and the 10 recovery codes.
    Session {
        /// The session.
        session: Box<SessionAnswer>,
        /// The recovery codes, shown one time.
        recovery_codes: Vec<String>,
    },
    /// With a session: the 10 recovery codes.
    Codes(Vec<String>),
}

impl fmt::Debug for EnrolDone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Session { .. } => "EnrolDone::Session(..)",
            Self::Codes(_) => "EnrolDone::Codes(..)",
        })
    }
}

fn pending_expired() -> AuthError {
    AuthError::new("pending_expired", 401, "the pending step is unknown, expired or used up; sign in again")
}

fn invalid_code() -> AuthError {
    AuthError::new("invalid_code", 401, "the code is wrong, used or expired")
}

fn already_enrolled() -> AuthError {
    AuthError::new("already_enrolled", 409, "the user has a complete TOTP enrolment")
}

fn reauth_second_factor() -> AuthError {
    AuthError::new("reauth_required", 403, "the route needs a proof of the second factor in the last minutes; call /reauth")
}

fn sealing(error: AuthError) -> WriteError {
    WriteError::Storage(error.message)
}

/// The text of `purpose` in `_pending.purpose`.
fn purpose_text(purpose: PendingPurpose) -> &'static str {
    match purpose {
        PendingPurpose::MfaVerify => "mfa_verify",
        PendingPurpose::MfaEnrol => "mfa_enrol",
    }
}

/// The hash of a pending token. A text that is not of the form of a pending token is an unknown step.
fn pending_hash(token: &str) -> AuthResult<[u8; 32]> {
    if !token.starts_with(PENDING_PREFIX) || token.len() > PENDING_TOKEN_BYTES {
        return Err(pending_expired());
    }
    Ok(random::sha256(token))
}

/// The associated data of the sealed secret of an enrolment step: its hash, its user and its purpose (review 24, item 4).
fn pending_row(hash: &[u8], user: &str) -> Vec<u8> {
    row_parts(&[hash, user.as_bytes(), purpose_text(PendingPurpose::MfaEnrol).as_bytes()])
}

/// A row of `_pending` that did not expire.
struct PendingRow {
    user: String,
    method: String,
    secret: Option<Vec<u8>>,
}

/// The pending step of `hash` at `now`, when it exists, did not expire, and has the purpose `purpose`.
fn pending_in(conn: &rusqlite::Connection, hash: &[u8], now: i64, purpose: PendingPurpose) -> rusqlite::Result<Option<PendingRow>> {
    conn.query_row(
        "SELECT user, method, secret FROM _pending WHERE hash = ?1 AND expires_at > ?2 AND purpose = ?3",
        params![hash, now, purpose_text(purpose)],
        |row| Ok(PendingRow { user: row.get(0)?, method: row.get(1)?, secret: row.get(2)? }),
    )
    .optional()
}

/// One wrong code of the pending step `hash`: the count goes up, and the 5th ends the step (class P).
fn wrong_code_in(tx: &Transaction<'_>, hash: &[u8]) -> rusqlite::Result<()> {
    tx.execute("UPDATE _pending SET tries = tries + 1 WHERE hash = ?1", [hash])?;
    tx.execute("DELETE FROM _pending WHERE hash = ?1 AND tries >= ?2", params![hash, PENDING_TRIES])?;
    Ok(())
}

/// True when `user` has a complete TOTP enrolment.
pub(crate) fn enrolled_in(conn: &rusqlite::Connection, user: &str) -> rusqlite::Result<bool> {
    conn.query_row("SELECT EXISTS (SELECT 1 FROM _totp WHERE user = ?1 AND confirmed_at IS NOT NULL)", [user], |row| row.get(0))
}

/// The pending step that a correct first factor of `user` needs (spec 19.1): `mfa_verify` with a complete enrolment,
/// else `mfa_enrol` while `requireMfa` is on, else none.
fn purpose_in(tx: &rusqlite::Connection, user: &str) -> rusqlite::Result<Option<PendingPurpose>> {
    if enrolled_in(tx, user)? {
        return Ok(Some(PendingPurpose::MfaVerify));
    }
    Ok(require_mfa_in(tx)?.then_some(PendingPurpose::MfaEnrol))
}

/// The org setting `requireMfa` (spec 19.2), read in the caller's transaction.
pub(crate) fn require_mfa_in(tx: &rusqlite::Connection) -> rusqlite::Result<bool> {
    let value: Option<String> = tx.query_row("SELECT value FROM _settings WHERE key = 'requireMfa'", [], |row| row.get(0)).optional()?;
    Ok(value.as_deref() == Some("true"))
}

/// True when the last proof of the session `caller` had the second factor (review 24, item 2): its `mfa_at` is set and
/// not older than its `proved_at`. A sign-in through R24 or R26 sets both; a step-up with the password only (R8) sets
/// `proved_at` alone.
fn second_factor_proof_in(tx: &rusqlite::Connection, caller: &Caller) -> rusqlite::Result<bool> {
    let found: Option<(Option<i64>, i64)> = tx
        .query_row(
            "SELECT mfa_at, proved_at FROM _sessions WHERE id = ?1 AND user = ?2 AND ended_at IS NULL",
            params![caller.session, caller.user.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(found.is_some_and(|(mfa_at, proved_at)| mfa_at.is_some_and(|mfa_at| mfa_at >= proved_at)))
}

/// The refusal of R28 for `caller`, if any: no complete enrolment, or no proof of the second factor.
fn new_codes_refusal(conn: &rusqlite::Connection, caller: &Caller) -> rusqlite::Result<Option<AuthError>> {
    if !enrolled_in(conn, caller.user.as_str())? {
        return Ok(Some(AuthError::new("not_found", 404, "the user has no TOTP enrolment")));
    }
    Ok((!second_factor_proof_in(conn, caller)?).then(reauth_second_factor))
}

/// What [`after_first_factor`] decided in its transaction.
enum Decided {
    Session(Started),
    Pending(PendingPurpose, i64),
}

/// The result of a correct first factor of `user` with `method` (spec 19.1; decision P12): a pending step when the
/// user has a complete TOTP enrolment (`mfa_verify`) or `requireMfa` is on (`mfa_enrol`), else a session. The decision
/// and its row are one transaction, so an enrolment that completes at the same time cannot be skipped. Each sign-in
/// path calls it; none skips it.
///
/// # Errors
///
/// `invalid_credentials` when the user is gone, `user_disabled`, `storage`.
pub(crate) fn after_first_factor(auth: &Auth, user: &UserId, method: &str, request: &Request<'_>) -> AuthResult<SignedIn> {
    let new = NewSession { user, kind: SessionKind::User, method, mfa: false, request, actor: None, package: None };
    let prepared = auth.prepare_session(Grant::FirstFactorDone, new)?;
    let token = random::token(PENDING_PREFIX)?;
    let hash = random::sha256(&token);
    let now = auth.timer.now_ms();
    let until = |minutes: u32| now.saturating_add(i64::from(minutes) * 60_000);
    let (verify_until, enrol_until) = (until(auth.settings.mfa_verify_minutes), until(auth.settings.mfa_enrol_minutes));
    let method = method.to_string();
    let (_, (decided, prepared)) = auth
        .db
        .system_write(Vec::new(), move |tx| {
            let Some(purpose) = purpose_in(tx, prepared.user())? else {
                let started = prepared.insert(tx)?;
                return Ok((Decided::Session(started), prepared));
            };
            match user_row(tx, prepared.user())? {
                None => return Ok((Decided::Session(Started::Gone), prepared)),
                Some((_, true)) => return Ok((Decided::Session(Started::Disabled), prepared)),
                Some(_) => {}
            }
            let expires_at = if purpose == PendingPurpose::MfaVerify { verify_until } else { enrol_until };
            tx.execute(
                "INSERT INTO _pending (hash, user, purpose, method, tries, secret, created_at, expires_at) \
                 VALUES (?1, ?2, ?3, ?4, 0, NULL, ?5, ?6)",
                params![hash.as_slice(), prepared.user(), purpose_text(purpose), method, now, expires_at],
            )?;
            Ok((Decided::Pending(purpose, expires_at), prepared))
        })
        .map_err(storage)?;
    match decided {
        Decided::Session(started) => prepared.finish(started).map(|answer| SignedIn::Session(Box::new(answer))),
        Decided::Pending(purpose, expires_at) => Ok(SignedIn::Pending(PendingAnswer { token: token.to_string(), purpose, expires_at })),
    }
}

/// What a check of a second factor found in its transaction.
enum Checked {
    /// The step is gone, expired, of another purpose, of another user, or its secret changed.
    Expired,
    /// The user is disabled; nothing changed.
    Disabled,
    /// A wrong code; it counted.
    Wrong,
    /// The wrong second-factor codes of the user are at the limit; the wait in milliseconds. Nothing changed.
    Locked(i64),
    /// The session started; with a recovery code, true.
    Done(Started, bool),
}

/// A recovery code that [`recovery::check`] found right: its index and its hash, to mark in the transaction.
type RecoveryRow = Option<(i64, String)>;

/// A second factor that is ready for [`check_second_factor`]: a TOTP code, or the row that a recovery code selects
/// (its hash ran before the transaction, through the hash queue).
pub(crate) enum Proved {
    /// The six digits of a TOTP code.
    Totp(Zeroizing<String>),
    /// The row of a recovery code that is right, or `None` for a recovery code that is wrong.
    Recovery(RecoveryRow),
}

impl Proved {
    /// The proof of `factor` of `user`: a recovery code runs its one hash here.
    pub(crate) async fn of(auth: &Auth, user: &UserId, factor: SecondFactor<'_>) -> AuthResult<Proved> {
        Ok(match factor {
            SecondFactor::Totp(code) => Proved::Totp(Zeroizing::new(code.to_string())),
            SecondFactor::Recovery(code) => Proved::Recovery(recovery::check(auth, user, code).await?),
        })
    }

    /// The method of the proof, for the event `sign_in.failed`.
    pub(crate) fn method(&self) -> &'static str {
        match self {
            Proved::Totp(_) => "totp",
            Proved::Recovery(_) => "recovery_code",
        }
    }

    /// True for a recovery code.
    pub(crate) fn is_recovery(&self) -> bool {
        matches!(self, Proved::Recovery(_))
    }
}

/// What [`check_second_factor`] found.
pub(crate) enum SecondFactorCheck {
    /// The factor is right: the TOTP step or the recovery code is marked used, and the count of wrong codes cleared.
    Right,
    /// The factor is wrong; it counted.
    Wrong,
    /// The wrong codes of the user are at the limit: the wait in milliseconds. A TOTP code was not checked.
    Locked(i64),
    /// The wrong codes of the user are at the limit, and the factor is a wrong recovery code: the wait in milliseconds.
    /// The caller counts it in the step or in class A, so the lock bounds the recovery-code guesses too (review 27,
    /// item 3).
    LockedWrong(i64),
}

/// The limit of the wrong second-factor codes of one user (review 25, item 1): the account limit of class A and its
/// window, in milliseconds.
#[derive(Clone, Copy)]
pub(crate) struct SecondFactorLimit {
    count: i64,
    window_ms: i64,
}

impl SecondFactorLimit {
    /// The wait in milliseconds while the wrong second-factor codes of `user` are at this limit, or `None`
    /// ([`totp::second_factor_wait`]).
    pub(crate) fn wait_in(self, conn: &rusqlite::Connection, user: &str, now: i64) -> AuthResult<Option<i64>> {
        totp::second_factor_wait(conn, user, now, self.count, self.window_ms)
    }
}

impl Auth {
    /// R46 and `user.reset_mfa` (spec 19.4): [`ops::user_reset_mfa`](crate::ops::user_reset_mfa) for `actor` on the
    /// user `user` (an id or an email). A route checks step-up first. Returns the count of the sessions that ended.
    ///
    /// # Errors
    ///
    /// `not_found`, `forbidden`, `storage`.
    pub fn mfa_reset(&self, actor: &crate::service::Actor, user: &str) -> AuthResult<usize> {
        crate::ops::user_reset_mfa(self, actor, user)
    }

    /// The limit of the wrong second-factor codes of one user, from the class A settings.
    pub(crate) fn second_factor_limit(&self) -> SecondFactorLimit {
        SecondFactorLimit {
            count: i64::from(self.settings.throttle_account_failures),
            window_ms: i64::from(self.settings.throttle_window_minutes) * 60_000,
        }
    }
}

/// Checks the second factor of `user` in `tx`, on the writer (R24 and R8). First the count of the user's wrong codes:
/// at the limit, nothing is checked and the answer is `Locked` (review 25, item 1), but for a right recovery code
/// (review 26, item 3). Then a TOTP code is checked and its
/// step marked ([`totp::verify_and_mark`]), or the row of a recovery code is marked ([`recovery::mark_in`]). A wrong
/// factor counts; a right one clears the count. `key` is the TOTP sub-key, read on the writer (plan Correction 22).
pub(crate) fn check_second_factor(
    tx: &Transaction<'_>,
    key: &crate::secrets::WrapKey,
    user: &UserId,
    proved: &Proved,
    now: i64,
    limit: SecondFactorLimit,
) -> Result<SecondFactorCheck, WriteError> {
    // A right recovery code is still checked while the user is locked (review 26, item 3): its Argon2 hash bounds the
    // guesses (50 bits), and it is the owner's way out. A TOTP code and a wrong recovery code stay locked; a wrong
    // recovery code still counts at the caller (review 27, item 3).
    if let Some(wait) = limit.wait_in(tx, user.as_str(), now).map_err(sealing)? {
        match proved {
            Proved::Recovery(Some(_)) => {}
            Proved::Recovery(None) => return Ok(SecondFactorCheck::LockedWrong(wait)),
            Proved::Totp(_) => return Ok(SecondFactorCheck::Locked(wait)),
        }
    }
    let right = match proved {
        Proved::Totp(code) => totp::verify_and_mark(tx, key, user, code, now).map_err(sealing)?,
        Proved::Recovery(Some((index, stored))) => recovery::mark_in(tx, user.as_str(), *index, stored, now)?,
        Proved::Recovery(None) => false,
    };
    if right {
        totp::clear_wrong_second_factor(tx, user.as_str()).map_err(sealing)?;
        Ok(SecondFactorCheck::Right)
    } else {
        totp::count_wrong_second_factor(tx, user.as_str(), now, limit.window_ms).map_err(sealing)?;
        Ok(SecondFactorCheck::Wrong)
    }
}

impl Auth {
    /// R24 (spec 19.1): the second factor of a pending step `mfa_verify`. A right TOTP code (its step is marked) or a
    /// recovery code (its row is marked, with the event `mfa.recovery_used` and a notice mail) ends the step and starts
    /// the session with `mfa_at`, in one transaction. A wrong code counts, and the 5th ends the step (class P); each is
    /// the event `sign_in.failed`. A wrong code, a recovery code whose index has no row and a used one give one answer.
    ///
    /// # Errors
    ///
    /// `pending_expired`, `invalid_code`, `user_disabled`, `busy`, `storage`.
    pub async fn mfa_verify(&self, pending: &str, proof: SecondFactor<'_>, request: &Request<'_>) -> AuthResult<SessionAnswer> {
        let hash = pending_hash(pending)?;
        let now = self.timer.now_ms();
        let row = self
            .blocking(move |auth| auth.db.auth_read(move |conn| pending_in(conn, &hash, now, PendingPurpose::MfaVerify)).map_err(storage))
            .await?
            .ok_or_else(pending_expired)?;
        let user = UserId::from(row.user.clone());
        let proved = Proved::of(self, &user, proof).await?;
        let method = proved.method();
        let new = NewSession { user: &user, kind: SessionKind::User, method: &row.method, mfa: true, request, actor: None, package: None };
        let prepared = self.prepare_session(Grant::SecondFactorDone, new)?;
        let source = source_of(request);
        let limit = self.second_factor_limit();
        let (checked, prepared) = self
            .blocking(move |auth| {
                let now = auth.timer.now_ms();
                // The master key is read on the writer, where a rotation swaps it (plan Correction 22).
                let service = auth.arc()?;
                auth.db
                    .system_write(Vec::new(), move |tx| {
                        let user = UserId::from(prepared.user().to_string());
                        if pending_in(tx, &hash, now, PendingPurpose::MfaVerify)?.is_none_or(|again| again.user != user.as_str()) {
                            return Ok((Checked::Expired, prepared));
                        }
                        match user_row(tx, user.as_str())? {
                            None => return Ok((Checked::Expired, prepared)),
                            Some((_, true)) => return Ok((Checked::Disabled, prepared)),
                            Some(_) => {}
                        }
                        let master = service.master();
                        match check_second_factor(tx, master.wrap_key(WrapLabel::Totp), &user, &proved, now, limit)? {
                            SecondFactorCheck::Right => {}
                            SecondFactorCheck::Locked(wait) => return Ok((Checked::Locked(wait), prepared)),
                            SecondFactorCheck::LockedWrong(wait) => {
                                wrong_code_in(tx, &hash)?;
                                return Ok((Checked::Locked(wait), prepared));
                            }
                            SecondFactorCheck::Wrong => {
                                wrong_code_in(tx, &hash)?;
                                return Ok((Checked::Wrong, prepared));
                            }
                        }
                        tx.execute("DELETE FROM _pending WHERE hash = ?1", [hash.as_slice()])?;
                        let started = prepared.insert(tx)?;
                        let recovered = proved.is_recovery();
                        if recovered {
                            let left = recovery::left_in(tx, user.as_str())?;
                            let fields = EventFields {
                                at: now,
                                user: Some(user.as_str()),
                                actor: None,
                                session: Some(prepared.id()),
                                api_token: None,
                                source: &source,
                                detail: json!({"codesLeft": left}),
                            };
                            record_in(tx, "mfa.recovery_used", fields)?;
                        }
                        Ok((Checked::Done(started, recovered), prepared))
                    })
                    .map(|(_, done)| done)
                    .map_err(storage)
            })
            .await?;
        match checked {
            Checked::Expired => Err(pending_expired()),
            Checked::Disabled => prepared.finish(Started::Disabled),
            Checked::Locked(wait) => Err(limited(wait)),
            Checked::Wrong => {
                self.failed_first_factor(&row.user, method, json!({"purpose": "mfa"}), source_of(request)).await;
                Err(invalid_code())
            }
            Checked::Done(started, recovered) => {
                let answer = prepared.finish(started)?;
                if recovered && let Some(email) = &answer.user.email {
                    self.send_mail(self.notice_mail(MailKind::RecoveryUsed, email, Some(&answer.user.name)));
                }
                Ok(answer)
            }
        }
    }

    /// R25 (spec 18): a new secret for an enrolment. With a pending step `mfa_enrol`, it is kept sealed in the step's
    /// row, bound to its hash, user and purpose; with a session (the route checks step-up), in a `_totp` row with
    /// `confirmed_at` null, and the count of wrong codes of R26 starts again. A user with a complete enrolment gets
    /// `already_enrolled`.
    ///
    /// # Errors
    ///
    /// `pending_expired`, `already_enrolled`, `storage`.
    pub fn mfa_enrol_start(&self, who: EnrolWho<'_>) -> AuthResult<EnrolStart> {
        let secret = totp::new_secret()?;
        let now = self.timer.now_ms();
        let auth = self.arc()?;
        let kept = secret.clone();
        let user = match who {
            EnrolWho::Pending(token) => {
                let hash = pending_hash(token)?;
                let (_, found) = self
                    .db
                    .system_write(Vec::new(), move |tx| {
                        let Some(row) = pending_in(tx, &hash, now, PendingPurpose::MfaEnrol)? else { return Ok(Err(pending_expired())) };
                        if enrolled_in(tx, &row.user)? {
                            return Ok(Err(already_enrolled()));
                        }
                        let master = auth.master();
                        let sealed = master
                            .wrap_key(WrapLabel::Totp)
                            .seal(PENDING_TABLE, &pending_row(&hash, &row.user), kept.as_slice())
                            .map_err(sealing)?;
                        tx.execute("UPDATE _pending SET secret = ?1 WHERE hash = ?2", params![sealed, hash.as_slice()])?;
                        Ok(Ok(row.user))
                    })
                    .map_err(storage)?;
                found?
            }
            EnrolWho::Caller(caller) => {
                let user = caller.user.clone();
                let expires_at = now.saturating_add(i64::from(self.settings.mfa_enrol_minutes) * 60_000);
                let (_, stored) = self
                    .db
                    .system_write(Vec::new(), move |tx| {
                        let master = auth.master();
                        Ok(totp::start_enrolment(tx, master.wrap_key(WrapLabel::Totp), &user, kept.as_slice(), expires_at))
                    })
                    .map_err(storage)?;
                stored?;
                caller.user.to_string()
            }
        };
        let view = self.user_view(&user)?;
        let account = view.email.or(view.username).unwrap_or(user);
        Ok(EnrolStart {
            secret: BASE32_NOPAD.encode(secret.as_slice()),
            otpauth_url: totp::otpauth_url(&self.settings.issuer_name, &account, secret.as_slice()),
        })
    }

    /// R26 (spec 18): one right code completes the enrolment, with the code's step as `last_step`, and gives 10
    /// recovery codes, with the event `mfa.enabled`. With a pending step `mfa_enrol`, the step ends and the session
    /// starts with `mfa_at`. With a session, its `mfa_at` is set and its sockets close with 4004 (spec 29a). A wrong
    /// code counts, and the 5th ends the step (class P; review 24, item 3).
    ///
    /// # Errors
    ///
    /// `pending_expired`, `invalid_code`, `already_enrolled`, `user_disabled`, `busy`, `storage`.
    pub async fn mfa_enrol_confirm(&self, who: EnrolWho<'_>, code: &str, request: &Request<'_>) -> AuthResult<EnrolDone> {
        match who {
            EnrolWho::Pending(token) => self.enrol_confirm_pending(token, code, request).await,
            EnrolWho::Caller(caller) => self.enrol_confirm_session(caller, code).await.map(EnrolDone::Codes),
        }
    }

    /// R26 with a pending step.
    async fn enrol_confirm_pending(&self, token: &str, code: &str, request: &Request<'_>) -> AuthResult<EnrolDone> {
        let hash = pending_hash(token)?;
        let now = self.timer.now_ms();
        let row = self
            .blocking(move |auth| auth.db.auth_read(move |conn| pending_in(conn, &hash, now, PendingPurpose::MfaEnrol)).map_err(storage))
            .await?
            .ok_or_else(pending_expired)?;
        // The step is read again, the code matched and a wrong code counted in one write on the writer, as R26 with a
        // bearer does (the ruling after Task 26): requests at once see each count before they match, so they test at
        // most `PENDING_TRIES` codes of one step. A wrong code (or no secret: R25 did not run) counts before the 10
        // hashes of the codes run.
        let guess = Zeroizing::new(code.to_string());
        let matched = self
            .blocking(move |auth| {
                auth.pending_write_step();
                let now = auth.timer.now_ms();
                // The master key is read on the writer, where a rotation swaps it (plan Correction 22).
                let service = auth.arc()?;
                let (_, matched) = auth
                    .db
                    .system_write(Vec::new(), move |tx| {
                        let Some(again) = pending_in(tx, &hash, now, PendingPurpose::MfaEnrol)? else { return Ok(Err(pending_expired())) };
                        let secret = match &again.secret {
                            Some(sealed) => Some(
                                service
                                    .master()
                                    .wrap_key(WrapLabel::Totp)
                                    .open(PENDING_TABLE, &pending_row(&hash, &again.user), sealed)
                                    .map_err(sealing)?,
                            ),
                            None => None,
                        };
                        if let Some(secret) = secret.filter(|secret| totp::matched_step(secret, &guess, now, None).is_some()) {
                            return Ok(Ok((secret, again.secret)));
                        }
                        wrong_code_in(tx, &hash)?;
                        Ok(Err(invalid_code()))
                    })
                    .map_err(storage)?;
                Ok(matched)
            })
            .await?;
        let (secret, sealed) = match matched {
            Ok(matched) => matched,
            Err(error) => {
                if error.code == "invalid_code" {
                    self.failed_first_factor(&row.user, "totp", json!({"purpose": "enrol"}), source_of(request)).await;
                }
                return Err(error);
            }
        };
        let (codes, rows) = recovery::hash_set(self).await?;
        let user = UserId::from(row.user.clone());
        let new = NewSession { user: &user, kind: SessionKind::User, method: &row.method, mfa: true, request, actor: None, package: None };
        let prepared = self.prepare_session(Grant::SecondFactorDone, new)?;
        let (code, source) = (Zeroizing::new(code.to_string()), source_of(request));
        let (checked, prepared) = self
            .blocking(move |auth| {
                auth.enrol_finish_step();
                let now = auth.timer.now_ms();
                // The master key is read on the writer, where a rotation swaps it (plan Correction 22).
                let service = auth.arc()?;
                auth.db
                    .system_write(Vec::new(), move |tx| {
                        let user = UserId::from(prepared.user().to_string());
                        let again = pending_in(tx, &hash, now, PendingPurpose::MfaEnrol)?;
                        // The same step with the same secret: R25 did not run again in the meantime.
                        if again.is_none_or(|again| again.user != user.as_str() || again.secret != sealed) {
                            return Ok((Checked::Expired, prepared));
                        }
                        match user_row(tx, user.as_str())? {
                            None => return Ok((Checked::Expired, prepared)),
                            Some((_, true)) => return Ok((Checked::Disabled, prepared)),
                            Some(_) => {}
                        }
                        let master = service.master();
                        if !totp::confirm(tx, master.wrap_key(WrapLabel::Totp), &user, &secret, &code, now).map_err(sealing)? {
                            wrong_code_in(tx, &hash)?;
                            return Ok((Checked::Wrong, prepared));
                        }
                        recovery::write_set_in(tx, user.as_str(), &rows)?;
                        tx.execute("DELETE FROM _pending WHERE hash = ?1", [hash.as_slice()])?;
                        clear_other_proofs(tx, user.as_str(), None)?;
                        let started = prepared.insert(tx)?;
                        mfa_event(tx, "mfa.enabled", user.as_str(), Some(prepared.id()), &source, now)?;
                        Ok((Checked::Done(started, false), prepared))
                    })
                    .map(|(_, done)| done)
                    .map_err(storage)
            })
            .await?;
        match checked {
            Checked::Expired => Err(pending_expired()),
            Checked::Disabled => Err(prepared.finish(Started::Disabled).err().unwrap_or_else(pending_expired)),
            Checked::Wrong => Err(invalid_code()),
            Checked::Locked(wait) => Err(limited(wait)),
            Checked::Done(started, _) => Ok(EnrolDone::Session { session: Box::new(prepared.finish(started)?), recovery_codes: codes }),
        }
    }

    /// R26 with a session (the route checks step-up): the enrolment of R25 completes; the session's `mfa_at` is set and
    /// its sockets close with 4004. The wrong codes count in `_totp.tries` (class P; review 25, item 2): the count is
    /// read before the match, and the match and the count are one transaction on the writer, so the 5th wrong code ends
    /// the enrolment also across a restart and for requests at once. An enrolment past `auth.mfa.enrolMinutes` is gone.
    async fn enrol_confirm_session(&self, caller: &Caller, code: &str) -> AuthResult<Vec<String>> {
        let (user, guess) = (caller.user.clone(), Zeroizing::new(code.to_string()));
        let secret = self
            .blocking(move |auth| {
                auth.pending_write_step();
                let now = auth.timer.now_ms();
                let service = auth.arc()?;
                let (_, matched) = auth
                    .db
                    .system_write(Vec::new(), move |tx| {
                        let master = service.master();
                        let found = totp::pending_enrolment(tx, master.wrap_key(WrapLabel::Totp), &user, now).map_err(sealing)?;
                        let Some(found) = found.filter(|found| found.tries < PENDING_TRIES) else { return Ok(Err(pending_expired())) };
                        if totp::matched_step(&found.secret, &guess, now, None).is_some() {
                            return Ok(Ok(found.secret));
                        }
                        totp::wrong_enrolment_code(tx, &user, PENDING_TRIES).map_err(sealing)?;
                        Ok(Err(invalid_code()))
                    })
                    .map_err(storage)?;
                matched
            })
            .await?;
        let (codes, rows) = recovery::hash_set(self).await?;
        let (session_caller, code) = (caller.clone(), Zeroizing::new(code.to_string()));
        let done = self
            .blocking(move |auth| {
                auth.enrol_finish_step();
                let now = auth.timer.now_ms();
                // The master key is read on the writer, where a rotation swaps it (plan Correction 22).
                let service = auth.arc()?;
                auth.db
                    .system_write(Vec::new(), move |tx| {
                        let master = service.master();
                        let key = master.wrap_key(WrapLabel::Totp);
                        let user = &session_caller.user;
                        // The same enrolment step: R25 did not run again in the meantime.
                        let same = totp::pending_enrolment(tx, key, user, now).map_err(sealing)?.is_some_and(|again| {
                            again.tries < PENDING_TRIES && bool::from(again.secret.as_slice().ct_eq(secret.as_slice()))
                        });
                        // An enrolment that ended after the match gets the answer of a code after the end, so the
                        // answers do not show which code matched (review 26, item 2).
                        if !same {
                            return Ok(Some(pending_expired()));
                        }
                        if !totp::confirm(tx, key, user, &secret, &code, now).map_err(sealing)? {
                            return Ok(Some(invalid_code()));
                        }
                        recovery::write_set_in(tx, user.as_str(), &rows)?;
                        tx.execute(
                            "UPDATE _sessions SET mfa_at = ?1 WHERE id = ?2 AND user = ?3 AND ended_at IS NULL",
                            params![now, session_caller.session, user.as_str()],
                        )?;
                        clear_other_proofs(tx, user.as_str(), Some(&session_caller.session))?;
                        mfa_event(tx, "mfa.enabled", user.as_str(), Some(&session_caller.session), &Source::default(), now)?;
                        Ok(None)
                    })
                    .map(|(_, refused)| refused)
                    .map_err(storage)
            })
            .await?;
        if let Some(error) = done {
            return Err(error);
        }
        // `session.mfa` changed: the session's sockets connect again (spec 18, 22a, 29a).
        self.sockets.refresh_sessions(std::slice::from_ref(&caller.session));
        Ok(codes)
    }

    /// R27 (spec 19.2): the caller removes the own enrolment and recovery codes, with the event `mfa.disabled`. The
    /// route checks step-up; the last proof must also have had the second factor (review 24, item 2). With
    /// `requireMfa` on, it is `mfa_required`. The `mfa_at` of each session of the user goes, and the sockets of each
    /// session that had it and of the acting session close with 4004 (spec 29a; review 30, item 1).
    ///
    /// # Errors
    ///
    /// `mfa_required`, `reauth_required`, `storage`.
    pub fn mfa_disable(&self, caller: &Caller) -> AuthResult<()> {
        let (now, session_caller) = (self.timer.now_ms(), caller.clone());
        let (_, done) = self
            .db
            .system_write(Vec::new(), move |tx| {
                if require_mfa_in(tx)? {
                    return Ok(Err(AuthError::new("mfa_required", 403, "the org requires a second factor; it cannot be removed")));
                }
                let user = session_caller.user.as_str();
                let enrolled = enrolled_in(tx, user)?;
                if enrolled && !second_factor_proof_in(tx, &session_caller)? {
                    return Ok(Err(reauth_second_factor()));
                }
                tx.execute("DELETE FROM _totp WHERE user = ?1", [user])?;
                tx.execute("DELETE FROM _recovery_codes WHERE user = ?1", [user])?;
                // `session.mfa` means "this session proved a factor that the user still has" (review 30, item 1): the
                // MFA state of each session of the user goes, not only of the acting session.
                let changed: Vec<String> = tx
                    .prepare("UPDATE _sessions SET mfa_at = NULL WHERE user = ?1 AND mfa_at IS NOT NULL AND ended_at IS NULL RETURNING id")?
                    .query_map([user], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                tx.execute("UPDATE _sessions SET mfa_at = NULL WHERE id = ?1 AND user = ?2", params![session_caller.session, user])?;
                if enrolled {
                    mfa_event(tx, "mfa.disabled", user, Some(&session_caller.session), &Source::default(), now)?;
                }
                Ok(Ok(changed))
            })
            .map_err(storage)?;
        let mut changed = done?;
        if !changed.contains(&caller.session) {
            changed.push(caller.session.clone());
        }
        // Each session whose MFA state changed connects again with 4004, and the acting session; the sessions stay
        // (spec 29a).
        self.sockets.refresh_sessions(&changed);
        Ok(())
    }

    /// R28 (spec 18): a new set of 10 recovery codes for the caller; the old set goes, with the event
    /// `mfa.recovery_regenerated`. The route checks step-up; the last proof must also have had the second factor
    /// (review 24, item 2).
    ///
    /// # Errors
    ///
    /// `not_found` with no complete enrolment, `reauth_required`, `busy`, `storage`.
    pub async fn mfa_new_recovery_codes(&self, caller: &Caller) -> AuthResult<Vec<String>> {
        let first = caller.clone();
        let refused = self.blocking(move |auth| auth.db.auth_read(move |conn| new_codes_refusal(conn, &first)).map_err(storage)).await?;
        if let Some(error) = refused {
            return Err(error);
        }
        let (codes, rows) = recovery::hash_set(self).await?;
        let session_caller = caller.clone();
        self.blocking(move |auth| {
            let now = auth.timer.now_ms();
            let (_, refused) = auth
                .db
                .system_write(Vec::new(), move |tx| {
                    if let Some(error) = new_codes_refusal(tx, &session_caller)? {
                        return Ok(Some(error));
                    }
                    let user = session_caller.user.as_str();
                    recovery::write_set_in(tx, user, &rows)?;
                    mfa_event(tx, "mfa.recovery_regenerated", user, Some(&session_caller.session), &Source::default(), now)?;
                    Ok(None)
                })
                .map_err(storage)?;
            refused.map_or(Ok(()), Err)
        })
        .await?;
        Ok(codes)
    }
}

/// Review 26, item 1: a completed enrolment ends the step-up proof of each other live session of `user` (`proved_at`
/// becomes 0, a proof that no `step` route takes), so a session that proved only the password before the enrolment
/// proves again with both factors. `keep` is the session that completed the enrolment.
fn clear_other_proofs(tx: &Transaction<'_>, user: &str, keep: Option<&str>) -> rusqlite::Result<usize> {
    tx.execute("UPDATE _sessions SET proved_at = 0 WHERE user = ?1 AND ended_at IS NULL AND (?2 IS NULL OR id <> ?2)", params![user, keep])
}

/// Writes an MFA event of `user`, with no detail.
fn mfa_event(tx: &Transaction<'_>, event: &str, user: &str, session: Option<&str>, source: &Source, now: i64) -> Result<(), WriteError> {
    let fields =
        EventFields { at: now, user: Some(user), actor: None, session, api_token: None, source, detail: Value::Object(Default::default()) };
    record_in(tx, event, fields)
}
