//! The session secret of `ferrobase dev` (spec 9 of 5e): the value in the head line of a native bundle that a native
//! `hello` and a request for a native payload must give.
use sha2::{Digest, Sha256};

/// The secret of one start of `ferrobase dev` (spec 9): 32 random bytes as base64url text with no padding.
pub struct SessionSecret(String);

impl SessionSecret {
    /// A new secret from the random source of the operating system.
    ///
    /// # Errors
    ///
    /// The random source of the operating system failed.
    pub fn new() -> std::io::Result<SessionSecret> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(std::io::Error::other)?;
        Ok(SessionSecret(base64url(&bytes)))
    }

    /// The text, for the head line of a native bundle only.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// True when `candidate` is the secret. The time does not depend on where the texts differ.
    #[must_use]
    pub fn matches(&self, candidate: &str) -> bool {
        // Both texts become 32 bytes, so the length of the candidate does not end the comparison early; each byte is
        // read, and the OR of the differences is tested one time at the end.
        let expected = Sha256::digest(self.0.as_bytes());
        let given = Sha256::digest(candidate.as_bytes());
        expected.iter().zip(given.iter()).fold(0u8, |difference, (a, b)| difference | (a ^ b)) == 0
    }
}

impl std::fmt::Debug for SessionSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionSecret(..)")
    }
}

/// The secret that a client sent in its `hello` (Review 13, item 3): its `Debug` text does not hold the value, so no log
/// line of a frame can show it.
#[derive(Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(transparent)]
pub struct ClientSecret(String);

impl std::fmt::Debug for ClientSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClientSecret(..)")
    }
}

impl ClientSecret {
    /// The text, for [`SessionSecret::matches`] only.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl From<&str> for ClientSecret {
    fn from(text: &str) -> ClientSecret {
        ClientSecret(text.to_string())
    }
}

/// The base64url text of `bytes` with no padding (RFC 4648, section 5).
fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let value = group.iter().enumerate().fold(0u32, |value, (at, byte)| value | u32::from(*byte) << (16 - 8 * at));
        // A group of n bytes gives n + 1 characters of 6 bits.
        for at in 0..=group.len() {
            let index = (value >> (18 - 6 * at)) & 0x3f;
            text.push(char::from(ALPHABET[index as usize]));
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn two_secrets_differ_and_have_256_bits() {
        let secrets: Vec<SessionSecret> = (0..100).map(|_| SessionSecret::new().unwrap()).collect();
        for secret in &secrets {
            let text = secret.expose();
            // 32 bytes are 256 bits; base64url with no padding writes them as 43 characters (42 of 6 bits, 1 of 4).
            assert_eq!(text.len(), 43, "{text}");
            assert!(text.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'), "{text}");
        }
        let distinct: BTreeSet<&str> = secrets.iter().map(SessionSecret::expose).collect();
        assert_eq!(distinct.len(), 100);
    }

    #[test]
    fn matches_is_true_only_for_the_secret() {
        let secret = SessionSecret::new().unwrap();
        let text = secret.expose().to_string();
        assert!(secret.matches(&text));
        let changed = |at: usize| {
            let mut bytes = text.clone().into_bytes();
            bytes[at] = if bytes[at] == b'A' { b'B' } else { b'A' };
            String::from_utf8(bytes).unwrap()
        };
        let wrong =
            [changed(0), changed(21), changed(42), text[..42].to_string(), String::new(), format!("{text}A"), format!("{text}{text}")];
        for candidate in wrong {
            assert!(!secret.matches(&candidate), "{candidate:?}");
        }
    }

    #[test]
    fn debug_does_not_print_the_secret() {
        let secret = SessionSecret::new().unwrap();
        let printed = format!("{secret:?} {secret:#?}");
        assert!(!printed.contains(secret.expose()), "{printed}");
        assert_eq!(format!("{secret:?}"), "SessionSecret(..)");
    }
}
