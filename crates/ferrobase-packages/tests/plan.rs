//! The planner (plan 4c, task 7).

use std::collections::{BTreeMap, BTreeSet};

use ferrobase_data::PackageName;
use ferrobase_data::grants::Grants;
use ferrobase_packages::grants::GrantInput;
use ferrobase_packages::manifest::{Capabilities, ClientParts, CompiledManifest, MANIFEST_FORMAT, ManifestCsp, PackageKind};
use ferrobase_packages::plan::{Change, ChangeKind, Installed, NativeLine, NativeModules, Plan, PlanInput, PlanRefusal, plan};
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

fn rust_manifest(name: &str, version: &str) -> CompiledManifest {
    CompiledManifest { kind: PackageKind::Rust, ..manifest(name, version, &[], &[]) }
}

fn installed(manifest: CompiledManifest, origin: &str) -> Installed {
    let kind = if manifest.kind == PackageKind::Rust { "rust" } else { "js" };
    Installed {
        name: PackageName::parse(&manifest.name).expect("name"),
        kind: kind.to_owned(),
        origin: origin.to_owned(),
        version: manifest.version.clone(),
        manifest,
        grants: Grants::default(),
    }
}

fn demo(version: &str) -> CompiledManifest {
    manifest("demo", version, &[], &[])
}

fn extra(version: &str, demo_range: &str) -> CompiledManifest {
    manifest("extra", version, &[("demo", demo_range)], &[])
}

fn opt() -> CompiledManifest {
    manifest("opt", "1.0.0", &[("extra", "^1")], &["extra"])
}

fn binary() -> PackageVersion {
    PackageVersion::parse("0.0.1").expect("version")
}

fn run(kind: ChangeKind, installed: &[Installed], changes: &[Change], operator: bool) -> Result<Plan, PlanRefusal> {
    run_same(kind, installed, changes, operator, &BTreeSet::new())
}

fn run_same(
    kind: ChangeKind,
    installed: &[Installed],
    changes: &[Change],
    operator: bool,
    same_version: &BTreeSet<String>,
) -> Result<Plan, PlanRefusal> {
    plan(&PlanInput { kind, installed, changes, binary: &binary(), operator, grants: GrantInput::default(), same_version })
}

fn refusal(result: Result<Plan, PlanRefusal>) -> PlanRefusal {
    result.expect_err("the plan is refused")
}

fn mentions(refusal: &PlanRefusal, words: &[&str]) -> bool {
    let text = refusal.details.join("\n");
    words.iter().all(|word| text.contains(word))
}

fn install(manifest: CompiledManifest) -> Change {
    Change::Install(manifest, "{}".to_owned())
}

#[test]
fn an_install_checks_the_new_set() {
    let now = [installed(demo("1.0.0"), "operator")];
    let planned = run(ChangeKind::Install, &now, &[install(extra("1.0.0", "^1"))], true).expect("plan");
    assert_eq!(planned.order, ["demo", "extra"]);
    assert_eq!(planned.changes.len(), 1);

    let refused = refusal(run(ChangeKind::Install, &[], &[install(extra("1.0.0", "^1"))], true));
    assert_eq!(refused.code, "peer_missing");
    assert!(mentions(&refused, &["extra", "demo"]), "{refused:?}");
}

#[test]
fn two_packages_move_together() {
    let now = [installed(demo("1.0.0"), "operator"), installed(extra("1.0.0", "^1"), "operator")];
    let together = [Change::Upgrade(demo("2.0.0"), "{}".to_owned()), Change::Upgrade(extra("2.0.0", "^2"), "{}".to_owned())];
    let planned = run(ChangeKind::Upgrade, &now, &together, true).expect("plan");
    assert_eq!(planned.order, ["demo", "extra"]);
    assert_eq!(planned.changes.len(), 2);

    let alone = refusal(run(ChangeKind::Upgrade, &now, &together[..1], true));
    assert_eq!(alone.code, "peer_conflict");
    assert!(mentions(&alone, &["extra"]), "{alone:?}");
}

