//! The grant lines of a plan (plan 4f, task 4).

use std::collections::BTreeMap;

use ferrobase_data::PackageName;
use ferrobase_data::grants::{Capability, Grants, SessionsGrant};
use ferrobase_packages::grants::{GrantInput, GrantSpec, GrantState, asked_of};
use ferrobase_packages::manifest::{Capabilities, ClientParts, CompiledManifest, MANIFEST_FORMAT, ManifestCsp, PackageKind};
use ferrobase_packages::plan::{Change, ChangeKind, Installed, Plan, PlanInput, PlanRefusal, plan};
use ferrobase_packages::version::PackageVersion;
use serde_json::json;

fn manifest(name: &str, version: &str, kind: PackageKind, capabilities: Capabilities) -> CompiledManifest {
    CompiledManifest {
        format_version: MANIFEST_FORMAT,
        kind,
        name: name.to_owned(),
        version: version.to_owned(),
        description: "a test package".to_owned(),
        peer_versions: BTreeMap::from([("ferrobase".to_owned(), "*".to_owned())]),
        optional_peers: Vec::new(),
        peer_sources: BTreeMap::new(),
        schema: None,
        migrations: None,
        server: None,
        seed: None,
        config: BTreeMap::new(),
        secrets: BTreeMap::new(),
        capabilities,
        csp: ManifestCsp::default(),
        client: ClientParts::default(),
        native_modules: Vec::new(),
        route_memory_mb: None,
    }
}

fn hosts(list: &[&str]) -> Vec<String> {
    list.iter().map(|host| (*host).to_owned()).collect()
}

fn crm(version: &str, fetch: &[&str], sql: bool) -> CompiledManifest {
    manifest("crm", version, PackageKind::Js, Capabilities { fetch: hosts(fetch), sql, listen: Vec::new(), sessions: None })
}

fn fbtest() -> CompiledManifest {
    manifest(
        "fbtest",
        "0.0.1",
        PackageKind::Rust,
        Capabilities { fetch: Vec::new(), sql: false, listen: hosts(&["fbtest-hook"]), sessions: None },
    )
}

fn installed(manifest: CompiledManifest, stored: Grants) -> Installed {
    Installed {
        name: PackageName::parse(&manifest.name).expect("name"),
        kind: "js".to_owned(),
        origin: "operator".to_owned(),
        version: manifest.version.clone(),
        manifest,
        grants: stored,
    }
}

fn stored(fetch: &[&str], sql: bool) -> Grants {
    Grants { fetch: hosts(fetch), sql, listen: Vec::new(), sessions: None }
}

fn run(
    kind: ChangeKind,
    installed: &[Installed],
    changes: &[Change],
    operator: bool,
    given: &[GrantSpec],
    all: bool,
) -> Result<Plan, PlanRefusal> {
    let binary = PackageVersion::parse("0.0.1").expect("version");
    plan(&PlanInput { kind, installed, changes, binary: &binary, operator, grants: GrantInput { given, all } })
}

fn install(manifest: CompiledManifest) -> Change {
    Change::Install(manifest, "{}".to_owned())
}

fn upgrade(manifest: CompiledManifest) -> Change {
    Change::Upgrade(manifest, "{}".to_owned())
}

fn spec(text: &str) -> GrantSpec {
    GrantSpec::parse(text).expect("a grant spec")
}

/// The `(capability, state)` pairs of the lines of `package`.
fn states(planned: &Plan, package: &str) -> Vec<(&'static str, GrantState)> {
    planned.grants.iter().filter(|line| line.package == package).map(|line| (line.capability, line.state)).collect()
}

#[test]
fn an_operator_install_lists_each_asked_capability() {
    let planned = run(ChangeKind::Install, &[], &[install(crm("1.0.0", &["api.example.com"], true))], true, &[], false).expect("plan");
    let lines: Vec<_> = planned.grants.iter().map(|line| serde_json::to_value(line).expect("json")).collect();
    assert_eq!(
        lines,
        [
            json!({"package": "crm", "capability": "fetch", "asked": ["api.example.com"], "state": "missing"}),
            json!({"package": "crm", "capability": "sql", "asked": true, "state": "missing"}),
        ]
    );
    assert_eq!(planned.missing_grants(), ["crm:fetch (api.example.com)", "crm:sql (true)"]);
    assert_eq!(planned.new_grants["crm"], Grants::default());
}

