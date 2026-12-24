//! The grants of a package (plan 4f, Task 1): the stored form, the host rules, coverage and the effective grant.
use std::collections::BTreeMap;

use ferrobase_data::PackageName;
use ferrobase_data::grants::{Capability, Grants, PackageGrants, UrlHost, host_matches, pattern_covers};

fn name(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

fn grants(fetch: &[&str], sql: bool, listen: &[&str]) -> Grants {
    Grants { fetch: fetch.iter().map(ToString::to_string).collect(), sql, listen: listen.iter().map(ToString::to_string).collect() }
}

/// G1: the column reads and writes one form.
#[test]
fn the_grants_column_reads_and_writes_one_form() {
    assert_eq!(Grants::parse("{}").unwrap(), Grants::default());
    let text = r#"{"fetch":["api.example.com"],"sql":true,"listen":["feed"]}"#;
    let parsed = Grants::parse(text).unwrap();
    assert_eq!(parsed, grants(&["api.example.com"], true, &["feed"]));
    assert_eq!(parsed.to_json(), text);
    assert_eq!(Grants::default().to_json(), r#"{"fetch":[],"sql":false,"listen":[]}"#);
    for bad in [r#"{"extra":1}"#, r#"{"sql":"yes"}"#, "[]", "null", r#"{"sql":false,"sql":true}"#] {
        assert!(Grants::parse(bad).is_err(), "{bad}");
    }
}

/// G2: a host matches by the rules of ruling 5.
#[test]
fn a_host_matches_by_the_rules() {
    let table = [
        ("api.example.com", "api.example.com", true),
        ("api.example.com", "API.Example.COM", true),
        ("api.example.com", "api.example.com.", true),
        ("api.example.com", "x.api.example.com", false),
        ("*.example.com", "api.example.com", true),
        ("*.example.com", "a.b.example.com", true),
        ("*.example.com", "example.com", false),
        ("*.example.com", "evil-example.com", false),
        ("*.example.com", "xexample.com", false),
        ("*.example.com", "example.com.evil.test", false),
        ("*", "anything.test", true),
        ("*", "[::1]", true),
        ("127.0.0.1", "127.0.0.1", true),
        ("*.0.0.1", "127.0.0.1", false),
        ("127.0.0.1", "[::1]", false),
        ("*", "", false),
        ("api.example.com", "", false),
        ("*.example.com", "A.EXAMPLE.COM", true),
        ("*.example.com", "a.example.com.", true),
        ("[::1]", "[::1]", true),
        // The host is read as `url` reads it: `0177.0.0.1` is `127.0.0.1`, an IP literal, so no wildcard matches it.
        ("*.0.0.1", "0177.0.0.1", false),
        ("127.0.0.1", "0177.0.0.1", true),
    ];
    for (pattern, host, expected) in table {
        let matched = UrlHost::parse(host).is_some_and(|host| host_matches(pattern, &host));
        assert_eq!(matched, expected, "({pattern:?}, {host:?}, {expected})");
    }
    for not_bare in ["a.com/path", "u@a.com", "a.com:8080", "a.com?x", "a.com#x"] {
        assert!(UrlHost::parse(not_bare).is_none(), "{not_bare}");
    }
}

/// G3: a granted pattern covers an asked pattern by the rules of ruling 3.
#[test]
fn a_pattern_covers_by_the_rules() {
    let table = [
        ("*", "*", true),
        ("*", "*.a.com", true),
        ("*.a.com", "*", false),
        ("*.a.com", "*.a.com", true),
        ("*.a.com", "*.b.a.com", true),
        ("*.a.com", "b.a.com", true),
        ("*.a.com", "a.com", false),
        ("b.a.com", "*.a.com", false),
        ("*.0.0.1", "10.0.0.1", false),
        ("10.0.0.1", "10.0.0.1", true),
    ];
    for (granted, asked, expected) in table {
        assert_eq!(pattern_covers(granted, asked), expected, "({granted:?}, {asked:?}, {expected})");
    }
}

/// G4: `covers` lists each capability that is not granted.
#[test]
fn covers_lists_each_capability_that_is_not_granted() {
    let asked = grants(&["api.a.com", "cdn.a.com"], true, &["feed"]);
    assert_eq!(grants(&["api.a.com"], false, &[]).covers(&asked), [Capability::Fetch, Capability::Sql, Capability::Listen]);
    assert_eq!(grants(&["*.a.com"], true, &["feed", "other"]).covers(&asked), Vec::<Capability>::new());
    assert_eq!(Grants::default().covers(&Grants::default()), Vec::<Capability>::new());
}

/// G5: the grant in force is what both the ask and the stored grant hold.
#[test]
fn effective_is_what_both_hold() {
    let stored = grants(&["*.a.com", "b.com"], true, &["feed"]);
    let asked = grants(&["api.a.com", "c.com"], false, &["feed", "x"]);
    assert_eq!(Grants::effective(&stored, &asked), grants(&["api.a.com"], false, &["feed"]));
    assert_eq!(Grants::effective(&Grants::default(), &asked), Grants::default());
}

/// G6: the grants of a set answer for each package.
#[test]
fn package_grants_answer_for_each_package() {
    let (notes, crm) = (name("notes"), name("crm"));
    let set = PackageGrants::new(BTreeMap::from([(notes.clone(), grants(&[], true, &[]))]));
    assert!(set.allows_sql(&notes));
    assert!(!set.allows_sql(&crm));

    let app = PackageGrants::app_code([notes.clone()]);
    let of = app.of(&notes).unwrap();
    assert!(of.allows_host(&UrlHost::parse("x.test").unwrap()));
    assert!(app.allows_sql(&notes));

    let mut none = PackageGrants::default();
    assert_eq!(none.check_listeners(&notes, &["feed".to_string()]), Err("feed".to_string()));
    none.set(notes.clone(), grants(&[], false, &["feed"]));
    assert_eq!(none.check_listeners(&notes, &["feed".to_string()]), Ok(()));
}
