//! TOTP (spec 18): RFC 6238 with HMAC-SHA-1, 6 digits and a step of 30 seconds. The secret has 160 random bits and is
//! stored sealed with the sub-key `ferrobase/1/wrap/totp` (spec 10), bound to its row of `_totp`. A check accepts the
//! code of the step before, of the current step and of the step after, when that step is above `_totp.last_step`; the
//! raise of `last_step` and the check are one statement on the writer, so one code passes one time.
use data_encoding::BASE32_NOPAD;
use ferrobase_data::UserId;
use hmac::{Hmac, KeyInit as _, Mac as _};
use rusqlite::{OptionalExtension as _, Transaction, params};
use sha1::Sha1;
use subtle::{Choice, ConditionallySelectable as _, ConstantTimeEq as _};
use zeroize::Zeroizing;

use crate::{AuthError, AuthResult, random, secrets::WrapKey};

/// The table of the enrolments: also the table name in the associated data of a sealed secret.
pub const TABLE: &str = "_totp";

/// The length of a step, in milliseconds.
pub const STEP_MS: i64 = 30_000;

/// The count of the digits of a code.
pub const DIGITS: usize = 6;

/// The count of the bytes of a secret (160 bits).
pub const SECRET_BYTES: usize = 20;

fn storage(error: rusqlite::Error) -> AuthError {
    AuthError::storage(format!("the TOTP enrolment cannot be read or written: {error}"))
}

