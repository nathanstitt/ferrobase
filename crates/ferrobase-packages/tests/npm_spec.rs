//! Tests of npm names, versions, ranges and specs (plan 4g, Task 1).

use ferrobase_packages::npm::{DepSpec, InstallSpec, NpmName, NpmRange, NpmVersion, parse_scope};

fn name_code(text: &str) -> Option<&'static str> {
    NpmName::parse(text).err().map(|error| error.code)
}

#[test]
fn names_that_are_paths_are_refused() {
    for good in ["debug", "@acme/ferrobase-crm", "JSONStream", "lodash.merge", "@types/node"] {
        let parsed = NpmName::parse(good);
        assert!(parsed.is_ok(), "{good} must pass: {parsed:?}");
        assert_eq!(parsed.map(|name| name.as_str().to_owned()), Ok(good.to_owned()));
    }
    let long = "a".repeat(215);
    let longest = "a".repeat(214);
    assert_eq!(name_code(&longest), None, "214 bytes pass");
    let bad = [
        "",
        "..",
        ".hidden",
        "_private",
        "a/b",
        "@acme",
        "@acme/",
        "@/x",
        "@acme/../x",
        "a%2fb",
        "a b",
        "a\nb",
        "node_modules",
        "favicon.ico",
        long.as_str(),
        "ä",
        "a..b",
        "@acme/.x",
        "@_acme/x",
        "@acme/node_modules",
    ];
    for text in bad {
        assert_eq!(name_code(text), Some("npm_name"), "{text:?} must be refused");
    }

    let scoped = NpmName::parse("@acme/crm");
    assert!(scoped.is_ok());
    let Ok(scoped) = scoped else { return };
    assert_eq!(scoped.path_parts(), vec!["@acme", "crm"]);
    assert_eq!(scoped.url_part(), "@acme%2fcrm");
    assert_eq!(scoped.dir_part(), "@acme+crm");
    assert_eq!(scoped.scope(), Some("@acme"));
    let plain = NpmName::parse("debug");
    assert!(plain.is_ok());
    let Ok(plain) = plain else { return };
    assert_eq!(plain.path_parts(), vec!["debug"]);
    assert_eq!(plain.url_part(), "debug");
    assert_eq!(plain.dir_part(), "debug");
    assert_eq!(plain.scope(), None);

    assert_eq!(parse_scope("@acme"), Ok("@acme".to_owned()));
    for text in ["acme", "@", "@a/b", "@.x", ""] {
        assert_eq!(parse_scope(text).err().map(|error| error.code), Some("npm_name"), "{text:?}");
    }
}

#[test]
fn loose_ranges_and_versions() {
    for text in ["^1.2", "", ">=0", "x", "1.2.3 - 2", "v1.2.3", "^1 || ^2", "~1.2.3-beta.1"] {
        assert!(NpmRange::parse(text).is_ok(), "{text:?} must parse");
    }
    let any = NpmRange::parse("");
    let nine = NpmVersion::parse("9.9.9");
    assert!(any.is_ok() && nine.is_ok());
    let (Ok(any), Ok(nine)) = (any, nine) else { return };
    assert!(any.satisfies(&nine));
    assert_eq!(any.as_str(), "");

    let caret = NpmRange::parse("^1.2.0");
    let beta = NpmVersion::parse("1.5.0-beta.1");
    let tilde = NpmRange::parse("~1.2.3-beta.1");
    let beta2 = NpmVersion::parse("1.2.3-beta.2");
    assert!(caret.is_ok() && beta.is_ok() && tilde.is_ok() && beta2.is_ok());
    let (Ok(caret), Ok(beta), Ok(tilde), Ok(beta2)) = (caret, beta, tilde, beta2) else { return };
    assert!(!caret.satisfies(&beta));
    assert!(tilde.satisfies(&beta2));
    assert!(beta.is_pre_release());
    assert!(!nine.is_pre_release());

    let built = NpmVersion::parse("1.2.3+build.5");
    assert!(built.is_ok());
    let Ok(built) = built else { return };
    assert_eq!(built.as_str(), "1.2.3+build.5");
    assert!(built.package_version().is_none());
    let plain = NpmVersion::parse("1.2.3");
    assert!(plain.is_ok());
    let Ok(plain) = plain else { return };
    assert!(plain.package_version().is_some());
    assert_eq!(built, plain, "equal by the parsed value");
    assert!(plain < nine);

    assert_eq!(NpmVersion::parse("not a version").err().map(|error| error.code), Some("npm_version"));
    assert_eq!(NpmRange::parse(">>1").err().map(|error| error.code), Some("npm_range"));
    let too_long = format!("^{}", "1".repeat(1024));
    assert_eq!(NpmRange::parse(&too_long).err().map(|error| error.code), Some("npm_range"));
}

