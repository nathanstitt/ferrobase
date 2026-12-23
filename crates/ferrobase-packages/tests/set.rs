//! The set check and the dependency order.

use std::collections::{BTreeMap, BTreeSet};

use ferrobase_data::PackageName;
use ferrobase_packages::manifest::{Capabilities, ClientParts, CompiledManifest, MANIFEST_FORMAT, ManifestCsp, PackageKind};
use ferrobase_packages::set::{SetCheckFailed, SetFailure, check_set, dependency_order};
use ferrobase_packages::version::PackageVersion;

fn manifest(name: &str, version: &str, peers: &[(&str, &str)], optional: &[&str]) -> CompiledManifest {
    let mut peer_versions: BTreeMap<String, String> = peers.iter().map(|(peer, range)| ((*peer).to_owned(), (*range).to_owned())).collect();
    peer_versions.entry("ferrobase".to_owned()).or_insert_with(|| "*".to_owned());
    CompiledManifest {
        format_version: MANIFEST_FORMAT,
        kind: PackageKind::Js,
        name: name.to_owned(),
        version: version.to_owned(),
        description: "a test package".to_owned(),
        peer_versions,
        optional_peers: optional.iter().map(|peer| (*peer).to_owned()).collect(),
        peer_sources: BTreeMap::new(),
        schema: None,
        migrations: None,
        server: None,
        seed: None,
        config: BTreeMap::new(),
        secrets: BTreeMap::new(),
        capabilities: Capabilities::default(),
        csp: ManifestCsp::default(),
        client: ClientParts::default(),
        native_modules: Vec::new(),
        route_memory_mb: None,
    }
}

fn binary() -> PackageVersion {
    PackageVersion::parse("0.0.1").expect("version")
}

fn names(order: &[PackageName]) -> Vec<&str> {
    order.iter().map(PackageName::as_str).collect()
}

fn failures(result: Result<Vec<PackageName>, SetCheckFailed>) -> Vec<SetFailure> {
    result.expect_err("the set is refused").0
}

#[test]
fn an_order_after_peers_then_by_name() {
    let set = [manifest("z", "1.0.0", &[], &[]), manifest("a", "1.0.0", &[("y", "^1")], &[]), manifest("y", "1.0.0", &[], &[])];
    let order = check_set(&set, &binary()).expect("order");
    assert_eq!(names(&order), ["y", "a", "z"]);

    let set = [manifest("b", "1.0.0", &[("c", "^1")], &[]), manifest("a", "1.0.0", &[], &[]), manifest("c", "1.0.0", &[], &[])];
    let order = check_set(&set, &binary()).expect("order");
    assert_eq!(names(&order), ["a", "c", "b"]);

    // An installed optional peer orders; an absent one is no edge and no failure.
    let set = [manifest("a", "1.0.0", &[("c", "^1")], &["c"]), manifest("c", "1.0.0", &[], &[])];
    assert_eq!(names(&check_set(&set, &binary()).expect("order")), ["c", "a"]);
    let set = [manifest("a", "1.0.0", &[("c", "^1")], &["c"]), manifest("b", "1.0.0", &[], &[])];
    assert_eq!(names(&check_set(&set, &binary()).expect("order")), ["a", "b"]);
}

#[test]
fn each_failure_is_listed() {
    let set = [
        manifest("notes", "1.0.0", &[("ferrobase", ">=2")], &[]),
        manifest("crm", "1.0.0", &[("mail", "^1.2")], &[]),
        manifest("a", "1.0.0", &[("b", "^1")], &[]),
        manifest("b", "1.0.0", &[("a", "^1")], &[]),
    ];
    let list = failures(check_set(&set, &binary()));
    let codes: Vec<(&str, &str)> = list.iter().map(|f| (f.code, f.package.as_str())).collect();
    assert_eq!(codes, [("peer_missing", "crm"), ("peer_conflict", "notes"), ("dependency_cycle", "a")]);
    assert_eq!(list[0].message, "crm needs mail ^1.2; mail is not installed");
    assert_eq!(list[1].message, "notes needs ferrobase >=2; this binary is 0.0.1");
    assert_eq!(list[2].message, "the peers of the set make a cycle: a -> b -> a");
}

#[test]
fn the_ferrobase_range_is_checked_before_the_peers() {
    // `crm` sorts before `ferrobase` among the peers, but the range of the binary is listed first.
    let set = [manifest("a", "1.0.0", &[("crm", "^1"), ("ferrobase", ">=2")], &[])];
    let list = failures(check_set(&set, &binary()));
    let codes: Vec<&str> = list.iter().map(|f| f.code).collect();
    assert_eq!(codes, ["peer_conflict", "peer_missing"]);
    assert!(list[0].message.contains("ferrobase"), "{}", list[0].message);
}

