//! The start-time keys of the operator functions (plan G16 PR 2, rulings 4 to 6): `operator.permissions` maps a role to
//! its operator groups, and `api.tokenStepUp` says if an API token needs a step-up grant for a change.
use std::{collections::BTreeMap, collections::BTreeSet, path::Path};

use ferrobase_auth::{
    operator::{GroupSet, OperatorGroup, TokenStepUp},
    secrets::EnvValues,
    service::Actor,
    settings::AuthSettings,
    test_support::{SettingsPatch, TestAuth},
};
use ferrobase_config::Layers;
use ferrobase_data::UserId;
use serde_json::{Value, json};

use crate::log_lines::test_log;

const PUBLIC: &str = "https://app.example.test";
const PERMISSIONS: &str = r#"{"owner": ["packages", "settings:*", "secrets:backup", "settings:pkg.crm"], "member": ["backups"]}"#;
const PERMISSIONS_ENV: &str = "FERROBASE_OPERATOR_PERMISSIONS";
const STEP_UP_ENV: &str = "FERROBASE_API_TOKEN_STEP_UP";

fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())).collect()
}

fn map(items: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs(items).into_iter().collect()
}

/// Layers with the public URL and `auth.roles = owner,member` as flags, and the given others. `file` is the `.env` file.
fn layers(more_flags: &[(&str, &str)], process: &[(&str, &str)], file: &[(&str, &str)], package_json: Value) -> Layers {
    let mut flags = pairs(&[("http.publicUrl", PUBLIC), ("auth.roles", "owner,member")]);
    flags.extend(pairs(more_flags));
    Layers {
        flags,
        flag_names: AuthSettings::flag_names(),
        env: EnvValues::new(map(process), map(file)),
        package_json,
        ..Layers::default()
    }
}

/// The layers of an org of a shard: the values of the plan of the router (or of the supervisor) in `set`, and the
/// org's own `package.json`. The supervisor gives the values of a plan as its `set` (`shard_settings.rs`).
fn shard_layers(set: &[(&str, &str)], package_json: Value) -> Layers {
    let mut layers = layers(&[], &[], &[], package_json);
    layers.set_flags = pairs(set);
    layers.set_by_supervisor = true;
    layers
}

/// A configuration file with `text`, mode 0600.
fn config_file(dir: &Path, text: &str) -> ferrobase_config::ConfigFile {
    let path = dir.join("ferrobase.toml");
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    ferrobase_config::ConfigFile::read(&path).unwrap()
}

fn load(layers: &Layers) -> AuthSettings {
    AuthSettings::load(layers, &AuthSettings::test_registry()).unwrap_or_else(|error| panic!("the settings do not load: {}", error.message))
}

fn refused(layers: &Layers) -> (String, u16, String) {
    match AuthSettings::load(layers, &AuthSettings::test_registry()) {
        Ok(_) => panic!("the settings were taken"),
        Err(error) => (error.code.to_string(), error.status, error.message),
    }
}

fn package(section: &str, member: &str, value: Value) -> Value {
    json!({ "name": "app", "ferrobase": { section: { member: value } } })
}

fn names(set: &GroupSet) -> BTreeSet<String> {
    set.names().into_iter().collect()
}

fn g(name: &str) -> OperatorGroup {
    OperatorGroup::parse(name).unwrap_or_else(|| panic!("{name} is a group"))
}

fn parse_set(items: &[&str]) -> GroupSet {
    let json = json!({ "member": items }).to_string();
    load(&layers(&[("operator.permissions", &json)], &[], &[], Value::Null)).operator_permissions.of_role("member")
}

