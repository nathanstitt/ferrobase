//! Tests of npm names, versions, ranges and specs (plan 4g, Task 1).

use ferrobase_packages::npm::{DepSpec, InstallSpec, NpmName, NpmRange, NpmVersion, Request, parse_scope};

fn name(text: &str) -> Option<NpmName> {
    NpmName::parse(text).ok()
}

fn name_code(text: &str) -> Option<&'static str> {
    NpmName::parse(text).err().map(|error| error.code)
}

fn version(text: &str) -> Option<NpmVersion> {
    NpmVersion::parse(text).ok()
}

fn range(text: &str) -> Option<NpmRange> {
    NpmRange::parse(text).ok()
}

fn is_range(request: &Request, text: &str) -> bool {
    matches!(request, Request::Range(range) if range.as_str() == text)
}

fn is_tag(request: &Request, text: &str) -> bool {
    matches!(request, Request::Tag(tag) if tag == text)
}

#[test]
fn names_that_are_paths_are_refused() {
    for good in [
        "debug",
        "@acme/ferrobase-crm",
        "JSONStream",
        "lodash.merge",
        "@types/node",
        "a..b",
        "@scope/_x",
        "@scope/.x",
        "@_s/x",
        "@scope/node_modules",
        "@scope/favicon.ico",
    ] {
        assert_eq!(name(good).map(|parsed| parsed.as_str().to_owned()), Some(good.to_owned()), "{good} must pass");
    }
    assert_eq!(name_code(&"a".repeat(214)), None, "214 bytes pass");
    let long = "a".repeat(215);
    let bad = [
        "",
        "..",
        ".",
        ".hidden",
        "_private",
        "a/b",
        "@acme",
        "@acme/",
        "@/x",
        "@acme/../x",
        "@acme/..",
        "@acme/.",
        "@../x",
        "a%2fb",
        "a b",
        "a\nb",
        "node_modules",
        "Node_Modules",
        "favicon.ico",
        long.as_str(),
        "ä",
    ];
    for text in bad {
        assert_eq!(name_code(text), Some("npm_name"), "{text:?} must be refused");
    }

    let scoped = name("@acme/crm");
    assert!(scoped.is_some());
    let Some(scoped) = scoped else { return };
    assert_eq!(scoped.path_parts(), vec!["@acme", "crm"]);
    assert_eq!(scoped.url_part(), "@acme%2fcrm");
    assert_eq!(scoped.dir_part(), "@acme+crm");
    assert_eq!(scoped.scope(), Some("@acme"));
    let plain = name("debug");
    assert!(plain.is_some());
    let Some(plain) = plain else { return };
    assert_eq!(plain.path_parts(), vec!["debug"]);
    assert_eq!(plain.url_part(), "debug");
    assert_eq!(plain.dir_part(), "debug");
    assert_eq!(plain.scope(), None);

    assert_eq!(parse_scope("@acme"), Ok("@acme".to_owned()));
    assert_eq!(parse_scope("@_s"), Ok("@_s".to_owned()));
    for text in ["acme", "@", "@a/b", "@..", "@.", ""] {
        assert_eq!(parse_scope(text).err().map(|error| error.code), Some("npm_name"), "{text:?}");
    }
}

#[test]
fn names_that_differ_only_in_case_share_a_case_key() {
    let upper = name("JSONStream");
    let lower = name("jsonstream");
    assert!(upper.is_some() && lower.is_some());
    let (Some(upper), Some(lower)) = (upper, lower) else { return };
    assert_ne!(upper, lower);
    assert_ne!(upper.dir_part(), lower.dir_part());
    assert_eq!(upper.case_key(), lower.case_key());
    let scoped = name("@Acme/CRM");
    let folded = name("@acme/crm");
    assert!(scoped.is_some() && folded.is_some());
    let (Some(scoped), Some(folded)) = (scoped, folded) else { return };
    assert_eq!(scoped.case_key(), folded.case_key());
    assert_eq!(folded.case_key(), "@acme+crm");
    assert_ne!(upper.case_key(), folded.case_key());
}

