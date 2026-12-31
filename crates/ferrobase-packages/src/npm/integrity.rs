//! The `sha512` integrity value of a tarball (ruling 11), and the integrity value of a lock row (a tarball or a git
//! tree).

use data_encoding::BASE64;
use ferrobase_data::package_lock::LockRow;
use sha2::{Digest, Sha512};
use subtle::ConstantTimeEq;

use super::git::{TREE_PREFIX, TreeIntegrity};
use super::{NpmError, clip};

/// The message of `npm_integrity_missing`; the caller adds the package and the version.
const MISSING: &str = "the registry gives only a sha1 value (or none) for this tarball; Ferrobase needs sha512: install a newer \
                       version of the package or of the package that depends on it";

/// The most `sha512` values of one SRI text.
const MAX_VALUES: usize = 16;

/// The `sha512` values of an SRI text (ruling 11): one or more, in the order of the text, with no value twice. As the
/// SRI rule says, bytes match when they match any one value.
#[derive(Clone, PartialEq, Eq)]
pub struct Integrity {
    digests: Vec<[u8; 64]>,
}

impl Integrity {
    /// The `sha512-…` values of `sri` (values of other algorithms beside them are ignored).
    ///
    /// # Errors
    /// `npm_integrity_missing` for no `sha512` value (also `sha1` only), `npm_metadata` for bad base64, a value that is
    /// not 64 bytes, or more than 16 values.
    pub fn parse(sri: &str) -> Result<Integrity, NpmError> {
        // An SRI text is a list of `<algorithm>-<base64>[?<options>]` items split by white space.
        let mut digests: Vec<[u8; 64]> = Vec::new();
        for value in sri.split_ascii_whitespace().filter_map(|item| item.strip_prefix("sha512-")) {
            let value = value.split_once('?').map_or(value, |(base64, _)| base64);
            let bytes = BASE64
                .decode(value.as_bytes())
                .map_err(|_| NpmError::new("npm_metadata", format!("the sha512 value is not base64: \"{}\"", clip(value))))?;
            let digest: [u8; 64] = bytes
                .try_into()
                .map_err(|bytes: Vec<u8>| NpmError::new("npm_metadata", format!("the sha512 value has {} bytes, not 64", bytes.len())))?;
            if !digests.contains(&digest) {
                digests.push(digest);
            }
            if digests.len() > MAX_VALUES {
                return Err(NpmError::new("npm_metadata", format!("the integrity has more than {MAX_VALUES} sha512 values")));
            }
        }
        if digests.is_empty() {
            return Err(NpmError::new("npm_integrity_missing", MISSING));
        }
        Ok(Integrity { digests })
    }

    /// The SHA-512 of `bytes`.
    #[must_use]
    pub fn of_bytes(bytes: &[u8]) -> Integrity {
        Integrity { digests: vec![Sha512::digest(bytes).into()] }
    }

    /// True when the SHA-512 of `bytes` is one of the values (a constant-time compare with each).
    #[must_use]
    pub fn matches(&self, bytes: &[u8]) -> bool {
        let actual: [u8; 64] = Sha512::digest(bytes).into();
        self.digests.iter().fold(subtle::Choice::from(0), |found, digest| found | actual.ct_eq(digest)).into()
    }

    /// The 128 lower-case hex digits of the first value.
    #[must_use]
    pub fn hex(&self) -> String {
        self.hexes().into_iter().next().unwrap_or_default()
    }

    /// The 128 lower-case hex digits of each value, in order. The store files an entry by the value that its bytes
    /// matched, so a keep set of the store trim holds each of them.
    #[must_use]
    pub fn hexes(&self) -> Vec<String> {
        self.digests.iter().map(|digest| data_encoding::HEXLOWER.encode(digest)).collect()
    }

    /// The SRI text: `sha512-<standard base64>` for each value, split by one space.
    #[must_use]
    pub fn to_sri(&self) -> String {
        self.digests.iter().map(|digest| format!("sha512-{}", BASE64.encode(digest))).collect::<Vec<_>>().join(" ")
    }
}

/// The integrity value of a lock row: the `sha512` SRI of a registry tarball, or the `ftree-sha512` value of a git tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowIntegrity {
    /// The value of a registry row.
    Tarball(Integrity),
    /// The value of a git row.
    Tree(TreeIntegrity),
}

impl RowIntegrity {
    /// A text with the prefix `ftree-sha512-` is a tree value; any other text is read by [`Integrity::parse`] unchanged,
    /// as a binary with no git support reads it (so that binary refuses a tree value with `npm_integrity_missing`, R1).
    ///
    /// # Errors
    /// The error of [`TreeIntegrity::parse`] or of [`Integrity::parse`].
    pub fn parse(text: &str) -> Result<RowIntegrity, NpmError> {
        if text.starts_with(TREE_PREFIX) {
            return TreeIntegrity::parse(text).map(RowIntegrity::Tree);
        }
        Integrity::parse(text).map(RowIntegrity::Tarball)
    }

    /// The value of `row`: a git row must hold a tree value, a registry row a tarball value.
    ///
    /// # Errors
    /// `npm_metadata` for a value of the other kind; the error of [`RowIntegrity::parse`].
    pub fn of_row(row: &LockRow) -> Result<RowIntegrity, NpmError> {
        let integrity = RowIntegrity::parse(&row.integrity)?;
        match (&integrity, row.git.is_some()) {
            (RowIntegrity::Tree(_), true) | (RowIntegrity::Tarball(_), false) => Ok(integrity),
            (RowIntegrity::Tarball(_), true) => Err(NpmError::new(
                "npm_metadata",
                format!("the git row {}@{} has a tarball integrity value", clip(&row.name), clip(&row.version)),
            )),
            (RowIntegrity::Tree(_), false) => Err(NpmError::new(
                "npm_metadata",
                format!("the registry row {}@{} has a git tree integrity value", clip(&row.name), clip(&row.version)),
            )),
        }
    }
}

impl std::fmt::Debug for Integrity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let hex = self.hex();
        write!(formatter, "sha512-{}…", hex.get(..12).unwrap_or_default())
    }
}