/// Each source of the key, with the words of the source that a message names.
fn permission_sources(dir: &Path, text: &str) -> Vec<(Layers, &'static str)> {
    let mut from_file = layers(&[], &[], &[], Value::Null);
    from_file.file = Some(config_file(dir, &format!("[operator]\npermissions = '{text}'\n")));
    let package_value = serde_json::from_str(text).unwrap_or(Value::String(text.to_string()));
    vec![
        (layers(&[("operator.permissions", text)], &[], &[], Value::Null), "flag"),
        (layers(&[], &[(PERMISSIONS_ENV, text)], &[], Value::Null), "process environment"),
        (layers(&[], &[], &[(PERMISSIONS_ENV, text)], Value::Null), ".env file"),
        (from_file, "configuration file"),
        (layers(&[], &[], &[], package("operator", "permissions", package_value)), "package.json"),
    ]
}

#[test]
fn the_permissions_map_roles_to_groups_from_each_source() {
    let dir = ferrobase_testlog::private_tempdir();
    let expected: BTreeSet<String> = ["packages", "settings:*", "secrets:backup", "settings:pkg.crm"].map(String::from).into();
    for (layers, source) in permission_sources(dir.path(), PERMISSIONS) {
        let settings = load(&layers);
        assert_eq!(names(&settings.operator_permissions.of_role("owner")), expected, "{source}");
        assert!(settings.operator_permissions.of_role("member").holds(&OperatorGroup::Backups), "{source}");
        assert!(settings.operator_permissions.of_role("other").names().is_empty(), "{source}");
    }
    assert_eq!(load(&layers(&[], &[], &[], Value::Null)).operator_permissions.of_role("member").names(), Vec::<String>::new());
}