/// (range, version, satisfied)
const RANGE_CASES: &[(&str, &str, bool)] = &[
    ("^1.2", "1.9.0", true),
    ("^1.2", "2.0.0", false),
    ("", "9.9.9", true),
    ("*", "1.2.3", true),
    ("*", "1.0.0-beta.1", false),
    (">=0", "0.0.1", true),
    ("x", "3.4.5", true),
    ("X", "3.4.5", true),
    ("1.x", "1.9.9", true),
    ("1.x", "2.0.0", false),
    ("1.2.x", "1.2.9", true),
    ("1.2.x", "1.3.0", false),
    ("~1.2", "1.2.9", true),
    ("~1.2", "1.3.0", false),
    ("^0.2.3", "0.2.9", true),
    ("^0.2.3", "0.3.0", false),
    ("^0.0.3", "0.0.3", true),
    ("^0.0.3", "0.0.4", false),
    (">=1 <2", "1.5.0", true),
    (">=1 <2", "2.0.0", false),
    (">= 1.2.3", "1.2.3", true),
    (">= 1.2.3", "1.2.2", false),
    ("<2.0.0-0", "1.9.9", true),
    ("<2.0.0-0", "2.0.0", false),
    ("=1.2.3", "1.2.3", true),
    ("=1.2.3", "1.2.4", false),
    ("1.2.3", "1.2.3", true),
    ("1.2.3", "1.2.4", false),
    ("v1.2.3", "1.2.3", true),
    ("1.2.3 - 2.0.0", "2.0.0", true),
    ("1.2.3 - 2.0.0", "2.0.1", false),
    ("1.2.3 - 2", "2.9.9", true),
    ("1.2.3 - 2", "3.0.0", false),
    ("^1 || ^2", "2.5.0", true),
    ("^1 || ^2", "3.0.0", false),
    ("2.x || 3.x", "3.1.0", true),
    ("2.x||3.x", "3.1.0", true),
    ("2.x||3.x", "4.0.0", false),
    ("^1.0.0-beta.2", "1.0.0-beta.3", true),
    ("^1.0.0-beta.2", "1.0.0-beta.1", false),
    ("^1.0.0-beta.2", "1.0.0", true),
    ("^1.0.0-beta.2", "1.1.0-beta.1", false),
    ("^1.2.0", "1.5.0-beta.1", false),
    ("~1.2.3-beta.1", "1.2.3-beta.2", true),
    ("~1.2.3-beta.1", "1.2.4-beta.1", false),
    (">=0.10.0 <1.0.0-0", "0.12.0", true),
    (">=0.10.0 <1.0.0-0", "1.0.0", false),
    (" ^1 ", "1.5.0", true),
    ("^1 ||", "7.0.0", true),
];

#[test]
fn loose_ranges_and_versions() {
    for (text, candidate, expected) in RANGE_CASES {
        let parsed = range(text);
        let candidate_version = version(candidate);
        assert!(parsed.is_some(), "{text:?} must parse");
        assert!(candidate_version.is_some(), "{candidate} must parse");
        let (Some(parsed), Some(candidate_version)) = (parsed, candidate_version) else { return };
        assert_eq!(parsed.as_str(), *text, "the text is kept as written");
        assert_eq!(parsed.satisfies(&candidate_version), *expected, "{text:?} against {candidate}");
    }

    let built = version("1.2.3+build.5");
    assert!(built.is_some());
    let Some(built) = built else { return };
    assert_eq!(built.as_str(), "1.2.3+build.5");
    assert!(built.package_version().is_none());
    let plain = version("1.2.3");
    let beta = version("1.5.0-beta.1");
    let nine = version("9.9.9");
    assert!(plain.is_some() && beta.is_some() && nine.is_some());
    let (Some(plain), Some(beta), Some(nine)) = (plain, beta, nine) else { return };
    assert!(plain.package_version().is_some());
    assert_eq!(built, plain, "equal by the parsed value");
    assert!(plain < nine);
    assert!(beta.is_pre_release());
    assert!(!nine.is_pre_release());

    assert_eq!(NpmVersion::parse("not a version").err().map(|error| error.code), Some("npm_version"));
    assert_eq!(NpmRange::parse(">>1").err().map(|error| error.code), Some("npm_range"));
}

#[test]
fn limits_of_versions_and_ranges() {
    let at_limit = format!("^1{}", " ".repeat(1022));
    let over = format!("^1{}", " ".repeat(1023));
    assert_eq!(at_limit.len(), 1024);
    assert!(range(&at_limit).is_some(), "1024 bytes pass");
    assert_eq!(NpmRange::parse(&over).err().map(|error| error.code), Some("npm_range"), "1025 bytes are refused");

    let version_at_limit = format!("1.2.3-{}", "a".repeat(250));
    let version_over = format!("1.2.3-{}", "a".repeat(251));
    assert_eq!(version_at_limit.len(), 256);
    assert!(version(&version_at_limit).is_some(), "256 bytes pass");
    assert_eq!(NpmVersion::parse(&version_over).err().map(|error| error.code), Some("npm_version"));
}

