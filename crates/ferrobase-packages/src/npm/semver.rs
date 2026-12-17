//! Versions and ranges of the registry, in npm's loose syntax.

use std::cmp::Ordering;

use super::{NpmError, clip};
use crate::version::PackageVersion;

/// The longest version of the registry, in bytes.
const MAX_VERSION_BYTES: usize = 256;
/// The longest loose range, in bytes.
const MAX_RANGE_BYTES: usize = 1024;

/// A version of the registry (npm's loose form as `nodejs-semver` reads it; build metadata kept in the text).
#[derive(Debug, Clone)]
pub struct NpmVersion {
    text: String,
    parsed: nodejs_semver::Version,
}

impl NpmVersion {
    /// Parses `text`.
    ///
    /// # Errors
    /// `npm_version`.
    pub fn parse(text: &str) -> Result<NpmVersion, NpmError> {
        let refused = || NpmError::new("npm_version", format!("\"{}\" is not a version", clip(text)));
        if text.len() > MAX_VERSION_BYTES {
            return Err(refused());
        }
        let parsed = nodejs_semver::Version::parse(text).map_err(|_| refused())?;
        Ok(NpmVersion { text: text.to_owned(), parsed })
    }

    /// The text as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// True for a version with a pre-release part.
    #[must_use]
    pub fn is_pre_release(&self) -> bool {
        self.parsed.is_prerelease()
    }

    /// The strict form for a Ferrobase package, or `None`.
    #[must_use]
    pub fn package_version(&self) -> Option<PackageVersion> {
        PackageVersion::parse(&self.text).ok()
    }
}

impl PartialEq for NpmVersion {
    fn eq(&self, other: &Self) -> bool {
        self.parsed == other.parsed
    }
}

impl Eq for NpmVersion {}

impl PartialOrd for NpmVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for NpmVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.parsed.cmp(&other.parsed)
    }
}

/// A range of a dependency (npm's loose syntax; `""` is `*`).
#[derive(Debug, Clone)]
pub struct NpmRange {
    text: String,
    parsed: nodejs_semver::Range,
}

impl NpmRange {
    /// Parses `text`.
    ///
    /// # Errors
    /// `npm_range`.
    pub fn parse(text: &str) -> Result<NpmRange, NpmError> {
        let refused = || NpmError::new("npm_range", format!("\"{}\" is not a version range", clip(text)));
        if text.len() > MAX_RANGE_BYTES {
            return Err(refused());
        }
        let parsed = nodejs_semver::Range::parse(text).map_err(|_| refused())?;
        Ok(NpmRange { text: text.to_owned(), parsed })
    }

    /// True when `version` is in the range.
    #[must_use]
    pub fn satisfies(&self, version: &NpmVersion) -> bool {
        self.parsed.satisfies(&version.parsed)
    }

    /// The text as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }
}