#[test]
fn a_grant_spec_gives_it() {
    let changes = [install(crm("1.0.0", &["api.example.com"], true))];
    let given = [spec("crm:fetch")];
    let planned = run(ChangeKind::Install, &[], &changes, true, &given, false).expect("plan");
    assert_eq!(states(&planned, "crm"), [("fetch", GrantState::Given), ("sql", GrantState::Missing)]);
    assert_eq!(planned.new_grants["crm"], Grants { fetch: hosts(&["api.example.com"]), sql: false, listen: Vec::new(), sessions: None });
    assert_eq!(planned.missing_grants(), ["crm:sql (true)"]);

    let planned = run(ChangeKind::Install, &[], &changes, true, &[], true).expect("plan");
    assert_eq!(states(&planned, "crm"), [("fetch", GrantState::Given), ("sql", GrantState::Given)]);
    assert_eq!(planned.new_grants["crm"], asked_of(&crm("1.0.0", &["api.example.com"], true)));
    assert!(planned.missing_grants().is_empty());
}

#[test]
fn an_upgrade_keeps_a_covering_grant_and_asks_for_a_wider_one() {
    let wide = crm("1.1.0", &["api.example.com", "cdn.example.com"], true);
    let now = [installed(crm("1.0.0", &["api.example.com"], true), stored(&["api.example.com"], true))];
    let planned = run(ChangeKind::Upgrade, &now, &[upgrade(wide.clone())], true, &[], false).expect("plan");
    assert_eq!(states(&planned, "crm"), [("fetch", GrantState::Missing), ("sql", GrantState::Kept)]);
    assert_eq!(planned.new_grants["crm"], Grants { fetch: Vec::new(), sql: true, listen: Vec::new(), sessions: None });

    let given = [spec("crm:fetch")];
    let planned = run(ChangeKind::Upgrade, &now, &[upgrade(wide.clone())], true, &given, false).expect("plan");
    assert_eq!(states(&planned, "crm"), [("fetch", GrantState::Given), ("sql", GrantState::Kept)]);
    assert_eq!(planned.new_grants["crm"], asked_of(&wide));

    let narrow = crm("1.2.0", &["api.example.com"], false);
    let planned = run(ChangeKind::Upgrade, &now, &[upgrade(narrow)], true, &[], false).expect("plan");
    assert_eq!(states(&planned, "crm"), [("fetch", GrantState::Kept)]);
    assert_eq!(planned.new_grants["crm"], Grants { fetch: hosts(&["api.example.com"]), sql: false, listen: Vec::new(), sessions: None });

    let now = [installed(crm("1.0.0", &["api.example.com"], true), stored(&["*.example.com"], false))];
    let planned = run(ChangeKind::Upgrade, &now, &[upgrade(wide)], true, &[], false).expect("plan");
    assert_eq!(states(&planned, "crm"), [("fetch", GrantState::Kept), ("sql", GrantState::Missing)]);
}

#[test]
fn app_and_rust_packages_need_no_grant() {
    let appkit =
        manifest("appkit", "1.0.0", PackageKind::Js, Capabilities { fetch: Vec::new(), sql: true, listen: Vec::new(), sessions: None });
    let planned = run(ChangeKind::BaseSet, &[], &[install(appkit)], false, &[], false).expect("plan");
    assert_eq!(states(&planned, "appkit"), [("sql", GrantState::App)]);
    assert!(planned.missing_grants().is_empty());
    assert_eq!(planned.new_grants["appkit"], Grants { fetch: Vec::new(), sql: true, listen: Vec::new(), sessions: None });

    let planned = run(ChangeKind::Install, &[], &[install(fbtest())], true, &[], false).expect("plan");
    assert_eq!(states(&planned, "fbtest"), [("listen", GrantState::Binary)]);
    assert_eq!(planned.grants[0].asked, json!(["fbtest-hook"]));
    assert!(planned.missing_grants().is_empty());
    assert_eq!(planned.new_grants["fbtest"], Grants { fetch: Vec::new(), sql: false, listen: hosts(&["fbtest-hook"]), sessions: None });
}