#[test]
fn a_name_twice_gives_the_same_failures_in_each_input_order() {
    let notes_old = manifest("notes", "1.0.0", &[("mail", "^1")], &[]);
    let notes_new = manifest("notes", "1.1.0", &[], &[]);
    let crm = manifest("crm", "1.0.0", &[("notes", "^1.1")], &[]);
    let one = failures(check_set(&[notes_old.clone(), notes_new.clone(), crm.clone()], &binary()));
    let other = failures(check_set(&[crm, notes_new, notes_old], &binary()));
    assert_eq!(one, other);
    let codes: Vec<&str> = one.iter().map(|f| f.code).collect();
    assert_eq!(codes, ["package_name_taken"]);
}

#[test]
fn each_cycle_is_listed() {
    let set = [
        manifest("d", "1.0.0", &[("c", "^1")], &[]),
        manifest("c", "1.0.0", &[("d", "^1")], &[]),
        manifest("b", "1.0.0", &[("a", "^1")], &[]),
        manifest("a", "1.0.0", &[("b", "^1")], &[]),
        manifest("s", "1.0.0", &[("s", "^1")], &[]),
        manifest("z", "1.0.0", &[], &[]),
    ];
    let list = failures(check_set(&set, &binary()));
    let cycles: Vec<(&str, &str, &str)> = list.iter().map(|f| (f.code, f.package.as_str(), f.message.as_str())).collect();
    assert_eq!(
        cycles,
        [
            ("dependency_cycle", "a", "the peers of the set make a cycle: a -> b -> a"),
            ("dependency_cycle", "c", "the peers of the set make a cycle: c -> d -> c"),
            ("dependency_cycle", "s", "the peers of the set make a cycle: s -> s"),
        ]
    );
}

#[test]
fn ranges_of_peers() {
    let crm = |range| manifest("crm", "1.0.0", &[("notes", range)], &[]);
    let list = failures(check_set(&[crm("^2"), manifest("notes", "1.4.0", &[], &[])], &binary()));
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].code, "peer_conflict");
    assert_eq!(list[0].message, "crm needs notes ^2; the installed version is 1.4.0");

    let order = check_set(&[crm("^1.2"), manifest("notes", "1.4.0", &[], &[])], &binary()).expect("order");
    assert_eq!(names(&order), ["notes", "crm"]);
}

#[test]
fn a_name_twice() {
    let twin = [manifest("notes", "1.0.0", &[], &[]), manifest("notes", "1.1.0", &[], &[])];
    let list = failures(check_set(&twin, &binary()));
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].code, "package_name_taken");
    assert_eq!(list[0].package, "notes");

    let one = [manifest("notes", "1.0.0", &[], &[]), manifest("mail", "1.1.0", &[], &[])];
    assert!(check_set(&one, &binary()).is_ok());
}

#[test]
fn a_version_that_does_not_parse_is_a_conflict_not_a_panic() {
    let set = [manifest("crm", "1.0.0", &[("notes", "^1")], &[]), manifest("notes", "one", &[], &[])];
    let list = failures(check_set(&set, &binary()));
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].code, "peer_conflict");
}

#[test]
fn the_failure_is_a_typed_error() {
    let set = [manifest("crm", "1.0.0", &[("mail", "^1")], &[])];
    let error: Box<dyn std::error::Error> = Box::new(check_set(&set, &binary()).expect_err("refused"));
    let typed = error.downcast_ref::<SetCheckFailed>().expect("typed");
    assert_eq!(typed.0.len(), 1);
    assert!(typed.to_string().contains("peer_missing"));
}

#[test]
fn a_cycle_starts_with_its_smallest_name() {
    let name = |text: &str| PackageName::parse(text).expect("name");
    let edge = |from: &str, to: &[&str]| (name(from), to.iter().map(|t| name(t)).collect::<BTreeSet<_>>());
    // `x` leads into the cycle `b -> c -> b`; the walk starts at `b`, the smallest left name.
    let edges: BTreeMap<_, _> = [edge("x", &["c"]), edge("b", &["c"]), edge("c", &["b"]), edge("a", &[])].into_iter().collect();
    let cycle = dependency_order(&edges).expect_err("cycle");
    assert_eq!(names(&cycle), ["b", "c"]);
}
