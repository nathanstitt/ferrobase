//! The `sha512` integrity value of a tarball (ruling 11).

use data_encoding::BASE64;
use sha2::{Digest, Sha512};
use subtle::ConstantTimeEq;

use super::{NpmError, clip};

/// The message of `npm_integrity_missing`; the caller adds the package and the version.
const MISSING: &str = "the registry gives only a sha1 value (or none) for this tarball; Ferrobase needs sha512: install a newer \
                       version of the package or of the package that depends on it";

/// The `sha512` value of an SRI text (ruling 11).
#[derive(Clone, PartialEq, Eq)]
pub struct Integrity {
    digest: [u8; 64],
}

impl Integrity {
    /// The `sha512-…` value of `sri` (other values beside it are ignored).
    ///
    /// # Errors
    /// `npm_integrity_missing` for no `sha512` value (also `sha1` only), `npm_metadata` for bad base64 or a value that
    /// is not 64 bytes.
    pub fn parse(sri: &str) -> Result<Integrity, NpmError> {
        // An SRI text is a list of `<algorithm>-<base64>[?<options>]` items split by white space; the first `sha512`
        // item is the value.
        let Some(value) = sri.split_ascii_whitespace().find_map(|item| item.strip_prefix("sha512-")) else {
            return Err(NpmError::new("npm_integrity_missing", MISSING));
        };
        let value = value.split_once('?').map_or(value, |(base64, _)| base64);
        let bytes = BASE64
            .decode(value.as_bytes())
            .map_err(|_| NpmError::new("npm_metadata", format!("the sha512 value is not base64: \"{}\"", clip(value))))?;
        let digest: [u8; 64] = bytes
            .try_into()
            .map_err(|bytes: Vec<u8>| NpmError::new("npm_metadata", format!("the sha512 value has {} bytes, not 64", bytes.len())))?;
        Ok(Integrity { digest })
    }

    /// The SHA-512 of `bytes`.
    #[must_use]
    pub fn of_bytes(bytes: &[u8]) -> Integrity {
        Integrity { digest: Sha512::digest(bytes).into() }
    }

    /// True when the SHA-512 of `bytes` is this value (a constant-time compare).
    #[must_use]
    pub fn matches(&self, bytes: &[u8]) -> bool {
        let actual = Integrity::of_bytes(bytes);
        actual.digest.ct_eq(&self.digest).into()
    }

    /// The 128 lower-case hex digits of the value.
    #[must_use]
    pub fn hex(&self) -> String {
        data_encoding::HEXLOWER.encode(&self.digest)
    }

    /// The SRI text `sha512-<standard base64>`.
    #[must_use]
    pub fn to_sri(&self) -> String {
        format!("sha512-{}", BASE64.encode(&self.digest))
    }
}

impl std::fmt::Debug for Integrity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let hex = self.hex();
        write!(formatter, "sha512-{}…", hex.get(..12).unwrap_or_default())
    }
}
