//! Recovery codes (spec 18; the owner's answer, ASVS 6.5.2). A set has 10 codes, one for each index 0 to 9. A code is
//! the index digit and 10 random characters of Crockford base 32 (50 bits), shown one time as `N-XXXXX-XXXXX`. Each
//! row of `_recovery_codes` holds the Argon2id hash of the 10 characters, with its own salt, through the hash queue of
//! [`crate::password::Hasher`]. The index is not secret: it selects the one row to check, so a check runs exactly one
//! hash; an index with no row, a used row and an input with no index run the dummy hash, with the same answer.
use ferrobase_data::UserId;
use rusqlite::{OptionalExtension as _, params};
use zeroize::Zeroizing;

use crate::{AuthError, AuthResult, password::Verified, random, service::Auth};

/// The count of the codes of a set.
pub const CODES: usize = 10;

/// The count of the random characters of a code.
pub const CHARACTERS: usize = 10;

/// The Crockford base 32 alphabet.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

fn storage(error: impl std::fmt::Display) -> AuthError {
    AuthError::storage(format!("the recovery codes cannot be read or written: {error}"))
}

/// 10 random characters of Crockford base 32: 50 of 56 random bits.
fn random_body() -> AuthResult<Zeroizing<String>> {
    let bytes = Zeroizing::new(random::bytes::<7>()?);
    let value = bytes.iter().fold(0_u64, |value, byte| (value << 8) | u64::from(*byte));
    let mut body = Zeroizing::new(String::with_capacity(CHARACTERS));
    for place in 0..CHARACTERS {
        let index = usize::try_from((value >> (place * 5)) & 31).unwrap_or(0);
        body.push(char::from(ALPHABET[index]));
    }
    Ok(body)
}

/// Makes a new set of 10 codes for `user` and replaces the old set, in one write. The 10 hashes run first, through the
/// hash queue. Returns the codes as `N-XXXXX-XXXXX`, the index first.
///
/// # Errors
///
/// `busy` when the hash queue is full, `storage`.
pub async fn make_set(auth: &Auth, user: &UserId) -> AuthResult<Vec<String>> {
    let mut codes = Vec::with_capacity(CODES);
    let mut rows = Vec::with_capacity(CODES);
    for index in 0..CODES {
        let body = random_body()?;
        let hash = auth.hasher().hash(&body).await?;
        codes.push(format!("{index}-{}-{}", &body[..5], &body[5..]));
        rows.push((i64::try_from(index).map_err(storage)?, hash));
    }
    let user = user.to_string();
    auth.blocking(move |auth| {
        auth.database()
            .system_write(Vec::new(), move |tx| {
                tx.execute("DELETE FROM _recovery_codes WHERE user = ?1", [&user])?;
                for (index, hash) in &rows {
                    tx.execute(
                        "INSERT INTO _recovery_codes (user, idx, hash, used_at) VALUES (?1, ?2, ?3, NULL)",
                        params![user, index, hash],
                    )?;
                }
                Ok(())
            })
            .map_err(storage)
    })
    .await?;
    Ok(codes)
}

/// The index and the characters of `input`: made upper case, with `-` and spaces removed. The index is the first
/// character when it is a digit; the characters are the rest, or the whole input with no index.
fn parse(input: &str) -> (Option<i64>, Zeroizing<String>) {
    let clean: Zeroizing<String> = Zeroizing::new(input.chars().filter(|c| *c != '-' && *c != ' ').flat_map(char::to_uppercase).collect());
    let mut chars = clean.chars();
    match chars.next().and_then(|first| first.to_digit(10)) {
        Some(digit) => (Some(i64::from(digit)), Zeroizing::new(chars.collect())),
        None => (None, clean.clone()),
    }
}

/// Uses a recovery code of `user`. Exactly one hash runs in each case: the hash of the row of the index, or the dummy
/// hash for an index with no row, a used row, an input with no index and an input of another length. A correct code
/// marks the row used (`used_at`) in a write that also checks that it is still unused and of the same set, so two uses
/// at once cannot both pass.
///
/// # Errors
///
/// `busy` when the hash queue is full, `storage`.
pub async fn use_code(auth: &Auth, user: &UserId, input: &str) -> AuthResult<bool> {
    let (index, body) = parse(input);
    let well_formed = body.chars().count() == CHARACTERS;
    let stored: Option<(i64, String)> = match index.filter(|_| well_formed) {
        Some(index) => {
            let user = user.to_string();
            auth.database()
                .auth_read(move |conn| {
                    conn.query_row(
                        "SELECT hash FROM _recovery_codes WHERE user = ?1 AND idx = ?2 AND used_at IS NULL",
                        params![user, index],
                        |row| row.get(0),
                    )
                    .optional()
                })
                .map_err(storage)?
                .map(|hash| (index, hash))
        }
        None => None,
    };
    // A text of another length cannot match; it still runs one hash, of an empty text, so the cost is the same.
    let checked: &str = if well_formed { &body } else { "" };
    let verified = auth.hasher().verify(checked, stored.as_ref().map(|(_, hash)| hash.as_str())).await?;
    let (Verified::Right { .. }, Some((index, hash))) = (verified, stored) else { return Ok(false) };
    let (user, now) = (user.to_string(), auth.timer().now_ms());
    auth.blocking(move |auth| {
        auth.database()
            .system_write(Vec::new(), move |tx| {
                tx.execute(
                    "UPDATE _recovery_codes SET used_at = ?1 WHERE user = ?2 AND idx = ?3 AND hash = ?4 AND used_at IS NULL",
                    params![now, user, index, hash],
                )
                .map_err(Into::into)
            })
            .map(|(_, changed)| changed == 1)
            .map_err(storage)
    })
    .await
}

/// The count of the unused recovery codes of `user`.
///
/// # Errors
///
/// `storage`.
pub fn left(auth: &Auth, user: &UserId) -> AuthResult<usize> {
    let user = user.to_string();
    let count: i64 = auth
        .database()
        .auth_read(move |conn| {
            conn.query_row("SELECT count(*) FROM _recovery_codes WHERE user = ?1 AND used_at IS NULL", [user], |row| row.get(0))
        })
        .map_err(storage)?;
    usize::try_from(count).map_err(storage)
}