#[test]
fn every_failure_of_the_set_is_listed() {
    let wanted = [install(manifest("one", "1.0.0", &[("gone", "^1")], &[])), install(manifest("two", "1.0.0", &[("lost", "^1")], &[]))];
    let refused = refusal(run(ChangeKind::Install, &[], &wanted, true));
    assert_eq!(refused.code, "peer_missing");
    assert_eq!(refused.details.len(), 2, "{refused:?}");
}

#[test]
fn a_cycle_is_refused() {
    let wanted = [install(manifest("a", "1.0.0", &[("b", "^1")], &[])), install(manifest("b", "1.0.0", &[("a", "^1")], &[]))];
    let refused = refusal(run(ChangeKind::Install, &[], &wanted, true));
    assert_eq!(refused.code, "dependency_cycle");
}

#[test]
fn an_uninstall_of_a_required_peer_is_refused() {
    let now = [installed(demo("1.0.0"), "operator"), installed(extra("1.0.0", "^1"), "operator")];
    let refused = refusal(run(ChangeKind::Uninstall, &now, &[Change::Uninstall(PackageName::parse("demo").expect("name"))], true));
    assert_eq!(refused.code, "package_required_by");
    assert!(mentions(&refused, &["extra"]), "{refused:?}");

    // An optional peer does not stop it.
    let now = [installed(extra("1.0.0", "^1"), "operator"), installed(demo("1.0.0"), "operator"), installed(opt(), "operator")];
    let planned = run(ChangeKind::Uninstall, &now, &[Change::Uninstall(PackageName::parse("extra").expect("name"))], true);
    // `extra` needs `demo`, which stays; `opt` needs `extra` only as an optional peer.
    let planned = planned.expect("plan");
    assert_eq!(planned.order, ["demo", "opt"]);

    // Both the peer and its dependant leave together.
    let both =
        [Change::Uninstall(PackageName::parse("demo").expect("name")), Change::Uninstall(PackageName::parse("extra").expect("name"))];
    let now = [installed(demo("1.0.0"), "operator"), installed(extra("1.0.0", "^1"), "operator")];
    assert!(run(ChangeKind::Uninstall, &now, &both, true).expect("plan").order.is_empty());
}

#[test]
fn operator_rules() {
    let now = [installed(demo("1.0.0"), "app"), installed(rust_manifest("corers", "1.0.0"), "operator")];
    let upgrade = [Change::Upgrade(demo("1.1.0"), "{}".to_owned())];
    assert_eq!(refusal(run(ChangeKind::Upgrade, &now, &upgrade, true)).code, "package_origin_app");
    assert!(run(ChangeKind::BaseSet, &now, &upgrade, false).is_ok());
    let uninstall = [Change::Uninstall(PackageName::parse("demo").expect("name"))];
    assert_eq!(refusal(run(ChangeKind::Uninstall, &now, &uninstall, true)).code, "package_origin_app");
    assert!(run(ChangeKind::BaseSet, &now, &uninstall, false).is_ok());

    let now = [installed(demo("1.0.0"), "operator")];
    assert_eq!(refusal(run(ChangeKind::Install, &now, &[install(demo("1.0.0"))], true)).code, "package_installed");

    assert_eq!(refusal(run(ChangeKind::Upgrade, &now, &[Change::Upgrade(demo("1.0.0"), "{}".to_owned())], true)).code, "not_an_upgrade");
    assert!(run(ChangeKind::Upgrade, &now, &[Change::Upgrade(demo("1.0.1"), "{}".to_owned())], true).is_ok());

    assert_eq!(
        refusal(run(ChangeKind::Downgrade, &now, &[Change::Downgrade(demo("1.1.0"), "{}".to_owned())], true)).code,
        "not_a_downgrade"
    );
    assert!(run(ChangeKind::Downgrade, &now, &[Change::Downgrade(demo("0.9.0"), "{}".to_owned())], true).is_ok());

    let gone = [Change::Upgrade(demo("1.1.0"), "{}".to_owned())];
    assert_eq!(refusal(run(ChangeKind::Upgrade, &[], &gone, true)).code, "package_not_installed");
    let gone = [Change::Uninstall(PackageName::parse("demo").expect("name"))];
    assert_eq!(refusal(run(ChangeKind::Uninstall, &[], &gone, true)).code, "package_not_installed");

    let now = [installed(rust_manifest("rs", "1.0.0"), "operator")];
    let rust_up = [Change::Upgrade(rust_manifest("rs", "1.1.0"), "{}".to_owned())];
    assert_eq!(refusal(run(ChangeKind::Upgrade, &now, &rust_up, true)).code, "rust_version_fixed");
    assert!(run(ChangeKind::BaseSet, &now, &rust_up, false).is_ok());
    let rust_down = [Change::Downgrade(rust_manifest("rs", "0.9.0"), "{}".to_owned())];
    assert_eq!(refusal(run(ChangeKind::Downgrade, &now, &rust_down, true)).code, "rust_version_fixed");
    // A Rust install and uninstall are allowed.
    assert!(run(ChangeKind::Install, &[], &[install(rust_manifest("rs", "1.0.0"))], true).is_ok());
    let rust_gone = [Change::Uninstall(PackageName::parse("rs").expect("name"))];
    assert!(run(ChangeKind::Uninstall, &now, &rust_gone, true).is_ok());
}

