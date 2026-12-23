//! The ETag of a calendar object or a contact (spec 16.4): the quoted first 32 hex characters of the SHA-256 of the
//! answer text, a strong ETag. For a stored raw text it is the hash of the raw text (owner decision 7).

use std::fmt::Write as _;

use sha2::{Digest, Sha256};

/// The ETag of `bytes`: `"<32 hex>"`.
#[must_use]
pub fn etag_of(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(34);
    out.push('"');
    for byte in digest.iter().take(16) {
        let _ = write!(out, "{byte:02x}");
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The SHA-256 of `abc` starts with `ba7816bf8f01cfea414140de5dae2223`.
    #[test]
    fn the_etag_is_the_first_half_of_the_hash() {
        assert_eq!(etag_of(b"abc"), "\"ba7816bf8f01cfea414140de5dae2223\"");
    }
}
