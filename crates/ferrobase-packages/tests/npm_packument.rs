//! Tests of the packument and the pick of a version (plan 4g, Task 5).

use std::fmt::Write as _;

use ferrobase_packages::npm::{NpmName, NpmRange, Packument, Platform, Request};

const INTEGRITY: &str = "sha512-z4PhNX7vuL3xVChQ1m2AB9Yg5AULVxXcg/SpIdNs6c5H0NE8XYXysP+DGNKHfuwvY7kxvUdBeoGlODJ6+SfaPg==";

fn crm() -> NpmName {
    NpmName::parse("crm").expect("name")
}

fn parse(text: &str) -> Packument {
    Packument::parse(text.as_bytes(), &crm()).expect("parse")
}

fn code(text: &[u8]) -> &'static str {
    Packument::parse(text, &crm()).expect_err("refused").code
}

fn range(text: &str) -> Request {
    Request::Range(NpmRange::parse(text).expect("range"))
}

fn tag(text: &str) -> Request {
    Request::Tag(text.to_owned())
}

/// The version text that `request` picks.
fn picked(packument: &Packument, request: &Request) -> Option<String> {
    packument.pick(request).map(|meta| meta.version.as_str().to_owned())
}

/// A packument with a version in each of `versions` (`<version>` or `<version> deprecated`) and the tag `latest`.
fn with_versions(versions: &[&str], latest: &str) -> Packument {
    let mut entries = Vec::new();
    for item in versions {
        let (version, deprecated) = match item.strip_suffix(" deprecated") {
            Some(version) => (version, ", \"deprecated\": \"old\""),
            None => (*item, ""),
        };
        entries.push(format!(
            "\"{version}\": {{\"name\": \"crm\", \"version\": \"{version}\"{deprecated}, \"dist\": {{\"tarball\": \"http://r/crm-{version}.tgz\"}}}}"
        ));
    }
    parse(&format!("{{\"name\": \"crm\", \"dist-tags\": {{\"latest\": \"{latest}\"}}, \"versions\": {{{}}}}}", entries.join(",")))
}

const FIELDS: &str = r#"{
  "name": "crm",
  "dist-tags": {"latest": "1.1.0", "next": "2.0.0"},
  "versions": {
    "1.0.0": {
      "name": "crm", "version": "1.0.0",
      "dist": {"tarball": "http://r/crm-1.0.0.tgz", "shasum": "abc123"}
    },
    "1.1.0": {
      "name": "crm", "version": "1.1.0",
      "dependencies": {"debug": "^4", "ms": "2.1.0"},
      "optionalDependencies": {"fsevents": "^2"},
      "peerDependencies": {"react": "^18", "left": "*"},
      "peerDependenciesMeta": {"react": {"optional": true}, "left": {"optional": false}, "extra": {"optional": true}},
      "bundleDependencies": true,
      "os": ["!win32"], "cpu": ["x64", "arm64"], "libc": ["glibc"],
      "deprecated": "use x",
      "hasInstallScript": true,
      "dist": {"tarball": "http://r/crm-1.1.0.tgz", "integrity": "INTEGRITY", "shasum": "def456"}
    },
    "not-a-version": {
      "name": "crm", "version": "not-a-version",
      "dist": {"tarball": "http://r/x.tgz"}
    }
  }
}"#;

