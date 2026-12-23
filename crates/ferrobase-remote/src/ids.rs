//! The ids that the client makes: the id of a new record (a ULID) and the idempotency key of a write.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::{error::RemoteError, exit::Exit};

/// The alphabet of a ULID: Crockford base 32.
const ULID_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// A new ULID: 48 bits of the time in milliseconds, then 80 random bits, as 26 characters of Crockford base 32.
///
/// # Errors
///
/// `no_random` (exit 1) when the system gives no random bytes.
pub fn new_ulid() -> Result<String, RemoteError> {
    let mut random = [0_u8; 10];
    fill(&mut random)?;
    // A clock before 1970 gives the time 0: the random bits still make the id unique.
    let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis());
    let mut bytes = [0_u8; 16];
    bytes[6..].copy_from_slice(&random);
    let value = ((now_ms & ((1 << 48) - 1)) << 80) | u128::from_be_bytes(bytes);
    Ok((0..26)
        .map(|place| {
            let shift = 5 * (25 - place);
            // The mask keeps 5 bits, so the index is below 32.
            let index = usize::try_from((value >> shift) & 31).unwrap_or(0);
            char::from(ULID_ALPHABET[index])
        })
        .collect())
}

/// A new idempotency key: base 32 (RFC 4648, no padding) of 16 random bytes, 26 characters. It has the form of the
/// write key of the server (16 to 64 characters of `[A-Za-z0-9_-]`).
///
/// # Errors
///
/// `no_random` (exit 1) when the system gives no random bytes.
pub fn new_write_key() -> Result<String, RemoteError> {
    let mut random = [0_u8; 16];
    fill(&mut random)?;
    Ok(data_encoding::BASE32_NOPAD.encode(&random))
}

/// Fills `bytes` with random bytes of the system.
fn fill(bytes: &mut [u8]) -> Result<(), RemoteError> {
    getrandom::fill(bytes)
        .map_err(|error| RemoteError::new("no_random", format!("the system gives no random bytes: {error}"), Exit::Failure))
}