#[test]
fn a_package_that_asks_nothing_has_an_empty_entry_and_no_line() {
    let quiet = manifest("quiet", "1.0.0", PackageKind::Js, Capabilities::default());
    let planned = run(ChangeKind::Install, &[], &[install(quiet)], true, &[], false).expect("plan");
    assert!(planned.grants.is_empty());
    assert_eq!(planned.new_grants["quiet"], Grants::default());
}

#[test]
fn an_uninstall_has_no_line_and_no_entry() {
    let now = [installed(crm("1.0.0", &["api.example.com"], true), stored(&["api.example.com"], true))];
    let gone = [Change::Uninstall(PackageName::parse("crm").expect("name"))];
    let planned = run(ChangeKind::Uninstall, &now, &gone, true, &[], false).expect("plan");
    assert!(planned.grants.is_empty());
    assert!(planned.new_grants.is_empty());
}

#[test]
fn a_grant_for_nothing_asked_is_refused() {
    let changes = [install(crm("1.0.0", &["api.example.com"], true))];
    let refused = |text: &str, changes: &[Change]| {
        let given = [spec(text)];
        run(ChangeKind::Install, &[], changes, true, &given, false).expect_err("refused")
    };
    let listen = refused("crm:listen", &changes);
    assert_eq!(listen.code, "grant_not_asked");
    assert_eq!(listen.details, ["crm:listen"]);
    let other = refused("other:fetch", &changes);
    assert_eq!(other.code, "grant_not_asked");
    assert_eq!(other.details, ["other:fetch"]);
    let binary = refused("fbtest:listen", &[install(fbtest())]);
    assert_eq!(binary.code, "grant_not_asked");
    assert_eq!(binary.details, ["fbtest:listen"]);

    let given = [spec("crm:listen"), spec("crm:fetch"), spec("crm:sql"), spec("zed:sql")];
    let both = run(ChangeKind::Install, &[], &changes, true, &given, false).expect_err("refused");
    assert_eq!(both.details, ["crm:listen", "zed:sql"]);

    // A package that this plan only removes is not an operator package changed by it.
    let now = [installed(crm("1.0.0", &["api.example.com"], true), Grants::default())];
    let gone = [Change::Uninstall(PackageName::parse("crm").expect("name"))];
    let given = [spec("crm:fetch")];
    let removed = run(ChangeKind::Uninstall, &now, &gone, true, &given, false).expect_err("refused");
    assert_eq!(removed.code, "grant_not_asked");

    // The same spec is no refusal when the package is installed by the plan.
    let given = [spec("crm:fetch")];
    assert!(run(ChangeKind::Install, &[], &changes, true, &given, false).is_ok());
}

#[test]
fn a_grant_spec_is_read_strictly() {
    for text in ["crm", "crm:", "crm:net", ":sql", "Crm:sql", "crm:fetch:x", "crm:Fetch"] {
        let refused = GrantSpec::parse(text).expect_err(text);
        assert_eq!(refused.code, "invalid_grant", "{text}");
        assert!(refused.details[0].contains(text), "{refused:?}");
    }
    assert_eq!(GrantSpec::parse("crm:fetch").expect("spec"), GrantSpec { package: "crm".to_owned(), capability: Capability::Fetch });
    assert_eq!(GrantSpec::parse("crm:sql").expect("spec").capability, Capability::Sql);
    assert_eq!(GrantSpec::parse("crm:listen").expect("spec").capability, Capability::Listen);
}

fn asking_sessions(name: &str) -> CompiledManifest {
    let sessions = SessionsGrant { start: hosts(&["member"]), create: None, demo: None };
    manifest(name, "1.0.0", PackageKind::Js, Capabilities { sessions: Some(sessions), ..Capabilities::default() })
}

