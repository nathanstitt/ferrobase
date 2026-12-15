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
    /// A range with a bound that no version meets (`<x`).
    #[error("\"{0}\" matches no version")]
    NoVersion(String),
}

impl VersionError {
    /// `manifest_version` for a version, `manifest_range` for a range.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            VersionError::Version(_) | VersionError::BuildMetadata(_) => "manifest_version",
            VersionError::Range(_) | VersionError::AnyVersion(_) | VersionError::NoVersion(_) => "manifest_range",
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
    /// or a control character, has a character that is not ASCII, or has an empty alternative (`^1 ||`); `VersionError::NoVersion`
    /// for a bound that no version meets (`<x`); `VersionError::AnyVersion` for a range that every version satisfies and that
    /// is not written `*`. Whether every version satisfies it is checked by meaning, not by spelling (`x - x`, `x.1`, `>=0`).
    pub fn parse(text: &str) -> Result<VersionRange, VersionError> {
        let refused = || VersionError::Range(text.to_owned());
        let outer_space = text.starts_with(char::is_whitespace) || text.ends_with(char::is_whitespace);
        // `^1 ||` has an empty alternative, which npm reads as `*`.
        let empty_alternative = text.split("||").any(|part| part.trim().is_empty());
        let plain = text.is_ascii() && !text.chars().any(char::is_control);
        if text.len() > MAX_RANGE_BYTES || outer_space || empty_alternative || !plain {
            return Err(refused());
        }
        let parsed = nodejs_semver::Range::parse(text).map_err(|_| refused())?;
        if text.split("||").any(matches_no_version) {
            return Err(VersionError::NoVersion(text.to_owned()));
        }
        if text != "*" && (text.split("||").any(is_wildcard_only) || satisfies_every_version(&parsed, text)) {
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

/// True when `range` (written `text`) holds every version of `release_samples`. Pre-releases are left out on purpose:
/// npm matches a pre-release only for a comparator of the same `major.minor.patch`, so no range holds all of them.
fn satisfies_every_version(range: &nodejs_semver::Range, text: &str) -> bool {
    release_samples(text).iter().filter_map(|sample| nodejs_semver::Version::parse(sample).ok()).all(|version| range.satisfies(&version))
}

/// True when one `||` alternative matches none of a sample of versions: the lowest and the highest version, and the
/// versions at and around each number that the alternative names (`<x`, `>*`, `<0.0.0`, `>1 <1`). The bounds of a range
/// are numbers of its text, so a range of release bounds that matches a version at all matches one of these. With a
/// pre-release bound the sample adds the pre-releases next to each bound and the lowest pre-release `M.m.p-0` of the
/// version of each bound (see `sample_versions`); it is a sample, so a range that only some other pre-release holds is a
/// case that it can miss.
fn matches_no_version(alternative: &str) -> bool {
    if has_strict_wildcard_bound(alternative) {
        return true;
    }
    let Ok(range) = nodejs_semver::Range::parse(alternative) else {
        return false;
    };
    sample_versions(alternative).iter().all(|text| nodejs_semver::Version::parse(text).map_or(true, |version| !range.satisfies(&version)))
}

/// True when a comparator is `<` or `>` (not `<=`, `>=`) with a wildcard (`>x`, `<*`, `> x`). npm reads each as a bound that
/// no version meets, and `nodejs_semver` reads `>x` as every version, so the sample cannot decide it.
fn has_strict_wildcard_bound(alternative: &str) -> bool {
    let mut squeezed = String::with_capacity(alternative.len());
    let mut after_operator = false;
    for c in alternative.chars() {
        if c.is_whitespace() && after_operator {
            continue;
        }
        after_operator = matches!(c, '<' | '>');
        squeezed.push(c);
    }
    squeezed.split_whitespace().any(|comparator| {
        comparator
            .strip_prefix(['<', '>'])
            .is_some_and(|version| !version.is_empty() && version.split('.').all(|part| matches!(part, "*" | "x" | "X")))
    })
}

/// The versions that `matches_no_version` tries: `release_samples`, plus the pre-releases around each bound that the text
/// names. For a bound `1.2.3-rc.1` they are the bound itself and the next pre-releases above it (`1.2.3-rc.1.0`,
/// `1.2.3-rc.1-`); for a release bound `1.2.3` the lowest pre-release `1.2.3-0`. A range with only pre-release bounds
/// (`>1.2.3-rc.1 <1.2.3`) holds one of these.
fn sample_versions(text: &str) -> Vec<String> {
    let mut samples = release_samples(text);
    for part in text.split_whitespace() {
        let bound = part.trim_start_matches(['^', '~', '<', '>', '=', 'v']);
        if nodejs_semver::Version::parse(bound).is_err() {
            continue;
        }
        if let Some((release, _)) = bound.split_once('-') {
            samples.push(format!("{bound}.0"));
            samples.push(format!("{bound}-"));
            // The lowest pre-release of the bound's own version: `>1.2.3 <1.2.4-rc.1` holds `1.2.4-0`.
            samples.push(format!("{release}-0"));
        } else {
            samples.push(format!("{bound}-0"));
        }
        samples.push(bound.to_owned());
    }
    samples
}

/// The release versions that both checks try: the lowest and a huge version, and the versions around each number of the
/// text. A range is "any version" when it holds all of these, so a gap of pre-releases (`<1.0.0-rc.1 || >=1.0.0`) does
/// not count.
fn release_samples(text: &str) -> Vec<String> {
    let mut samples: Vec<String> =
        ["0.0.0", "0.0.1", "0.1.0", "1.0.0", "999999999999.999999999999.999999999999"].map(String::from).to_vec();
    for token in text.split(|c: char| !(c.is_ascii_digit() || c == '.')) {
        let numbers: Vec<u64> = token.split('.').filter_map(|part| part.parse().ok()).collect();
        if numbers.is_empty() {
            continue;
        }
        let at = |index: usize| numbers.get(index).copied().unwrap_or(0);
        let (major, minor, patch) = (at(0), at(1), at(2));
        for (a, b, c) in [
            (major, minor, patch),
            (major, minor, patch.saturating_add(1)),
            (major, minor, patch.saturating_sub(1)),
            (major, minor.saturating_add(1), 0),
            (major, minor.saturating_sub(1), 0),
            (major.saturating_add(1), 0, 0),
            (major.saturating_sub(1), 0, 0),
        ] {
            samples.push(format!("{a}.{b}.{c}"));
        }
    }
    samples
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
