//! Random values from the operating system (`getrandom`), and the SHA-256 of a token text.
use data_encoding::BASE64URL_NOPAD;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::error::{AuthError, AuthResult};

/// `N` random bytes from the operating system.
///
/// # Errors
///
/// `storage` when the operating system gives no random bytes.
pub fn bytes<const N: usize>() -> AuthResult<[u8; N]> {
    let mut out = [0_u8; N];
    getrandom::fill(&mut out).map_err(|error| AuthError::storage(format!("the system gives no random bytes: {error}")))?;
    Ok(out)
}

/// A new token: `prefix`, then the base64url (no padding) of 32 random bytes.
///
/// # Errors
///
/// As [`bytes`].
pub fn token(prefix: &str) -> AuthResult<Zeroizing<String>> {
    let random = Zeroizing::new(bytes::<32>()?);
    let mut text = Zeroizing::new(String::with_capacity(prefix.len() + 43));
    text.push_str(prefix);
    text.push_str(&BASE64URL_NOPAD.encode(random.as_slice()));
    Ok(text)
}

/// A new ULID for the time `now_ms`: 48 bits of the time and 80 random bits, in upper-case Crockford base 32 (26
/// characters). A time before 1970 counts as 0.
///
/// # Errors
///
/// As [`bytes`].
pub fn ulid(now_ms: i64) -> AuthResult<String> {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let time = u128::from(u64::try_from(now_ms).unwrap_or(0) & 0xFFFF_FFFF_FFFF);
    let random = bytes::<10>()?;
    let value = random.iter().fold(time, |value, byte| (value << 8) | u128::from(*byte));
    Ok((0..26).rev().map(|place| char::from(ALPHABET[usize::try_from((value >> (place * 5)) & 31).unwrap_or(0)])).collect())
}

/// The SHA-256 of a text: the stored form of a token (spec 5.2, "each hash column").
#[must_use]
pub fn sha256(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}