#[test]
fn an_app_package_gets_sessions_and_an_operator_package_needs_it() {
    let demo = asking_sessions("demo");
    assert_eq!(asked_of(&demo).sessions, demo.capabilities.sessions);
    let asked = json!({"start": ["member"], "create": null, "demo": null});

    let planned = run(ChangeKind::BaseSet, &[], &[install(demo.clone())], false, &[], false).expect("plan");
    assert_eq!(states(&planned, "demo"), [("sessions", GrantState::App)]);
    assert_eq!(planned.grants[0].asked, asked);
    assert_eq!(planned.new_grants["demo"], asked_of(&demo));

    let planned = run(ChangeKind::Install, &[], &[install(demo.clone())], true, &[], false).expect("plan");
    assert_eq!(states(&planned, "demo"), [("sessions", GrantState::Missing)]);
    assert_eq!(planned.new_grants["demo"].sessions, None);
    assert_eq!(planned.missing_grants().len(), 1, "{:?}", planned.missing_grants());

    assert_eq!(GrantSpec::parse("demo:sessions").expect("spec").capability, Capability::Sessions);
    let planned = run(ChangeKind::Install, &[], &[install(demo.clone())], true, &[spec("demo:sessions")], false).expect("plan");
    assert_eq!(states(&planned, "demo"), [("sessions", GrantState::Given)]);
    assert_eq!(planned.new_grants["demo"], asked_of(&demo));

    // An upgrade with the same ask keeps the stored grant.
    let now = [installed(asking_sessions("demo"), asked_of(&demo))];
    let next = CompiledManifest { version: "1.1.0".to_owned(), ..asking_sessions("demo") };
    let planned = run(ChangeKind::Upgrade, &now, &[upgrade(next)], true, &[], false).expect("plan");
    assert_eq!(states(&planned, "demo"), [("sessions", GrantState::Kept)]);

    let refused = GrantSpec::parse("demo:session").expect_err("no such capability");
    assert!(refused.details[0].contains("sessions"), "{refused:?}");
}

#[test]
fn a_downgrade_is_checked_as_an_upgrade() {
    let now = [installed(crm("1.2.0", &["api.example.com"], false), stored(&["api.example.com"], false))];
    let down = [Change::Downgrade(crm("1.0.0", &["api.example.com"], true), "{}".to_owned())];
    let planned = run(ChangeKind::Downgrade, &now, &down, true, &[], false).expect("plan");
    assert_eq!(states(&planned, "crm"), [("fetch", GrantState::Kept), ("sql", GrantState::Missing)]);
}

/// A downgrade to a version that asks for fewer capabilities drops the grants that it does not ask.
#[test]
fn a_downgrade_that_asks_for_less_drops_the_extra_grants() {
    let now = [installed(crm("1.2.0", &["api.example.com"], true), stored(&["api.example.com"], true))];
    let down = [Change::Downgrade(crm("1.0.0", &["api.example.com"], false), "{}".to_owned())];
    let planned = run(ChangeKind::Downgrade, &now, &down, true, &[], false).expect("plan");
    assert_eq!(states(&planned, "crm"), [("fetch", GrantState::Kept)]);
    assert_eq!(planned.new_grants["crm"], Grants { fetch: hosts(&["api.example.com"]), sql: false, listen: Vec::new(), sessions: None });
}

#[test]
fn an_asked_pattern_that_could_never_match_is_refused() {
    // The manifest validator refuses these too; the plan checks again because it also reads stored manifests and the
    // ask is stored as a grant, where a pattern that never matches would sit unused.
    for bad in [
        "API.example.com",
        "api.example.com.",
        "api.example.com:8443",
        "api.example.com/path",
        "*.API.example.com",
        "**",
        "",
        "*.[::1]",
        "*.127.0.0.1",
    ] {
        let refused = run(ChangeKind::Install, &[], &[install(crm("1.0.0", &[bad], false))], true, &[], false).expect_err(bad);
        assert_eq!(refused.code, "manifest_capability", "{bad}");
        assert!(refused.details[0].contains("crm"), "{refused:?}");
    }
    for good in ["*", "api.example.com", "*.example.com", "127.0.0.1", "localhost"] {
        assert!(run(ChangeKind::Install, &[], &[install(crm("1.0.0", &[good], false))], true, &[], false).is_ok(), "{good}");
    }
}