#[test]
fn the_fields_are_read() {
    let packument = parse(&FIELDS.replace("INTEGRITY", INTEGRITY));
    assert_eq!(packument.name.as_str(), "crm");
    assert_eq!(packument.dist_tags.get("latest").map(String::as_str), Some("1.1.0"));
    assert_eq!(packument.dist_tags.get("next").map(String::as_str), Some("2.0.0"));
    assert_eq!(packument.versions.keys().map(String::as_str).collect::<Vec<_>>(), ["1.0.0", "1.1.0"]);

    let plain = packument.versions.get("1.0.0").expect("1.0.0");
    assert!(plain.dependencies.is_empty() && plain.bundled.is_empty() && plain.os.is_empty());
    assert!(!plain.deprecated && !plain.has_install_script);
    assert_eq!(plain.integrity, None);
    assert_eq!(plain.shasum.as_deref(), Some("abc123"));
    assert_eq!(plain.tarball, "http://r/crm-1.0.0.tgz");

    let full = packument.versions.get("1.1.0").expect("1.1.0");
    assert_eq!(full.version.as_str(), "1.1.0");
    let pairs = |map: &std::collections::BTreeMap<String, String>| -> Vec<(String, String)> {
        map.iter().map(|(name, range)| (name.clone(), range.clone())).collect()
    };
    assert_eq!(pairs(&full.dependencies), [("debug".to_owned(), "^4".to_owned()), ("ms".to_owned(), "2.1.0".to_owned())]);
    assert_eq!(pairs(&full.optional_dependencies), [("fsevents".to_owned(), "^2".to_owned())]);
    // A name only in `peerDependenciesMeta` is an optional peer with the range `*`.
    assert_eq!(
        pairs(&full.peer_dependencies),
        [("extra".to_owned(), "*".to_owned()), ("left".to_owned(), "*".to_owned()), ("react".to_owned(), "^18".to_owned())]
    );
    assert_eq!(full.optional_peers.iter().map(String::as_str).collect::<Vec<_>>(), ["extra", "react"]);
    // `bundleDependencies: true` bundles each name of `dependencies`.
    assert_eq!(full.bundled.iter().map(String::as_str).collect::<Vec<_>>(), ["debug", "ms"]);
    assert_eq!(full.os, ["!win32"]);
    assert_eq!(full.cpu, ["x64", "arm64"]);
    assert_eq!(full.libc, ["glibc"]);
    assert!(full.deprecated && full.has_install_script);
    assert_eq!(full.tarball, "http://r/crm-1.1.0.tgz");
    assert_eq!(full.integrity.as_deref(), Some(INTEGRITY));
    assert_eq!(full.shasum.as_deref(), Some("def456"));
}

#[test]
fn bundled_names_come_from_a_list_in_either_spelling() {
    let text = |key: &str| {
        format!(
            "{{\"name\": \"crm\", \"versions\": {{\"1.0.0\": {{\"version\": \"1.0.0\", \"dependencies\": {{\"a\": \"1\", \"b\": \"1\"}}, \
             \"{key}\": [\"b\"], \"dist\": {{\"tarball\": \"t\"}}}}}}}}"
        )
    };
    for key in ["bundleDependencies", "bundledDependencies"] {
        let packument = parse(&text(key));
        let meta = packument.versions.get("1.0.0").expect("1.0.0");
        assert_eq!(meta.bundled.iter().map(String::as_str).collect::<Vec<_>>(), ["b"], "{key}");
    }
}

#[test]
fn a_version_that_differs_from_its_key_is_skipped() {
    let packument = parse(
        r#"{"name": "crm", "versions": {
            "1.0.0": {"version": "1.0.1", "dist": {"tarball": "t"}},
            "1.2.0": {"version": "1.2.0", "dist": {"tarball": "t"}}}}"#,
    );
    assert_eq!(packument.versions.keys().map(String::as_str).collect::<Vec<_>>(), ["1.2.0"]);
}

#[test]
fn the_pick_follows_npm() {
    let versions = ["1.0.0", "1.1.0", "1.2.0 deprecated", "2.0.0-beta.1"];
    let latest_is_1_1 = with_versions(&versions, "1.1.0");
    // `latest` satisfies the range, so `latest` wins over the higher 1.2.0.
    assert_eq!(picked(&latest_is_1_1, &range("^1")).as_deref(), Some("1.1.0"));
    assert_eq!(picked(&latest_is_1_1, &tag("latest")).as_deref(), Some("1.1.0"));
    assert_eq!(picked(&latest_is_1_1, &tag("next")), None);

    let latest_is_1_0 = with_versions(&versions, "1.0.0");
    // `latest` does not satisfy `^1.1`: the highest version that is not deprecated.
    assert_eq!(picked(&latest_is_1_0, &range("^1.1")).as_deref(), Some("1.1.0"));
    // Only a deprecated version satisfies `^1.2`.
    assert_eq!(picked(&latest_is_1_0, &range("^1.2")).as_deref(), Some("1.2.0"));
    // A pre-release is picked when the range names a pre-release of the same major.minor.patch.
    assert_eq!(picked(&latest_is_1_0, &range("^2.0.0-beta.0")).as_deref(), Some("2.0.0-beta.1"));
    assert_eq!(picked(&latest_is_1_0, &range("^2")), None);
    // `latest` satisfies `*` too, and the pre-release is not picked.
    assert_eq!(picked(&latest_is_1_0, &range("*")).as_deref(), Some("1.0.0"));
}

#[test]
fn a_tag_that_names_a_missing_version_picks_nothing() {
    let packument = with_versions(&["1.0.0"], "9.9.9");
    assert_eq!(picked(&packument, &tag("latest")), None);
    assert_eq!(picked(&packument, &range("^1")).as_deref(), Some("1.0.0"));
}