#[test]
fn each_failure_of_each_code_is_listed() {
    let now = [installed(demo("1.0.0"), "operator"), installed(extra("1.0.0", "^1"), "operator")];
    let changes = [install(demo("1.0.0")), Change::Upgrade(extra("1.0.0", "^1"), "{}".to_owned())];
    let refused = refusal(run(ChangeKind::Install, &now, &changes, true));
    assert_eq!(refused.details.len(), 2, "{refused:?}");
    assert_eq!(refused.code, "package_installed");
    assert!(mentions(&refused, &["package_installed", "not_an_upgrade"]), "{refused:?}");
}

#[test]
fn a_package_changed_twice_is_refused() {
    let now = [installed(demo("1.0.0"), "operator")];
    let twice = [Change::Upgrade(demo("1.1.0"), "{}".to_owned()), Change::Upgrade(demo("1.2.0"), "{}".to_owned())];
    let refused = refusal(run(ChangeKind::Upgrade, &now, &twice, true));
    assert_eq!(refused.code, "package_twice");
    assert!(mentions(&refused, &["demo"]), "{refused:?}");
    assert!(run(ChangeKind::Upgrade, &now, &twice[..1], true).is_ok());
}

#[test]
fn the_integrity_codes_do_not_depend_on_operator() {
    let now = [installed(demo("1.0.0"), "operator")];
    let up = |version: &str| [Change::Upgrade(demo(version), "{}".to_owned())];
    let down = |version: &str| [Change::Downgrade(demo(version), "{}".to_owned())];
    assert_eq!(refusal(run(ChangeKind::BaseSet, &now, &[install(demo("1.0.0"))], false)).code, "package_installed");
    assert_eq!(refusal(run(ChangeKind::BaseSet, &now, &up("1.0.0"), false)).code, "not_an_upgrade");
    assert_eq!(refusal(run(ChangeKind::BaseSet, &now, &down("1.1.0"), false)).code, "not_a_downgrade");
    assert_eq!(refusal(run(ChangeKind::BaseSet, &[], &up("1.1.0"), false)).code, "package_not_installed");
}

