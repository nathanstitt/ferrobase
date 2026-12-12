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

/// Writes the enrolment of `user` with `secret`, sealed with `key` (the TOTP sub-key, read on the writer: plan
/// Correction 22), in `tx`. An older enrolment of the user is replaced. `confirmed_at` is null for an enrolment that is
/// not complete (spec 18).
///
/// # Errors
///
/// `storage`.
pub fn store(tx: &Transaction<'_>, key: &WrapKey, user: &UserId, secret: &[u8], confirmed_at: Option<i64>) -> AuthResult<()> {
    let sealed = key.seal(TABLE, user.as_str().as_bytes(), secret)?;
    tx.execute(
        "INSERT INTO _totp (user, secret, last_step, confirmed_at) VALUES (?1, ?2, NULL, ?3) \
         ON CONFLICT (user) DO UPDATE SET secret = excluded.secret, last_step = NULL, confirmed_at = excluded.confirmed_at",
        params![user.as_str(), sealed, confirmed_at],
    )
    .map_err(storage)?;
    Ok(())
}

/// The six digits of `code`, when it is exactly six ASCII digits.
fn digits(code: &str) -> Option<[u8; DIGITS]> {
    let bytes: [u8; DIGITS] = code.as_bytes().try_into().ok()?;
    bytes.iter().all(u8::is_ascii_digit).then_some(bytes)
}

/// Checks `code` for the enrolment of `user` at the time `now` (milliseconds), in `tx` on the writer. It accepts the
/// steps now-1, now and now+1 when the step is above `last_step`. The six digits are compared in constant time with
/// each candidate, and the results are joined with `|`. One `UPDATE … WHERE last_step < ?step` decides: two checks of
/// one code cannot both pass. A user with no enrolment, a time before 1970 and a text that is not six digits give
/// false. The caller checks `confirmed_at` where it matters.
///
/// # Errors
///
/// `storage` on a database error, or when the stored secret does not open.
pub fn verify_and_mark(tx: &Transaction<'_>, key: &WrapKey, user: &UserId, code: &str, now: i64) -> AuthResult<bool> {
    let Some(given) = digits(code) else { return Ok(false) };
    let Ok(now_step) = u64::try_from(now.div_euclid(STEP_MS)) else { return Ok(false) };
    let row: Option<(Vec<u8>, Option<i64>)> = tx
        .query_row("SELECT secret, last_step FROM _totp WHERE user = ?1", [user.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()
        .map_err(storage)?;
    let Some((sealed, last_step)) = row else { return Ok(false) };
    let secret = key.open(TABLE, user.as_str().as_bytes(), &sealed)?;
    let mut matched = Choice::from(0);
    let mut step = 0_u64;
    for candidate in [now_step.checked_sub(1), Some(now_step), now_step.checked_add(1)].into_iter().flatten() {
        let fresh = last_step.is_none_or(|last| i128::from(candidate) > i128::from(last));
        let expected = format!("{:06}", code_at(&secret, candidate));
        let hit = expected.as_bytes().ct_eq(&given) & Choice::from(u8::from(fresh));
        step = u64::conditional_select(&step, &candidate, hit);
        matched |= hit;
    }
    if !bool::from(matched) {
        return Ok(false);
    }
    let step = i64::try_from(step).map_err(|_| AuthError::storage("a TOTP step is out of range"))?;
    let changed = tx
        .execute("UPDATE _totp SET last_step = ?1 WHERE user = ?2 AND (last_step IS NULL OR last_step < ?1)", params![step, user.as_str()])
        .map_err(storage)?;
    Ok(changed == 1)
}