#[test]
fn the_candidates_are_in_the_order_of_the_pick() {
    let packument = with_versions(&["1.0.0", "1.1.0", "1.2.0 deprecated", "1.3.0", "2.0.0-beta.1"], "1.1.0");
    let order = |range: Option<&NpmRange>| -> Vec<String> {
        packument.candidates(range).iter().map(|meta| meta.version.as_str().to_owned()).collect()
    };
    let caret = NpmRange::parse("^1").expect("range");
    // `latest` first, then the highest that is not deprecated, then the deprecated ones.
    assert_eq!(order(Some(&caret)), ["1.1.0", "1.3.0", "1.0.0", "1.2.0"]);
    let beta = NpmRange::parse("^2.0.0-beta.0").expect("range");
    assert_eq!(order(Some(&beta)), ["2.0.0-beta.1"]);
    // No range is `*`: no pre-release.
    assert_eq!(order(None), ["1.1.0", "1.3.0", "1.0.0", "1.2.0"]);
}

#[test]
fn a_wrong_name_is_metadata() {
    assert_eq!(code(br#"{"name": "other", "versions": {}}"#), "npm_metadata");
    assert_eq!(code(br#"{"versions": {}}"#), "npm_metadata");
    assert_eq!(code(b"not json"), "npm_metadata");
    assert_eq!(code(br#"{"name": "crm", "versions": []}"#), "npm_metadata");
    assert_eq!(code(br#"{"name": "crm", "dist-tags": []}"#), "npm_metadata");
}

#[test]
fn more_than_ten_thousand_versions_are_too_large() {
    let build = |count: usize| {
        let mut text = String::from("{\"name\": \"crm\", \"versions\": {");
        for index in 0..count {
            if index > 0 {
                text.push(',');
            }
            write!(text, "\"1.0.{index}\": {{\"version\": \"1.0.{index}\", \"dist\": {{\"tarball\": \"t\"}}}}").expect("write");
        }
        text.push_str("}}");
        text
    };
    assert_eq!(code(build(10_001).as_bytes()), "npm_too_large");
    assert_eq!(parse(&build(10_000)).versions.len(), 10_000);
}

fn platform(os: &str, cpu: &str, libc: Option<&str>) -> Platform {
    Platform { os: os.to_owned(), cpu: cpu.to_owned(), libc: libc.map(str::to_owned) }
}

fn meta_with(field: &str, list: &str) -> ferrobase_packages::npm::VersionMeta {
    let text = format!(
        "{{\"name\": \"crm\", \"versions\": {{\"1.0.0\": {{\"version\": \"1.0.0\", \"{field}\": {list}, \"dist\": {{\"tarball\": \"t\"}}}}}}}}"
    );
    parse(&text).versions.remove("1.0.0").expect("1.0.0")
}

#[test]
fn the_platform_rule() {
    let linux = platform("linux", "x64", Some("glibc"));
    let darwin = platform("darwin", "arm64", None);
    let only_linux = meta_with("os", r#"["linux"]"#);
    assert!(linux.matches(&only_linux));
    assert!(!darwin.matches(&only_linux));
    let not_windows = meta_with("os", r#"["!win32"]"#);
    assert!(linux.matches(&not_windows) && darwin.matches(&not_windows));
    let not_linux = meta_with("os", r#"["!linux"]"#);
    assert!(!linux.matches(&not_linux) && darwin.matches(&not_linux));
    assert!(linux.matches(&meta_with("cpu", "[]")) && darwin.matches(&meta_with("cpu", "[]")));
    let arm = meta_with("cpu", r#"["arm64"]"#);
    assert!(!linux.matches(&arm) && darwin.matches(&arm));
    let musl = meta_with("libc", r#"["musl"]"#);
    assert!(!linux.matches(&musl));
    assert!(linux.matches(&meta_with("libc", r#"["glibc"]"#)));
    assert!(linux.matches(&meta_with("os", r#"["linux", "darwin"]"#)));
}

#[test]
fn the_platform_of_the_process_has_npm_names() {
    let current = Platform::current();
    assert!(!current.os.is_empty() && !current.cpu.is_empty());
    assert!(!["macos", "windows", "x86_64", "aarch64"].contains(&current.os.as_str()));
    assert!(!["x86_64", "aarch64"].contains(&current.cpu.as_str()));
}

#[test]
fn sha1_only_names_the_package() {
    let packument = parse(
        r#"{"name": "crm", "versions": {
            "1.0.0": {"version": "1.0.0", "dist": {"tarball": "t", "shasum": "abc"}},
            "1.1.0": {"version": "1.1.0", "dist": {"tarball": "t", "integrity": "sha1-AAAA"}}}}"#,
    );
    for version in ["1.0.0", "1.1.0"] {
        let error = packument.versions.get(version).expect("version").integrity(&crm()).expect_err("refused");
        assert_eq!(error.code, "npm_integrity_missing");
        assert!(error.message.contains("crm") && error.message.contains(version) && error.message.contains("sha512"), "{error}");
    }
    let packument = parse(&FIELDS.replace("INTEGRITY", INTEGRITY));
    let integrity = packument.versions.get("1.1.0").expect("1.1.0").integrity(&crm()).expect("integrity");
    assert_eq!(integrity.to_sri(), INTEGRITY);
}

#[test]
fn a_bad_entry_is_skipped_and_the_rest_works() {
    let packument = parse(
        r#"{"name": "crm", "dist-tags": {"latest": "1.1.0"}, "versions": {
            "0.1.0": {"version": "0.1.0", "dependencies": ["a"], "dist": {"tarball": "t"}},
            "0.2.0": {"version": "0.2.0", "dist": {}},
            "0.3.0": {"version": "0.3.0"},
            "0.4.0": {"version": "0.4.0", "deprecated": {"x": 1}, "dist": {"tarball": "t"}},
            "0.5.0": "text",
            "1.0.0": {"version": "1.0.0", "dist": {"tarball": "t"}},
            "1.1.0": {"version": "1.1.0", "dist": {"tarball": "t"}}}}"#,
    );
    assert_eq!(packument.versions.keys().map(String::as_str).collect::<Vec<_>>(), ["1.0.0", "1.1.0"]);
    assert_eq!(picked(&packument, &range("<1")), None);
    assert_eq!(picked(&packument, &range("^1")).as_deref(), Some("1.1.0"));
}

#[test]
fn any_matches_every_platform() {
    let any_os = meta_with("os", r#"["any"]"#);
    let any_cpu = meta_with("cpu", r#"["any"]"#);
    assert!(platform("linux", "x64", Some("musl")).matches(&any_os));
    assert!(platform("darwin", "arm64", None).matches(&any_cpu));
}

#[test]
fn the_platform_names_that_match() {
    let darwin = platform("darwin", "arm64", None);
    assert!(darwin.matches(&meta_with("os", r#"["darwin"]"#)));
    assert!(darwin.matches(&meta_with("cpu", r#"["arm64"]"#)));
    assert!(platform("linux", "x64", Some("musl")).matches(&meta_with("libc", r#"["musl"]"#)));
    assert!(platform("linux", "x64", None).matches(&meta_with("libc", r#"["musl"]"#)));
}

#[test]
fn star_takes_a_pre_release_latest() {
    let packument = with_versions(&["1.0.0", "2.0.0-beta.1"], "2.0.0-beta.1");
    for text in ["*", "", "x"] {
        assert_eq!(picked(&packument, &range(text)).as_deref(), Some("2.0.0-beta.1"), "{text:?}");
    }
    assert_eq!(picked(&packument, &range("^1")).as_deref(), Some("1.0.0"));
    let only_pre = with_versions(&["2.0.0-beta.1"], "2.0.0-beta.1");
    assert_eq!(picked(&only_pre, &range("*")).as_deref(), Some("2.0.0-beta.1"));
    assert_eq!(only_pre.candidates(None).len(), 1);
}

#[test]
fn a_deprecated_latest_that_fits_is_picked() {
    let packument = with_versions(&["1.0.0", "1.1.0 deprecated"], "1.1.0");
    assert_eq!(picked(&packument, &range("^1")).as_deref(), Some("1.1.0"));
}

#[test]
fn only_an_unsupported_hash_is_missing() {
    let sha256 = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
    let text = format!(
        r#"{{"name": "crm", "versions": {{
            "1.0.0": {{"version": "1.0.0", "dist": {{"tarball": "t", "integrity": "{sha256}"}}}},
            "1.1.0": {{"version": "1.1.0", "dist": {{"tarball": "t", "integrity": "sha1-AAAA {INTEGRITY}"}}}}}}}}"#
    );
    let packument = parse(&text);
    let error = packument.versions.get("1.0.0").expect("1.0.0").integrity(&crm()).expect_err("refused");
    assert_eq!(error.code, "npm_integrity_missing");
    let both = packument.versions.get("1.1.0").expect("1.1.0").integrity(&crm()).expect("integrity");
    assert_eq!(both.to_sri(), INTEGRITY);
}
