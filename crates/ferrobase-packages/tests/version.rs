//! Versions and ranges of the packages.

use ferrobase_packages::version::{MAX_RANGE_BYTES, MAX_VERSION_BYTES, PackageVersion, VersionError, VersionRange};

fn version(text: &str) -> PackageVersion {
    PackageVersion::parse(text).unwrap_or_else(|error| panic!("{text}: {error}"))
}

fn range(text: &str) -> VersionRange {
    VersionRange::parse(text).unwrap_or_else(|error| panic!("{text}: {error}"))
}

#[test]
fn versions_parse_and_keep_their_text() {
    for text in ["1.4.0", "0.0.1", "2.0.0-beta.1", "10.20.30"] {
        let parsed = version(text);
        assert_eq!(parsed.as_str(), text);
        assert_eq!(parsed.to_string(), text);
    }
    assert!(version("1.4.0") < version("1.10.0"));
    assert!(version("2.0.0-beta.1") < version("2.0.0"));
}

#[test]
fn bad_versions_are_refused() {
    let too_long = format!("1.0.0-{}", "a".repeat(59));
    assert_eq!(too_long.len(), MAX_VERSION_BYTES + 1);
    for text in ["", "1.4", "v1.4.0", " 1.4.0", "1.4.0 ", "01.4.0", "1.4.0-01", too_long.as_str()] {
        let error = PackageVersion::parse(text).expect_err(text);
        assert_eq!(error, VersionError::Version(text.to_owned()), "{text:?}");
        assert_eq!(error.code(), "manifest_version");
    }
    let error = PackageVersion::parse("1.4.0+build.7").expect_err("build metadata");
    assert_eq!(error, VersionError::BuildMetadata("1.4.0+build.7".to_owned()));
    assert_eq!(error.code(), "manifest_version");

    let twin = format!("1.0.0-{}", "a".repeat(58));
    assert_eq!(twin.len(), MAX_VERSION_BYTES);
    assert_eq!(version(&twin).as_str(), twin);
}

#[test]
fn ranges_follow_npm() {
    let cases = [
        ("^1.2", "1.4.0", true),
        ("^1.2", "2.0.0", false),
        ("~1.2.3", "1.2.9", true),
        ("~1.2.3", "1.3.0", false),
        (">=1.2 <2", "1.9.9", true),
        (">=1.2 <2", "2.0.0", false),
        ("1.x", "1.0.5", true),
        ("^1 || ^3", "3.1.0", true),
        ("^1 || ^3", "2.1.0", false),
        ("*", "0.0.1", true),
        (">=0.0.1", "0.0.1", true),
    ];
    for (text, candidate, expected) in cases {
        let parsed = range(text);
        assert_eq!(parsed.as_str(), text);
        assert_eq!(parsed.to_string(), text);
        assert_eq!(parsed.satisfies(&version(candidate)), expected, "{text} with {candidate}");
    }
}

#[test]
fn pre_releases_follow_npm() {
    let cases = [
        ("^1.2.0", "1.3.0-beta.1", false),
        (">=1.3.0-beta.0", "1.3.0-beta.1", true),
        (">=1.3.0-beta.0", "1.4.0-beta.1", false),
        ("*", "1.0.0-rc.1", false),
    ];
    for (text, candidate, expected) in cases {
        assert_eq!(range(text).satisfies(&version(candidate)), expected, "{text} with {candidate}");
    }
}

#[test]
fn bad_ranges_are_refused() {
    let too_long = "1".repeat(MAX_RANGE_BYTES + 1);
    for text in ["", "^^1", "not a range", too_long.as_str()] {
        let error = VersionRange::parse(text).expect_err(text);
        assert_eq!(error, VersionError::Range(text.to_owned()), "{text:?}");
        assert_eq!(error.code(), "manifest_range");
    }
}