#[test]
fn a_wrong_permission_value_stops_the_start_and_names_no_value() {
    let dir = ferrobase_testlog::private_tempdir();
    let cases = [
        (r#"{"ghost": ["packages"]}"#, "ghost"),
        (r#"{"owner": ["packges"]}"#, "packges"),
        (r#"{"owner": ["settings:http"]}"#, "settings:http"),
        (r#"{"owner": ["packages", "packages"]}"#, ""),
        (r#"{"owner": "packages"}"#, ""),
        ("[1]", ""),
        ("not json", ""),
    ];
    for (value, bad) in cases {
        for (layers, source) in permission_sources(dir.path(), value) {
            let (code, status, message) = refused(&layers);
            assert_eq!((code.as_str(), status), ("invalid_config", 400), "{value} from {source}: {message}");
            assert!(message.contains("operator.permissions") && message.contains(source), "{value} from {source}: {message}");
            assert!(bad.is_empty() || !message.contains(bad), "{value} from {source} names the value: {message}");
        }
    }
}

/// A role two times in the JSON text is refused, as a group two times is: else the last list would win in silence.
/// The object of `package.json` cannot hold a key two times, so only the text sources are here.
#[test]
fn a_role_two_times_in_the_text_stops_the_start_and_names_no_value() {
    let dir = ferrobase_testlog::private_tempdir();
    let text = r#"{"owner": ["packages"], "member": ["backups"], "owner": ["mfa"]}"#;
    let sources = permission_sources(dir.path(), text);
    let texts: Vec<_> = sources.into_iter().filter(|(_, source)| *source != "package.json").collect();
    assert_eq!(texts.len(), 4);
    for (layers, source) in texts {
        let (code, status, message) = refused(&layers);
        assert_eq!((code.as_str(), status), ("invalid_config", 400), "{source}: {message}");
        assert!(message.contains("operator.permissions") && message.contains(source), "{source}: {message}");
        assert!(message.contains("names a role two times"), "{source}: {message}");
        assert!(!message.contains("owner") && !message.contains("mfa"), "{source} names the value: {message}");
    }
    // The twin: each role one time loads.
    let once = r#"{"owner": ["packages"], "member": ["backups"]}"#;
    load(&layers(&[("operator.permissions", once)], &[], &[], Value::Null));
}

#[test]
fn the_groups_hold_by_family_and_section() {
    let all = parse_set(&["settings:*"]);
    assert!(all.holds(&g("settings:backup")) && all.holds(&g("settings:pkg.crm")) && all.holds(&g("settings:*")));
    assert!(!all.holds(&g("secrets:backup")) && !all.holds(&g("packages")));
    let one = parse_set(&["settings:backup"]);
    assert!(one.holds(&g("settings:backup")) && !one.holds(&g("settings:*")) && !one.holds(&g("settings:mail")));
    assert!(one.holds_any() && one.holds_family("settings") && !one.holds_family("secrets"));
    assert!(!GroupSet::default().holds_any());
    let secrets = parse_set(&["secrets:*", "packages"]);
    assert!(secrets.holds(&g("secrets:api")) && !secrets.holds(&g("settings:api")) && !secrets.holds(&g("grants")));
    let (exact, prefixes) = parse_set(&["secrets:*", "settings:mail", "mfa"]).exact_and_prefixes();
    assert_eq!(exact.into_iter().collect::<BTreeSet<_>>(), ["settings:mail", "mfa"].map(String::from).into());
    assert_eq!(prefixes, vec!["secrets:".to_string()]);
    assert_eq!(
        names(&GroupSet::all()),
        ["packages", "grants", "backups", "restore", "settings:*", "secrets:*", "mfa"].map(String::from).into()
    );
    for name in ["packages", "grants", "backups", "restore", "mfa", "settings:*", "secrets:*", "settings:upgrades", "secrets:pkg.crm"] {
        assert_eq!(g(name).name(), name);
    }
    assert_eq!(g("settings:api").family(), "settings");
    assert_eq!(g("secrets:*").family(), "secrets");
    assert_eq!(g("restore").family(), "restore");
    for bad in
        ["", "settings", "settings:", "settings:http", "settings:pkg.", "settings:pkg.Bad", "PACKAGES", "secrets:*x", "packages:*", "mfa:x"]
    {
        assert_eq!(OperatorGroup::parse(bad), None, "{bad}");
    }
}

#[test]
fn the_token_step_up_is_required_by_default_and_off_only_when_set() {
    assert_eq!(load(&layers(&[], &[], &[], Value::Null)).api_token_step_up, TokenStepUp::Required);
    let dir = ferrobase_testlog::private_tempdir();
    let sources = |text: &str| {
        let mut from_file = layers(&[], &[], &[], Value::Null);
        from_file.file = Some(config_file(dir.path(), &format!("[api]\ntokenStepUp = \"{text}\"\n")));
        vec![
            (layers(&[("api.tokenStepUp", text)], &[], &[], Value::Null), "flag"),
            (layers(&[], &[(STEP_UP_ENV, text)], &[], Value::Null), "process environment"),
            (layers(&[], &[], &[(STEP_UP_ENV, text)], Value::Null), ".env file"),
            (from_file, "configuration file"),
            (layers(&[], &[], &[], package("api", "tokenStepUp", json!(text))), "package.json"),
        ]
    };
    for (layers, source) in sources("off") {
        assert_eq!(load(&layers).api_token_step_up, TokenStepUp::Off, "{source}");
    }
    for (layers, source) in sources("required") {
        assert_eq!(load(&layers).api_token_step_up, TokenStepUp::Required, "{source}");
    }
    for bad in ["Off", "no"] {
        for (layers, source) in sources(bad) {
            let (code, status, message) = refused(&layers);
            assert_eq!((code.as_str(), status), ("invalid_config", 400), "{bad} from {source}: {message}");
            assert!(message.contains("api.tokenStepUp") && message.contains(source), "{bad} from {source}: {message}");
        }
    }
    let (code, _, message) = refused(&layers(&[("api.tokenStepUp", "")], &[], &[], Value::Null));
    assert!(code == "invalid_config" && message.contains("api.tokenStepUp"), "{message}");
    let (code, _, message) = refused(&layers(&[], &[], &[], package("api", "tokenStepUp", json!(false))));
    assert!(code == "invalid_config" && message.contains("api.tokenStepUp"), "{message}");
}

/// Owner ruling: a plan of the router (or the supervisor of a shard) may set either key, or leave it to the org. With
/// no value from the plan, the org's own value is in force; a value from the plan wins over the org's value.
#[test]
fn a_plan_value_wins_over_the_org_and_no_plan_value_leaves_the_org_value() {
    let org_permissions = package("operator", "permissions", json!({ "member": ["backups"] }));
    let org = load(&shard_layers(&[], org_permissions.clone()));
    assert_eq!(names(&org.operator_permissions.of_role("member")), BTreeSet::from(["backups".to_string()]));
    let plan = load(&shard_layers(&[("operator.permissions", r#"{"member": ["mfa"]}"#)], org_permissions));
    assert_eq!(names(&plan.operator_permissions.of_role("member")), BTreeSet::from(["mfa".to_string()]));

    let org_step_up = package("api", "tokenStepUp", json!("off"));
    assert_eq!(load(&shard_layers(&[], org_step_up.clone())).api_token_step_up, TokenStepUp::Off);
    assert_eq!(load(&shard_layers(&[("api.tokenStepUp", "required")], org_step_up)).api_token_step_up, TokenStepUp::Required);
    let plan_off = load(&shard_layers(&[("api.tokenStepUp", "off")], package("api", "tokenStepUp", json!("required"))));
    assert_eq!(plan_off.api_token_step_up, TokenStepUp::Off);
    // A wrong value from the plan names the supervisor as its source.
    let (code, _, message) = refused(&shard_layers(&[("operator.permissions", r#"{"ghost": []}"#)], Value::Null));
    assert!(code == "invalid_config" && message.contains("supervisor") && !message.contains("ghost"), "{message}");
}

/// Owner answer O7: an `off` from `package.json` writes one warning at the start; the same value from a flag does not.
#[test]
fn the_start_warns_when_package_json_turns_the_token_step_up_off() {
    let lines = test_log("operator_settings::the_start_warns_when_package_json_turns_the_token_step_up_off");
    load(&layers(&[], &[], &[], package("api", "tokenStepUp", json!("off"))));
    let text = lines.text();
    let warned: Vec<&str> = text.lines().filter(|line| line.contains("api_token_step_up_off")).collect();
    assert_eq!(warned.len(), 1, "{text}");
    assert!(warned[0].contains("WARN") && warned[0].contains("api.tokenStepUp") && warned[0].contains("package.json"), "{}", warned[0]);
    load(&layers(&[("api.tokenStepUp", "off")], &[], &[], Value::Null));
    load(&layers(&[], &[], &[], package("api", "tokenStepUp", json!("required"))));
    let after = lines.text();
    assert_eq!(after.lines().filter(|line| line.contains("api_token_step_up_off")).count(), 1, "{after}");
}

#[tokio::test]
async fn a_superuser_holds_each_group_and_a_role_its_own() {
    let patch = SettingsPatch::default().set("auth.roles", "owner,member").set("operator.permissions", r#"{"member": ["backups"]}"#);
    let auth = TestAuth::start(patch).await;
    let user = |superuser: bool, role: &str| Actor::User {
        id: UserId::from("u1".to_string()),
        session: "s".into(),
        superuser,
        role: role.into(),
        api_token: false,
    };
    assert_eq!(names(&auth.auth().operator_groups(&user(true, "member"))), names(&GroupSet::all()));
    assert_eq!(names(&auth.auth().operator_groups(&user(false, "member"))), BTreeSet::from(["backups".to_string()]));
    assert!(auth.auth().operator_groups(&user(false, "owner")).names().is_empty());
    assert!(auth.auth().operator_groups(&Actor::Cli { uid: 0 }).names().is_empty());
    assert!(auth.auth().operator_groups(&Actor::System).names().is_empty());
    assert!(auth.auth().operator_groups(&Actor::Package { name: "crm".into() }).names().is_empty());
}