#[test]
fn unsupported_specs_name_their_kind() {
    let cases = [
        ("workspace:*", "workspace"),
        ("file:../x", "file"),
        ("link:../x", "link"),
        ("./x", "file"),
        ("../x", "file"),
        ("/abs/x", "file"),
        ("~/dir", "file"),
        ("https://h/x.tgz", "url"),
        ("HTTP://h/x.tgz", "url"),
        ("catalog:", "catalog"),
        ("jsr:@s/x", "jsr"),
        ("npm:a@npm:b@1", "alias of alias"),
        ("npm:npm:b", "alias of alias"),
    ];
    for (text, kind) in cases {
        let error = DepSpec::parse(text).err();
        assert!(error.is_some(), "{text} must be refused");
        let Some(error) = error else { continue };
        assert_eq!(error.code, "npm_spec_unsupported", "{text}");
        assert!(error.message.contains(kind), "{text}: {} must name {kind}", error.message);
    }
    // The git forms that Ferrobase reads are git specs (lane git, Task 7); the others are `git_spec_unsupported`.
    for text in ["u/r", "u/r#v1", "github:u/r", "GitHub:u/r", "gitlab:u/r", "bitbucket:u/r", "git+https://h/o/r.git"] {
        assert!(matches!(DepSpec::parse(text), Ok(DepSpec::Git(_))), "{text} is a git spec: {:?}", DepSpec::parse(text));
    }
    // A git URL of one path part is no repo path.
    assert_eq!(DepSpec::parse("git+https://h/r.git").err().map(|error| error.code), Some("git_spec"));
    for text in ["git://h/r.git", "ssh://h/r.git", "git@h:r.git", "gist:abc", "git+ssh://h/r.git"] {
        assert_eq!(DepSpec::parse(text).err().map(|error| error.code), Some("git_spec_unsupported"), "{text}");
    }
    assert!(matches!(DepSpec::parse("latest"), Ok(DepSpec::Tag(tag)) if tag == "latest"));
    assert!(matches!(DepSpec::parse("^1"), Ok(DepSpec::Range(_))));
    for text in ["x", "X", "*", ""] {
        assert!(matches!(DepSpec::parse(text), Ok(DepSpec::Range(_))), "{text:?} is a range");
    }
    assert_eq!(DepSpec::parse(">>1").err().map(|error| error.code), Some("npm_range"));
    let hostile = format!("file:{}\n\u{1b}", "x".repeat(500));
    let error = DepSpec::parse(&hostile).err();
    assert!(error.is_some_and(|error| error.message.len() < 300 && !error.message.contains('\n')));
}

#[test]
fn tags_are_any_text_that_is_no_range() {
    for tag in ["next", "beta", "2x", "ts4.5", "v4-lts", "latest", "Canary_1"] {
        assert!(matches!(DepSpec::parse(tag), Ok(DepSpec::Tag(parsed)) if parsed == tag), "{tag} is a tag");
    }
    for text in ["a b", ">>1", "a%b", "a<b"] {
        assert_eq!(DepSpec::parse(text).err().map(|error| error.code), Some("npm_range"), "{text:?}");
    }
    let at_limit = "a".repeat(128);
    assert!(matches!(DepSpec::parse(&at_limit), Ok(DepSpec::Tag(_))), "128 bytes pass");
    let long = "a".repeat(129);
    assert_eq!(DepSpec::parse(&long).err().map(|error| error.code), Some("npm_range"));
}

#[test]
fn tilde_ranges_are_ranges_and_not_home_paths() {
    for text in ["~1.2.3", "~1.2", "~1"] {
        assert!(matches!(DepSpec::parse(text), Ok(DepSpec::Range(_))), "{text} is a range");
    }
    assert!(installs("crm@~1.2", "crm", |request| is_range(request, "~1.2")));
    assert!(installs("@acme/crm@~1.2.3", "@acme/crm", |request| is_range(request, "~1.2.3")));
}

