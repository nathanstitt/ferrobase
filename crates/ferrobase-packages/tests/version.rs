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
fn a_range_of_white_space_or_separators_only_is_refused() {
    for text in [" ", "\t", "||", " || ", "|| ||"] {
        let error = VersionRange::parse(text).expect_err(text);
        assert_eq!(error, VersionError::Range(text.to_owned()), "{text:?}");
    }
}

#[test]
fn a_range_has_no_outer_white_space_and_no_control_character() {
    for text in [" ^1", "^1 ", "\t^1", "^1.2.3 \n", "^1\u{0}", "^1 ||\u{7f}^2", "\u{1b}*"] {
        let error = VersionRange::parse(text).expect_err(text);
        assert_eq!(error, VersionError::Range(text.to_owned()), "{text:?}");
    }
    // The twin: white space inside a range is part of its syntax.
    assert_eq!(range(">=1.2 <2").as_str(), ">=1.2 <2");
    assert_eq!(range("^1 || ^2").as_str(), "^1 || ^2");
}

#[test]
fn any_version_is_written_with_a_star_only() {
    assert!(range("*").satisfies(&version("9.9.9")));
    for text in ["x", "X", ">=x", "x.x.x", "*.*", "^x", "1.x || x", ">=*"] {
        let error = VersionRange::parse(text).expect_err(text);
        assert_eq!(error, VersionError::AnyVersion(text.to_owned()), "{text:?}");
        assert_eq!(error.code(), "manifest_range");
        assert_eq!(error.to_string(), format!("\"{text}\" means any version; write * for that"));
    }
    // The twins: a range with a number is not "any version", and a pre-release gap does not make it one.
    for text in ["1.x", "^1", ">=0.0.1", "1.2.x || 2.x", "<99999999999.0.0", "<1 || >=2"] {
        range(text);
    }
}

#[test]
fn a_range_that_every_version_satisfies_is_refused_also_when_it_is_written_in_a_less_plain_way() {
    for text in ["x - x", "* - *", "x.1", ">=0.0.0", ">=0", "<=x", "^1 || >=0.0.0", "<1.0.0-rc.1 || >=1.0.0"] {
        let error = VersionRange::parse(text).expect_err(text);
        assert_eq!(error, VersionError::AnyVersion(text.to_owned()), "{text:?}");
    }
}

#[test]
fn a_range_with_an_empty_alternative_is_refused() {
    for text in ["^1 ||", "|| ^1", "^1 || || ^2", "^1 ||  ", "^1 || \t|| ^2"] {
        assert!(matches!(VersionRange::parse(text), Err(VersionError::Range(_))), "{text:?}");
    }
    // The twin.
    range("^1 || ^2");
}

#[test]
fn a_range_with_a_character_that_is_not_ascii_is_refused() {
    for text in [">=1\u{a0}<2", "^1\u{ff11}", "\u{2212}1", "^1 \u{2003}|| ^2", "^1\u{200b}"] {
        assert!(matches!(VersionRange::parse(text), Err(VersionError::Range(_))), "{text:?}");
    }
    range(">=1 <2");
}

#[test]
fn a_range_that_matches_no_version_is_refused_with_that_message() {
    for text in ["<x", "<*", "<x.x", "^1 || <x", "< x", "<0.0.0", ">1 <1", ">x", ">*", ">=2 <1", "^1 || >1 <1"] {
        let error = VersionRange::parse(text).expect_err(text);
        assert_eq!(error, VersionError::NoVersion(text.to_owned()), "{text:?}");
        assert_eq!(error.code(), "manifest_range");
        assert!(error.to_string().contains("matches no version"), "{error}");
    }
    // The twins: a bound with a number, and ranges that look close to the refused ones.
    for text in [
        "<2",
        "<0.0.1",
        ">1 <3",
        ">=1 <1.0.1",
        ">0",
        "^1 || >1 <3",
        "<1 || >=2",
        "1.2.3-rc.1",
        ">=1.0.0-rc.1 <1.0.0",
        ">1.2.3-rc.1 <1.2.3",
        ">1.2.3-alpha <1.2.3-beta",
        ">1.2.3-rc.1 <1.2.3-rc.2",
        // A release lower bound with a pre-release upper bound: npm matches `1.2.4-0` and `1.2.4-alpha`.
        ">1.2.3 <1.2.4-rc.1",
        ">=1.2.3 <1.2.4-rc.1",
    ] {
        range(text);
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