#[test]
fn unsupported_specs_name_their_kind() {
    let cases = [
        ("npm:other@^1", "alias"),
        ("workspace:*", "workspace"),
        ("file:../x", "file"),
        ("link:../x", "link"),
        ("git+https://h/r.git", "git"),
        ("github:u/r", "git"),
        ("u/r", "git"),
        ("https://h/x.tgz", "url"),
        ("catalog:", "catalog"),
        ("jsr:@s/x", "jsr"),
    ];
    for (text, kind) in cases {
        let error = DepSpec::parse(text).err();
        assert!(error.is_some(), "{text} must be refused");
        let Some(error) = error else { continue };
        assert_eq!(error.code, "npm_spec_unsupported", "{text}");
        assert!(error.message.contains(kind), "{text}: {} must name {kind}", error.message);
    }
    assert!(matches!(DepSpec::parse("latest"), Ok(DepSpec::Tag(tag)) if tag == "latest"));
    assert!(matches!(DepSpec::parse("^1"), Ok(DepSpec::Range(_))));
    assert!(matches!(DepSpec::parse("x"), Ok(DepSpec::Range(_))), "x is a range");
    assert!(matches!(DepSpec::parse(""), Ok(DepSpec::Range(_))));
    assert_eq!(DepSpec::parse(">>1").err().map(|error| error.code), Some("npm_range"));
    let hostile = format!("file:{}\n\u{1b}", "x".repeat(500));
    let error = DepSpec::parse(&hostile).err();
    assert!(error.is_some_and(|error| error.message.len() < 300 && !error.message.contains('\n')));
}

fn install(text: &str) -> Result<Option<InstallSpec>, &'static str> {
    InstallSpec::parse(text).map_err(|error| error.code)
}

#[test]
fn install_specs() {
    let ranged = install("@acme/crm@^1.4");
    assert!(
        matches!(&ranged, Ok(Some(spec)) if spec.name.as_str() == "@acme/crm"
            && matches!(&spec.request, DepSpec::Range(range) if range.as_str() == "^1.4")),
        "{ranged:?}"
    );
    let exact = install("crm@1.4.2");
    assert!(
        matches!(&exact, Ok(Some(spec)) if spec.name.as_str() == "crm"
            && matches!(&spec.request, DepSpec::Range(range) if range.as_str() == "1.4.2")),
        "{exact:?}"
    );
    for (text, name) in [("npm:crm", "crm"), ("@acme/crm", "@acme/crm"), ("npm:@acme/crm", "@acme/crm")] {
        let parsed = install(text);
        assert!(
            matches!(&parsed, Ok(Some(spec)) if spec.name.as_str() == name
                && matches!(&spec.request, DepSpec::Tag(tag) if tag == "latest")),
            "{text}: {parsed:?}"
        );
    }
    let next = install("crm@next");
    assert!(matches!(&next, Ok(Some(spec)) if matches!(&spec.request, DepSpec::Tag(tag) if tag == "next")), "{next:?}");
    let prefixed = install("npm:crm@^2");
    assert!(matches!(&prefixed, Ok(Some(spec)) if matches!(&spec.request, DepSpec::Range(_))), "{prefixed:?}");

    assert!(matches!(install("crm"), Ok(None)));
    assert!(matches!(install("./dir"), Ok(None)));
    assert!(matches!(install("../dir"), Ok(None)));
    assert!(matches!(install("/abs/dir"), Ok(None)));
    assert!(matches!(install("dir/sub"), Ok(None)));

    assert_eq!(install("crm@>=0").err(), Some("npm_range"), "the strict rule of spec 9.1");
    assert_eq!(install("crm@x").err(), Some("npm_range"));
    assert_eq!(install("crm@>>1").err(), Some("npm_range"));
    assert_eq!(install("npm:").err(), Some("npm_spec"));
    assert_eq!(install("crm@").err(), Some("npm_spec"));
    assert_eq!(install("npm:crm@").err(), Some("npm_spec"));
    assert_eq!(install("@acme/crm@").err(), Some("npm_spec"));
    assert_eq!(install("a..b@1").err(), Some("npm_name"));
    assert_eq!(install("@acme@1").err(), Some("npm_name"));
}
