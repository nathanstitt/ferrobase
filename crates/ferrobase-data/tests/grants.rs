//! The grants of a package (plan 4f, Task 1): the stored form, the host rules, coverage and the effective grant.
use std::collections::BTreeMap;

use ferrobase_data::PackageName;
use ferrobase_data::grants::{Capability, DemoGrant, Grants, PackageGrants, SessionsGrant, UrlHost, host_matches, pattern_covers};

fn name(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

fn grants(fetch: &[&str], sql: bool, listen: &[&str]) -> Grants {
    Grants {
        fetch: fetch.iter().map(ToString::to_string).collect(),
        sql,
        listen: listen.iter().map(ToString::to_string).collect(),
        sessions: None,
    }
}

fn texts(items: &[&str]) -> Vec<String> {
    items.iter().map(ToString::to_string).collect()
}

fn sessions(start: &[&str], create: Option<&str>, demo: Option<DemoGrant>) -> SessionsGrant {
    SessionsGrant { start: texts(start), create: create.map(ToString::to_string), demo }
}

fn with_sessions(grant: SessionsGrant) -> Grants {
    Grants { sessions: Some(grant), ..Grants::default() }
}

/// The stored form has the key `sessions`; a text of the three older keys has no sessions grant.
#[test]
fn sessions_round_trip() {
    let text =
        r#"{"fetch":[],"sql":false,"listen":[],"sessions":{"start":["member","guest"],"create":"guest","demo":{"maxStartsPerHour":60}}}"#;
    let parsed = Grants::parse(text).unwrap();
    let demo = DemoGrant { max_starts_per_hour: Some(60) };
    assert_eq!(parsed, with_sessions(sessions(&["member", "guest"], Some("guest"), Some(demo))));
    assert_eq!(parsed.to_json(), text);
    let plain = r#"{"fetch":[],"sql":false,"listen":[],"sessions":{"start":["member"],"create":null,"demo":null}}"#;
    assert_eq!(with_sessions(sessions(&["member"], None, None)).to_json(), plain);
    assert_eq!(Grants::parse(plain).unwrap(), with_sessions(sessions(&["member"], None, None)));
    assert_eq!(Grants::parse(r#"{"fetch":[],"sql":true,"listen":[]}"#).unwrap().sessions, None);
    for bad in [
        r#"{"sessions":{"start":["member"],"other":1}}"#,
        r#"{"sessions":{"start":["member"],"demo":{"other":1}}}"#,
        r#"{"sessions":{"create":"guest"}}"#,
        r#"{"sessions":true}"#,
    ] {
        assert!(Grants::parse(bad).is_err(), "{bad}");
    }
}

/// A stored sessions grant covers only the same ask; the grant in force of an uncovered ask has no sessions.
#[test]
fn sessions_covers_only_the_same_ask() {
    let stored = with_sessions(sessions(&["member"], None, None));
    let same = with_sessions(sessions(&["member"], None, None));
    let wider = with_sessions(sessions(&["member", "guest"], None, None));
    let demo = with_sessions(sessions(&["member"], None, Some(DemoGrant::default())));
    assert!(same.asks(Capability::Sessions));
    assert!(!Grants::default().asks(Capability::Sessions));
    assert_eq!(stored.covers(&same), Vec::<Capability>::new());
    assert_eq!(stored.covers(&wider), [Capability::Sessions]);
    assert_eq!(stored.covers(&demo), [Capability::Sessions]);
    assert_eq!(Grants::default().covers(&same), [Capability::Sessions]);
    assert_eq!(stored.covers(&Grants::default()), Vec::<Capability>::new());
    assert_eq!(Grants::effective(&stored, &same).sessions, same.sessions);
    assert_eq!(Grants::effective(&stored, &wider).sessions, None);
    assert_eq!(Grants::effective(&stored, &demo).sessions, None);
    assert_eq!(Grants::default().with_from(&wider, Capability::Sessions), wider);
    assert_eq!(wider.without(Capability::Sessions), Grants::default());
    assert_eq!(same.value_of(Capability::Sessions), serde_json::json!({"start": ["member"], "create": null, "demo": null}));
    assert_eq!(Capability::parse("sessions"), Some(Capability::Sessions));
}

/// `role_problem` names the first bound that a sessions grant breaks.
#[test]
fn role_problem_names_each_bound() {
    let (roles, managers) = (texts(&["owner", "admin", "member", "guest"]), texts(&["admin"]));
    let problem = |grant: SessionsGrant| grant.role_problem(&roles, &managers, "owner");
    let first = problem(sessions(&["owner"], None, None)).expect("owner is the first role");
    assert!(first.contains("owner") && first.contains("auth.firstRole"), "{first}");
    let manager = problem(sessions(&["admin"], None, None)).expect("admin is a manager role");
    assert!(manager.contains("admin") && manager.contains("auth.managerRoles"), "{manager}");
    let unknown = problem(sessions(&["nobody"], None, None)).expect("nobody is not a role");
    assert!(unknown.contains("nobody") && unknown.contains("auth.roles"), "{unknown}");
    let create = problem(sessions(&["member"], Some("guest"), None)).expect("guest is not in start");
    assert!(create.contains("guest") && create.contains("sessions.create"), "{create}");
    assert_eq!(problem(sessions(&["member", "guest"], Some("guest"), None)), None);
    // Each text names the settings that an operator can change.
    assert!(first.contains("set auth.firstRole"), "{first}");
    assert!(manager.contains("take it out of auth.managerRoles"), "{manager}");
    assert!(unknown.contains("add it to auth.roles"), "{unknown}");
    assert!(create.contains("sessions.start"), "{create}");
    // The default settings (one role, `member`, which is also the first role): the text says what to set.
    let default = sessions(&["member"], None, None).role_problem(&texts(&["member"]), &[], "member").expect("the first role");
    assert!(default.contains("auth.roles") && default.contains("auth.firstRole"), "{default}");
}

/// G1: the column reads and writes one form.
#[test]
fn the_grants_column_reads_and_writes_one_form() {
    assert_eq!(Grants::parse("{}").unwrap(), Grants::default());
    let text = r#"{"fetch":["api.example.com"],"sql":true,"listen":["feed"],"sessions":null}"#;
    let parsed = Grants::parse(text).unwrap();
    assert_eq!(parsed, grants(&["api.example.com"], true, &["feed"]));
    assert_eq!(parsed.to_json(), text);
    assert_eq!(Grants::default().to_json(), r#"{"fetch":[],"sql":false,"listen":[],"sessions":null}"#);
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