/// The code of `step` for `secret` (RFC 6238 and RFC 4226: HMAC-SHA-1, the dynamic cut, 6 digits).
#[must_use]
pub fn code_at(secret: &[u8], step: u64) -> u32 {
    // HMAC takes a key of any length, so this error does not occur.
    let Ok(mut mac) = Hmac::<Sha1>::new_from_slice(secret) else { return 0 };
    mac.update(&step.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = usize::from(digest[digest.len() - 1] & 0x0f);
    let value = u32::from_be_bytes([digest[offset] & 0x7f, digest[offset + 1], digest[offset + 2], digest[offset + 3]]);
    value % 1_000_000
}

/// A new secret of 160 random bits.
///
/// # Errors
///
/// `storage` when the operating system gives no random bytes.
pub fn new_secret() -> AuthResult<Zeroizing<[u8; SECRET_BYTES]>> {
    Ok(Zeroizing::new(random::bytes::<SECRET_BYTES>()?))
}

/// The text of `value` with each byte that is not unreserved (RFC 3986: letters, digits, `-`, `.`, `_`, `~`) as `%XX`.
fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The `otpauth://totp/<issuer>:<account>?secret=…&issuer=…&algorithm=SHA1&digits=6&period=30` URL of spec 18. The
/// issuer and the account are encoded; the secret is base32 with no padding.
#[must_use]
pub fn otpauth_url(issuer: &str, account: &str, secret: &[u8]) -> String {
    let issuer = encode(issuer);
    format!(
        "otpauth://totp/{issuer}:{}?secret={}&issuer={issuer}&algorithm=SHA1&digits={DIGITS}&period={}",
        encode(account),
        BASE32_NOPAD.encode(secret),
        STEP_MS / 1000
    )
}

fn already_enrolled() -> AuthError {
    AuthError::new("already_enrolled", 409, "the user has a complete TOTP enrolment")
}

/// True when `user` has a complete enrolment (`confirmed_at` is set).
///
/// # Errors
///
/// `storage`.
pub fn confirmed(tx: &rusqlite::Connection, user: &UserId) -> AuthResult<bool> {
    tx.query_row("SELECT EXISTS (SELECT 1 FROM _totp WHERE user = ?1 AND confirmed_at IS NOT NULL)", [user.as_str()], |row| row.get(0))
        .map_err(storage)
}

/// Writes the enrolment of `user` with `secret`, sealed with `key` (the TOTP sub-key, read on the writer: plan
/// Correction 22), in `tx`. An enrolment that is not complete is replaced; a complete one never is (review 24, item 2:
/// replacing or removing MFA needs the second factor). `confirmed_at` is null for an enrolment that is not complete
/// (spec 18).
///
/// # Errors
///
/// `already_enrolled` when the user has a complete enrolment, `storage`.
pub fn store(tx: &Transaction<'_>, key: &WrapKey, user: &UserId, secret: &[u8], confirmed_at: Option<i64>) -> AuthResult<()> {
    store_row(tx, key, user, secret, confirmed_at, None, None)
}

/// An enrolment of `user` with `secret` that is not complete (R25 with a bearer), which ends at `expires_at` (review 25,
/// item 2): after it, [`pending_enrolment`] does not find it and the trim deletes it. Its count of wrong codes starts
/// at 0.
///
/// # Errors
///
/// `already_enrolled`, `storage`.
pub fn start_enrolment(tx: &Transaction<'_>, key: &WrapKey, user: &UserId, secret: &[u8], expires_at: i64) -> AuthResult<()> {
    store_row(tx, key, user, secret, None, None, Some(expires_at))
}

/// [`store`] with the step of the code that completed the enrolment as `last_step`, so that the code does not pass a
/// second time, and with the end of an enrolment that is not complete. Each write sets the count of wrong codes to 0.
fn store_row(
    tx: &Transaction<'_>,
    key: &WrapKey,
    user: &UserId,
    secret: &[u8],
    confirmed_at: Option<i64>,
    last_step: Option<i64>,
    expires_at: Option<i64>,
) -> AuthResult<()> {
    if confirmed(tx, user)? {
        return Err(already_enrolled());
    }
    let sealed = key.seal(TABLE, user.as_str().as_bytes(), secret)?;
    // The `WHERE` holds the rule in the statement too: a complete enrolment is never replaced.
    let changed = tx
        .execute(
            "INSERT INTO _totp (user, secret, last_step, confirmed_at, tries, tries_since, expires_at) \
             VALUES (?1, ?2, ?4, ?3, 0, NULL, ?5) \
             ON CONFLICT (user) DO UPDATE SET secret = excluded.secret, last_step = excluded.last_step, \
             confirmed_at = excluded.confirmed_at, tries = 0, tries_since = NULL, expires_at = excluded.expires_at \
             WHERE _totp.confirmed_at IS NULL",
            params![user.as_str(), sealed, confirmed_at, last_step, expires_at],
        )
        .map_err(storage)?;
    if changed != 1 {
        return Err(already_enrolled());
    }
    Ok(())
}

/// An enrolment that is not complete: its secret and its count of wrong codes.
pub struct PendingEnrolment {
    /// The secret, opened.
    pub secret: Zeroizing<Vec<u8>>,
    /// The wrong codes of R26 so far.
    pub tries: i64,
}

/// The enrolment of `user` that is not complete (R25 with a bearer made it) and did not end at `now`, opened with
/// `key`.
///
/// # Errors
///
/// `storage` on a database error, or when the stored secret does not open.
pub fn pending_enrolment(tx: &rusqlite::Connection, key: &WrapKey, user: &UserId, now: i64) -> AuthResult<Option<PendingEnrolment>> {
    let found: Option<(Vec<u8>, i64)> = tx
        .query_row(
            "SELECT secret, tries FROM _totp WHERE user = ?1 AND confirmed_at IS NULL AND expires_at > ?2",
            params![user.as_str(), now],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(storage)?;
    let Some((sealed, tries)) = found else { return Ok(None) };
    Ok(Some(PendingEnrolment { secret: key.open(TABLE, user.as_str().as_bytes(), &sealed)?, tries }))
}

/// One wrong code of the enrolment of `user` that is not complete (class P, in the row: review 25, item 2): the count
/// goes up, and at `limit` the enrolment is deleted.
///
/// # Errors
///
/// `storage`.
pub fn wrong_enrolment_code(tx: &Transaction<'_>, user: &UserId, limit: i64) -> AuthResult<()> {
    tx.execute("UPDATE _totp SET tries = tries + 1 WHERE user = ?1 AND confirmed_at IS NULL", [user.as_str()]).map_err(storage)?;
    tx.execute("DELETE FROM _totp WHERE user = ?1 AND confirmed_at IS NULL AND tries >= ?2", params![user.as_str(), limit])
        .map_err(storage)?;
    Ok(())
}

/// The wait in milliseconds while the wrong second-factor codes of `user` are at `limit` in their window (review 25,
/// item 1), or `None`. The window starts at the first wrong code and lasts `window_ms`; `_totp.tries` and
/// `_totp.tries_since` of the complete enrolment hold the count, so a restart and a correct password keep it.
///
/// # Errors
///
/// `storage`.
pub fn second_factor_wait(conn: &rusqlite::Connection, user: &str, now: i64, limit: i64, window_ms: i64) -> AuthResult<Option<i64>> {
    let found: Option<(i64, Option<i64>)> = conn
        .query_row("SELECT tries, tries_since FROM _totp WHERE user = ?1 AND confirmed_at IS NOT NULL", [user], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()
        .map_err(storage)?;
    Ok(found.and_then(|(tries, since)| {
        let end = since?.saturating_add(window_ms);
        (tries >= limit && end > now).then(|| end - now)
    }))
}

/// One wrong second-factor code of `user` at `now`: it counts in the window of [`second_factor_wait`], or starts a new
/// window when the last one ended.
///
/// # Errors
///
/// `storage`.
pub fn count_wrong_second_factor(tx: &Transaction<'_>, user: &str, now: i64, window_ms: i64) -> AuthResult<()> {
    tx.execute(
        "UPDATE _totp SET \
         tries = CASE WHEN tries_since IS NULL OR tries_since + ?3 <= ?2 THEN 1 ELSE tries + 1 END, \
         tries_since = CASE WHEN tries_since IS NULL OR tries_since + ?3 <= ?2 THEN ?2 ELSE tries_since END \
         WHERE user = ?1 AND confirmed_at IS NOT NULL",
        params![user, now, window_ms],
    )
    .map_err(storage)?;
    Ok(())
}

/// A right second factor of `user`: the count of wrong codes clears (review 25, item 1).
///
/// # Errors
///
/// `storage`.
pub fn clear_wrong_second_factor(tx: &Transaction<'_>, user: &str) -> AuthResult<()> {
    tx.execute("UPDATE _totp SET tries = 0, tries_since = NULL WHERE user = ?1 AND confirmed_at IS NOT NULL", [user]).map_err(storage)?;
    Ok(())
}

/// Completes an enrolment of `user` with `secret` when `code` is the code of the step before, the current step or the
/// step after `now`: the enrolment is stored as complete, with that step as `last_step`. Returns false for a wrong code.
///
/// # Errors
///
/// `already_enrolled`, `storage`.
pub fn confirm(tx: &Transaction<'_>, key: &WrapKey, user: &UserId, secret: &[u8], code: &str, now: i64) -> AuthResult<bool> {
    let Some(step) = matched_step(secret, code, now, None) else { return Ok(false) };
    store_row(tx, key, user, secret, Some(now), Some(step), None)?;
    Ok(true)
}

/// The step of `code` among the steps now-1, now and now+1 of `secret` that are above `last_step`. The six digits are
/// compared in constant time with each candidate, and the results are joined with `|`. A text that is not six digits
/// and a time before 1970 give `None`.
#[must_use]
pub fn matched_step(secret: &[u8], code: &str, now: i64, last_step: Option<i64>) -> Option<i64> {
    let given = digits(code)?;
    let now_step = u64::try_from(now.div_euclid(STEP_MS)).ok()?;
    let mut matched = Choice::from(0);
    let mut step = 0_u64;
    for candidate in [now_step.checked_sub(1), Some(now_step), now_step.checked_add(1)].into_iter().flatten() {
        let fresh = last_step.is_none_or(|last| i128::from(candidate) > i128::from(last));
        let expected = format!("{:06}", code_at(secret, candidate));
        let hit = expected.as_bytes().ct_eq(&given) & Choice::from(u8::from(fresh));
        step = u64::conditional_select(&step, &candidate, hit);
        matched |= hit;
    }
    if !bool::from(matched) {
        return None;
    }
    i64::try_from(step).ok()
}

/// The six digits of `code`, when it is exactly six ASCII digits.
fn digits(code: &str) -> Option<[u8; DIGITS]> {
    let bytes: [u8; DIGITS] = code.as_bytes().try_into().ok()?;
    bytes.iter().all(u8::is_ascii_digit).then_some(bytes)
}

/// Checks `code` for the complete enrolment of `user` at the time `now` (milliseconds), in `tx` on the writer. It
/// accepts the steps now-1, now and now+1 when the step is above `last_step` ([`matched_step`]). One
/// `UPDATE … WHERE last_step < ?step` decides: two checks of one code cannot both pass. A user with no enrolment, an
/// enrolment that is not complete (review 24, item 1), a time before 1970 and a text that is not six digits give false.
///
/// # Errors
///
/// `storage` on a database error, or when the stored secret does not open.
pub fn verify_and_mark(tx: &Transaction<'_>, key: &WrapKey, user: &UserId, code: &str, now: i64) -> AuthResult<bool> {
    let row: Option<(Vec<u8>, Option<i64>)> = tx
        .query_row("SELECT secret, last_step FROM _totp WHERE user = ?1 AND confirmed_at IS NOT NULL", [user.as_str()], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()
        .map_err(storage)?;
    let Some((sealed, last_step)) = row else { return Ok(false) };
    let secret = key.open(TABLE, user.as_str().as_bytes(), &sealed)?;
    let Some(step) = matched_step(&secret, code, now, last_step) else { return Ok(false) };
    let changed = tx
        .execute(
            "UPDATE _totp SET last_step = ?1 WHERE user = ?2 AND confirmed_at IS NOT NULL AND (last_step IS NULL OR last_step < ?1)",
            params![step, user.as_str()],
        )
        .map_err(storage)?;
    Ok(changed == 1)
}
