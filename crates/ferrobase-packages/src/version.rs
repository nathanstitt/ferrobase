//! Package versions (SemVer 2.0, no build metadata) and version ranges (npm's syntax and pre-release rule).

use std::cmp::Ordering;
use std::fmt;

/// The longest text of a version, in bytes.
pub const MAX_VERSION_BYTES: usize = 64;
/// The longest text of a range, in bytes.
pub const MAX_RANGE_BYTES: usize = 256;

/// Why a version or a range does not parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum VersionError {
    /// Not a SemVer 2.0 version, or longer than [`MAX_VERSION_BYTES`].
    #[error("\"{0}\" is not a version of the form 1.4.0 or 2.0.0-beta.1")]
    Version(String),
    /// A version with build metadata (`+…`): two versions that differ only in it compare equal (spec 9.1).
    #[error("\"{0}\" has build metadata (+...); a package version cannot have it")]
    BuildMetadata(String),
    /// Not a range of npm's syntax, or longer than [`MAX_RANGE_BYTES`].
    #[error("\"{0}\" is not a version range of npm's syntax (^1.2, ~1.2.3, >=1.2 <2, 1.x, a || b)")]
    Range(String),
    /// A range that means "any version" and is not written `*` (`x`, `>=x`, `1.x || x`).
    #[error("\"{0}\" means any version; write * for that")]
    AnyVersion(String),
}

impl VersionError {
    /// `manifest_version` for a version, `manifest_range` for a range.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            VersionError::Version(_) | VersionError::BuildMetadata(_) => "manifest_version",
            VersionError::Range(_) | VersionError::AnyVersion(_) => "manifest_range",
        }
    }
}

/// A package version: SemVer 2.0 with no build metadata. It keeps its text as written.
#[derive(Debug, Clone)]
pub struct PackageVersion {
    text: String,
    parsed: nodejs_semver::Version,
}

impl PackageVersion {
    /// Parses `text`.
    ///
    /// # Errors
    /// `VersionError::Version`, `VersionError::BuildMetadata`.
    pub fn parse(text: &str) -> Result<PackageVersion, VersionError> {
        let refused = || VersionError::Version(text.to_owned());
        if text.len() > MAX_VERSION_BYTES {
            return Err(refused());
        }
        // `nodejs_semver` also reads `v1.4.0`, `01.4.0` and ` 1.4.0` as versions (as node-semver does); a manifest
        // names a version exactly, so the grammar of SemVer 2.0 is checked first.
        let (core_and_pre, build) = match text.split_once('+') {
            Some((head, tail)) => (head, Some(tail)),
            None => (text, None),
        };
        if !is_semver_core_and_pre(core_and_pre) {
            return Err(refused());
        }
        if build.is_some() {
            return Err(VersionError::BuildMetadata(text.to_owned()));
        }
        let parsed = nodejs_semver::Version::parse(text).map_err(|_| refused())?;
        Ok(PackageVersion { text: text.to_owned(), parsed })
    }

    /// The text as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }
}

/// `MAJOR.MINOR.PATCH` with an optional `-pre.release`, by SemVer 2.0 (no leading zero in a number).
fn is_semver_core_and_pre(text: &str) -> bool {
    let (core, pre) = match text.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (text, None),
    };
    let mut numbers = core.split('.');
    let core_ok = (0..3).all(|_| numbers.next().is_some_and(is_numeric_identifier)) && numbers.next().is_none();
    core_ok && pre.is_none_or(|pre| pre.split('.').all(is_pre_release_identifier))
}

fn is_numeric_identifier(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()) && (text == "0" || !text.starts_with('0'))
}

fn is_pre_release_identifier(text: &str) -> bool {
    let all_digits = text.bytes().all(|byte| byte.is_ascii_digit());
    if all_digits {
        return is_numeric_identifier(text);
    }
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

impl PartialEq for PackageVersion {
    fn eq(&self, other: &Self) -> bool {
        self.parsed == other.parsed
    }
}

impl Eq for PackageVersion {}

impl PartialOrd for PackageVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for PackageVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.parsed.cmp(&other.parsed)
    }
}

impl fmt::Display for PackageVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// A version range with npm's syntax and npm's pre-release rule. It keeps its text as written.
#[derive(Debug, Clone)]
pub struct VersionRange {
    text: String,
    parsed: nodejs_semver::Range,
}

impl VersionRange {
    /// Parses `text`.
    ///
    /// # Errors
    /// `VersionError::Range` for a text that is not a range, is empty or only white space or `||`, has white space at an end
    /// or a control character; `VersionError::AnyVersion` for "any version" written other than `*`.
    pub fn parse(text: &str) -> Result<VersionRange, VersionError> {
        let refused = || VersionError::Range(text.to_owned());
        let outer_space = text.starts_with(char::is_whitespace) || text.ends_with(char::is_whitespace);
        let no_alternative = text.split("||").all(|part| part.trim().is_empty());
        if text.len() > MAX_RANGE_BYTES || outer_space || no_alternative || text.chars().any(char::is_control) {
            return Err(refused());
        }
        let parsed = nodejs_semver::Range::parse(text).map_err(|_| refused())?;
        // A manifest writes `*` when it means any version, as it does for the empty text.
        if text != "*" && text.split("||").any(is_wildcard_only) {
            return Err(VersionError::AnyVersion(text.to_owned()));
        }
        Ok(VersionRange { text: text.to_owned(), parsed })
    }

    /// True when `version` is in the range (a pre-release only when the range names a pre-release of the same
    /// `major.minor.patch`).
    #[must_use]
    pub fn satisfies(&self, version: &PackageVersion) -> bool {
        self.parsed.satisfies(&version.parsed)
    }

    /// The text as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }
}

/// True when each comparator of one `||` alternative is a wildcard (`*`, `x`, `X`, `x.x`), with or without an operator.
fn is_wildcard_only(alternative: &str) -> bool {
    let mut comparators = alternative.split_whitespace().peekable();
    comparators.peek().is_some()
        && comparators.all(|comparator| {
            let version = comparator.trim_start_matches(['<', '>', '=', '^', '~']);
            !version.is_empty() && version.split('.').all(|part| matches!(part, "*" | "x" | "X"))
        })
}

impl fmt::Display for VersionRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}