#[test]
fn aliases_name_their_target() {
    let alias = DepSpec::parse("npm:string-width@^4");
    assert!(
        matches!(&alias, Ok(DepSpec::Alias { target, request }) if target.as_str() == "string-width" && is_range(request, "^4")),
        "{alias:?}"
    );
    let scoped = DepSpec::parse("npm:@isaacs/cliui@8");
    assert!(
        matches!(&scoped, Ok(DepSpec::Alias { target, request }) if target.as_str() == "@isaacs/cliui" && is_range(request, "8")),
        "{scoped:?}"
    );
    let bare = DepSpec::parse("npm:debug");
    assert!(matches!(&bare, Ok(DepSpec::Alias { target, request }) if target.as_str() == "debug" && is_tag(request, "latest")));
    let scoped_bare = DepSpec::parse("npm:@isaacs/cliui");
    assert!(
        matches!(&scoped_bare, Ok(DepSpec::Alias { target, request }) if target.as_str() == "@isaacs/cliui" && is_tag(request, "latest"))
    );
    let tagged = DepSpec::parse("npm:debug@next");
    assert!(matches!(&tagged, Ok(DepSpec::Alias { target, request }) if target.as_str() == "debug" && is_tag(request, "next")));
    let empty_request = DepSpec::parse("npm:debug@");
    assert!(matches!(&empty_request, Ok(DepSpec::Alias { request, .. }) if is_tag(request, "latest")));
    let upper = DepSpec::parse("NPM:debug@1");
    assert!(matches!(&upper, Ok(DepSpec::Alias { request, .. }) if is_range(request, "1")), "{upper:?}");
    for text in ["npm:../x@1", "npm:", "npm:@acme", "npm:a b@1"] {
        assert_eq!(DepSpec::parse(text).err().map(|error| error.code), Some("npm_name"), "{text:?}");
    }
    assert_eq!(DepSpec::parse("npm:debug@file:x").err().map(|error| error.code), Some("npm_spec_unsupported"));

    let alias_key = name("string-width-cjs");
    let debug = name("debug");
    assert!(alias_key.is_some() && debug.is_some());
    let (Some(alias_key), Some(debug)) = (alias_key, debug) else { return };
    let Some((target, request)) = alias.as_ref().ok().and_then(|spec| spec.target(&alias_key)) else { panic!("an alias has a target") };
    assert_eq!(target.as_str(), "string-width");
    assert!(is_range(&request, "^4"));
    let plain = DepSpec::parse("^1");
    let Some((target, request)) = plain.as_ref().ok().and_then(|spec| spec.target(&debug)) else { panic!("a range has a target") };
    assert_eq!(target.as_str(), "debug");
    assert!(is_range(&request, "^1"));
    let latest = DepSpec::parse("latest");
    let Some((target, request)) = latest.as_ref().ok().and_then(|spec| spec.target(&debug)) else { panic!("a tag has a target") };
    assert_eq!(target.as_str(), "debug");
    assert!(is_tag(&request, "latest"));
    let git = DepSpec::parse("github:u/r");
    assert!(git.as_ref().is_ok_and(|spec| spec.target(&debug).is_none()), "a git spec has no registry target: {git:?}");
}

fn install(text: &str) -> Result<Option<InstallSpec>, &'static str> {
    InstallSpec::parse(text).map_err(|error| error.code)
}

fn installs(text: &str, name: &str, check: impl Fn(&Request) -> bool) -> bool {
    matches!(install(text), Ok(Some(spec)) if spec.name.as_str() == name && check(&spec.request))
}

#[test]
fn install_specs() {
    assert!(installs("@acme/crm@^1.4", "@acme/crm", |request| is_range(request, "^1.4")));
    assert!(installs("crm@1.4.2", "crm", |request| is_range(request, "1.4.2")));
    for request in ["x", "X", ">=0", ">=0.0.0", "*"] {
        assert!(installs(&format!("crm@{request}"), "crm", |parsed| is_range(parsed, request)), "crm@{request}");
    }
    assert!(installs("crm@ ^1 ", "crm", |request| is_range(request, " ^1 ")), "padded text as npm");
    assert!(installs("npm:crm", "crm", |request| is_tag(request, "latest")));
    assert!(installs("npm:crm@^1", "crm", |request| is_range(request, "^1")));
    assert!(installs("npm:@acme/crm@^1", "@acme/crm", |request| is_range(request, "^1")));
    assert!(installs("@acme/crm", "@acme/crm", |request| is_tag(request, "latest")));
    assert!(installs("@acme/crm@", "@acme/crm", |request| is_tag(request, "latest")));
    assert!(installs("crm@", "crm", |request| is_tag(request, "latest")));
    assert!(installs("crm@latest", "crm", |request| is_tag(request, "latest")));
    assert!(installs("crm@next", "crm", |request| is_tag(request, "next")));
    assert!(installs("@scope/n@beta", "@scope/n", |request| is_tag(request, "beta")));
    assert!(installs("JSONStream@1", "JSONStream", |request| is_range(request, "1")));

    for text in ["crm", "./dir", "../dir", "/abs/dir", "dir/sub", ".hidden@1"] {
        assert!(matches!(install(text), Ok(None)), "{text} is not an npm form");
    }

    for text in [
        "crm@file:../x",
        "crm@github:u/r",
        "crm@https://h/x.tgz",
        "@acme/crm@workspace:*",
        "@acme/crm@https://h/x.tgz",
        "@acme/crm@github:u/r",
        "crm@git+https://h/r.git",
    ] {
        assert_eq!(install(text).err(), Some("npm_spec_unsupported"), "{text}");
    }
    assert_eq!(install("npm:").err(), Some("npm_spec"));
    assert_eq!(install("npm:a@npm:b@1").err(), Some("npm_spec"));
    assert_eq!(install("npm:crm@npm:b").err(), Some("npm_spec"));
    assert_eq!(install("crm@>>1").err(), Some("npm_range"));
    assert_eq!(install("a b@1").err(), Some("npm_name"));
    assert_eq!(install("@acme@1").err(), Some("npm_name"));
    assert_eq!(install("npm:../x").err(), Some("npm_name"));
}
