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

/// The SHA-256 of a text: the stored form of a token (spec 5.2, "each hash column").
#[must_use]
pub fn sha256(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}