#[test]
fn the_plan_json_has_its_fields() {
    let now = [installed(demo("1.0.0"), "operator")];
    let planned =
        run(ChangeKind::Install, &now, &[Change::Install(extra("1.0.0", "^1"), r#"{"path":"/x"}"#.to_owned())], true).expect("plan");
    let json = serde_json::to_value(&planned).expect("json");
    let object = json.as_object().expect("object");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["changes", "dataLoss", "down", "grants", "kind", "memory", "nativeModules", "npm", "order", "removes", "up", "warnings"]
    );
    assert_eq!(object["kind"], "install");
    assert_eq!(object["memory"], serde_json::Value::Null);
    assert_eq!(object["nativeModules"], serde_json::Value::Null);
    // Ruling 22 of plan 4g: `null` with no npm work; the binary sets it.
    assert_eq!(object["npm"], serde_json::Value::Null);
    let change = &object["changes"][0];
    assert_eq!(change["package"], "extra");
    assert_eq!(change["kind"], "js");
    assert_eq!(change["from"], serde_json::Value::Null);
    assert_eq!(change["to"], "1.0.0");
    assert_eq!(change["source"]["path"], "/x");

    let asking = CompiledManifest { capabilities: Capabilities { sql: true, ..Capabilities::default() }, ..demo("1.0.0") };
    let planned = run(ChangeKind::Install, &[], &[install(asking)], true).expect("plan");
    let json = serde_json::to_value(&planned).expect("json");
    let line = json["grants"][0].as_object().expect("a grant line");
    let mut keys: Vec<&str> = line.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["asked", "capability", "package", "state"]);
    assert_eq!(json["grants"].as_array().map(Vec::len), Some(1));
    assert_eq!(json["grants"][0]["state"], "missing");

    let gone = run(ChangeKind::Uninstall, &now, &[Change::Uninstall(PackageName::parse("demo").expect("name"))], true).expect("plan");
    let json = serde_json::to_value(&gone).expect("json");
    assert_eq!(json["kind"], "uninstall");
    assert_eq!(json["changes"][0]["from"], "1.0.0");
    assert_eq!(json["changes"][0]["to"], serde_json::Value::Null);
}

/// Ruling 19 of plan 4e: the JSON of the native check, and the lines that it refuses.
#[test]
fn the_native_check_has_its_fields_and_its_changed_lines() {
    let line = |fingerprint: &str, added: &[&str]| NativeLine {
        platform: "ios".to_owned(),
        fingerprint: fingerprint.to_owned(),
        added: added.iter().map(|module| (*module).to_owned()).collect(),
    };
    let native = NativeModules {
        new: vec!["react-native-keychain".to_owned()],
        lines: vec![line("aa", &[]), line("bb", &["react-native-keychain"])],
    };
    assert_eq!(native.changed_lines(), [&line("bb", &["react-native-keychain"])]);
    let json = serde_json::to_value(&native).expect("json");
    assert_eq!(
        json,
        serde_json::json!({"new": ["react-native-keychain"], "lines": [
            {"platform": "ios", "fingerprint": "aa", "added": []},
            {"platform": "ios", "fingerprint": "bb", "added": ["react-native-keychain"]},
        ]})
    );
    let none = NativeModules { new: Vec::new(), lines: vec![line("aa", &[])] };
    assert!(none.changed_lines().is_empty());
}

/// An upgrade that keeps the installed version passes only for a package of `same_version` (a git package that moves to
/// another commit of its version, U1); a lower version and a downgrade to the same version stay refused.
#[test]
fn a_same_version_upgrade_passes_only_when_named() {
    let now = [installed(demo("1.0.0"), "operator")];
    let same = [Change::Upgrade(demo("1.0.0"), "{}".to_owned())];
    let named = BTreeSet::from(["demo".to_owned()]);
    let other = BTreeSet::from(["extra".to_owned()]);
    assert_eq!(refusal(run_same(ChangeKind::Upgrade, &now, &same, true, &other)).code, "not_an_upgrade");
    assert!(run_same(ChangeKind::Upgrade, &now, &same, true, &named).is_ok());
    let lower = [Change::Upgrade(demo("0.9.0"), "{}".to_owned())];
    assert_eq!(refusal(run_same(ChangeKind::Upgrade, &now, &lower, true, &named)).code, "not_an_upgrade");
    let down = [Change::Downgrade(demo("1.0.0"), "{}".to_owned())];
    assert_eq!(refusal(run_same(ChangeKind::Downgrade, &now, &down, true, &named)).code, "not_a_downgrade");
}
