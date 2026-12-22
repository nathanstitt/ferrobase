//! The keys `pkg.<package>.<key>` of settings and secrets (Task 3 of part 4b).

use std::{collections::BTreeMap, os::unix::fs::PermissionsExt as _};

use ferrobase_config::{ConfigFile, ConfigWarning, EnvSource, EnvValues, Layers, PackageKey, Place, Raw, Registry, Source, test_keys};
use serde_json::json;

fn crm_keys() -> Vec<PackageKey> {
    vec![PackageKey { key: "syncDays".into(), secret: false }, PackageKey { key: "apiKey".into(), secret: true }]
}
fn registry() -> Registry {
    let mut registry = Registry::new(test_keys()).unwrap();
    registry.add_package_keys("crm", &crm_keys()).unwrap();
    registry
}
fn env(process: &[(&str, &str)]) -> EnvValues {
    let map = process.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>();
    EnvValues::new(map, BTreeMap::new())
}
fn file(dir: &std::path::Path, text: &str) -> ConfigFile {
    let path = dir.join("ferrobase.toml");
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    ConfigFile::read(&path).unwrap()
}
fn with_env(name: &str) -> Layers {
    Layers { env: env(&[(name, "7")]), ..Layers::default() }
}
fn with_file(dir: &std::path::Path, text: &str) -> Layers {
    Layers { file: Some(file(dir, text)), ..Layers::default() }
}
fn text(raw: Option<(Raw, Source)>) -> (String, Source) {
    match raw.unwrap() {
        (Raw::Texts(items), source) => (items.join(","), source),
        (Raw::Json(value), source) => (value.as_str().map_or_else(|| value.to_string(), str::to_string), source),
    }
}

#[test]
fn k1_env_names_of_package_keys() {
    let registry = registry();
    assert_eq!(Registry::env_name("pkg.crm.syncDays"), "FERROBASE_PKG_CRM_SYNC_DAYS");
    let sync = registry.spec("pkg.crm.syncDays").unwrap();
    assert_eq!((sync.place, sync.package), (Place::Start, Some("crm")));
    let api = registry.spec("pkg.crm.apiKey").unwrap();
    assert_eq!((api.place, api.package), (Place::Secret, Some("crm")));
    assert_eq!(registry.spec("probe.number").unwrap().package, None);
    assert_eq!(registry.by_env_name("FERROBASE_PKG_CRM_SYNC_DAYS").map(|info| info.key), Some("pkg.crm.syncDays"));
    assert_eq!(registry.secret_keys().collect::<Vec<_>>(), vec!["pkg.crm.apiKey", "probe.secret"]);
    assert_eq!(registry.package_names().collect::<Vec<_>>(), vec!["crm"]);
}

#[test]
fn k1_a_bad_key_a_repeated_key_and_a_repeated_package_are_refused() {
    let mut registry = registry();
    let bad = |key: &str| vec![PackageKey { key: key.into(), secret: false }];
    assert!(registry.add_package_keys("crm", &bad("other")).is_err(), "a package added two times");
    for key in ["Bad", "a.b.c.d", "", "x-y"] {
        assert!(registry.add_package_keys("mail", &bad(key)).is_err(), "{key}");
    }
    for package in ["Mail", "a.b", "", "my_pkg"] {
        assert!(registry.add_package_keys(package, &bad("port")).is_err(), "{package}");
    }
    let twice = vec![PackageKey { key: "port".into(), secret: false }, PackageKey { key: "port".into(), secret: true }];
    assert!(registry.add_package_keys("mail", &twice).is_err(), "a key given two times");
    // `KiB` is one word, so `maxKiB` and `maxKib` have one env name.
    let same_env = vec![PackageKey { key: "maxKiB".into(), secret: false }, PackageKey { key: "maxKib".into(), secret: false }];
    assert!(registry.add_package_keys("mail", &same_env).is_err());
    assert_eq!(registry.package_names().collect::<Vec<_>>(), vec!["crm"], "an error leaves the registry as it was");
    assert!(registry.spec("pkg.mail.port").is_none());
    registry.add_package_keys("mail", &bad("port")).unwrap();
    assert_eq!(registry.package_names().collect::<Vec<_>>(), vec!["crm", "mail"], "the twin passes");
    assert!(registry.keys().any(|info| info.key == "pkg.mail.port"));
}

#[test]
fn k2_values_from_env_file_and_package_json() {
    let registry = registry();
    let dir = ferrobase_testlog::private_tempdir();
    let from_env = with_env("FERROBASE_PKG_CRM_SYNC_DAYS");
    from_env.check(&registry).unwrap();
    assert_eq!(
        text(from_env.raw(&registry, "pkg.crm.syncDays")),
        ("7".to_string(), Source::Env("FERROBASE_PKG_CRM_SYNC_DAYS".into(), EnvSource::Process))
    );
    let from_file = with_file(dir.path(), "[pkg.crm]\nsyncDays = 9\n");
    from_file.check(&registry).unwrap();
    let (value, source) = text(from_file.raw(&registry, "pkg.crm.syncDays"));
    assert_eq!(value, "9");
    assert!(matches!(source, Source::File(_)));
    let from_package = Layers { package_json: json!({"ferrobase": {"pkg": {"crm": {"syncDays": "11"}}}}), ..Layers::default() };
    from_package.check(&registry).unwrap();
    assert_eq!(text(from_package.raw(&registry, "pkg.crm.syncDays")), ("11".to_string(), Source::Package));
    assert!(from_package.raw(&registry, "pkg.crm.apiKey").is_none(), "a secret has no value here");
}

#[test]
fn k3_an_undeclared_key_of_an_added_package_stops() {
    let registry = registry();
    let dir = ferrobase_testlog::private_tempdir();
    let error = with_env("FERROBASE_PKG_CRM_SYNC_DAYZ").check_packages(&registry).unwrap_err();
    assert!(error.message.contains("FERROBASE_PKG_CRM_SYNC_DAYZ"), "{error}");
    let error = with_file(dir.path(), "pkg.crm.other = 1\n").check_packages(&registry).unwrap_err();
    assert!(error.message.contains("pkg.crm.other"), "{error}");
    let flag = Layers { set_flags: vec![("pkg.crm.other".into(), "1".into())], ..Layers::default() };
    let error = flag.check_packages(&registry).unwrap_err();
    assert!(error.message.contains("pkg.crm.other") && error.message.contains("--set"), "{error}");
    let package = Layers { package_json: json!({"ferrobase": {"pkg": {"crm": {"other": 1}}}}), ..Layers::default() };
    let error = package.check_packages(&registry).unwrap_err();
    assert!(error.message.contains("pkg.crm.other") && error.message.contains("package.json"), "{error}");
    // The twins with a declared key pass with no warning.
    assert_eq!(with_env("FERROBASE_PKG_CRM_SYNC_DAYS").check_packages(&registry).unwrap(), vec![]);
    assert_eq!(with_file(dir.path(), "pkg.crm.syncDays = 1\n").check_packages(&registry).unwrap(), vec![]);
    let flag = Layers { set_flags: vec![("pkg.crm.syncDays".into(), "1".into())], ..Layers::default() };
    assert_eq!(flag.check_packages(&registry).unwrap(), vec![]);
    let package = Layers { package_json: json!({"ferrobase": {"pkg": {"crm": {"syncDays": 1}}}}), ..Layers::default() };
    assert_eq!(package.check_packages(&registry).unwrap(), vec![]);
    assert_eq!(Layers::default().check_packages(&registry).unwrap(), vec![]);
}

#[test]
fn k4_a_key_of_another_package_warns() {
    let registry = registry();
    let dir = ferrobase_testlog::private_tempdir();
    let from_file = with_file(dir.path(), "pkg.mail.port = 25\n").check_packages(&registry).unwrap();
    assert_eq!(from_file.len(), 1);
    assert_eq!(from_file[0].code, "unknown_package_setting");
    assert!(from_file[0].message.contains("pkg.mail.port"), "{}", from_file[0].message);
    let from_env: Vec<ConfigWarning> = with_env("FERROBASE_PKG_MAIL_PORT").check_packages(&registry).unwrap();
    assert_eq!(from_env.len(), 1);
    assert_eq!(from_env[0].code, "unknown_package_setting");
    assert!(from_env[0].message.contains("FERROBASE_PKG_MAIL_PORT"), "{}", from_env[0].message);
}

#[test]
fn k5_the_early_check_skips_pkg() {
    let registry = Registry::new(test_keys()).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let layers = Layers {
        env: env(&[("FERROBASE_PKG_CRM_X", "1")]),
        file: Some(file(dir.path(), "pkg.crm.syncDays = 1\n")),
        set_flags: vec![("pkg.crm.syncDays".into(), "1".into())],
        package_json: json!({"ferrobase": {"pkg": {"crm": {"syncDays": 1, "apiKey": "x"}}}}),
        ..Layers::default()
    };
    layers.check(&registry).unwrap();
    let twin = with_file(dir.path(), "nope.key = 1\n");
    assert!(twin.check(&registry).is_err());
}

#[test]
fn k6_a_secret_is_refused_in_the_file_a_flag_and_package_json() {
    let registry = registry();
    let dir = ferrobase_testlog::private_tempdir();
    let error = with_file(dir.path(), "pkg.crm.apiKey = \"x\"\n").check_packages(&registry).unwrap_err();
    assert!(error.message.contains("pkg.crm.apiKey") && error.message.contains("is a secret"), "{error}");
    assert!(!error.message.contains("\"x\""));
    let error = with_file(dir.path(), "[pkg.crm]\napiKey = \"x\"\n").check_packages(&registry).unwrap_err();
    assert!(error.message.contains("is a secret"), "{error}");
    let flag = Layers { set_flags: vec![("pkg.crm.apiKey".into(), "x".into())], ..Layers::default() };
    assert!(flag.check_packages(&registry).unwrap_err().message.contains("is a secret"));
    let package = Layers { package_json: json!({"ferrobase": {"pkg": {"crm": {"apiKey": "x"}}}}), ..Layers::default() };
    assert!(package.check_packages(&registry).unwrap_err().message.contains("is a secret"));
    // The twin: the env gives the secret.
    let from_env = with_env("FERROBASE_PKG_CRM_API_KEY");
    assert_eq!(from_env.check_packages(&registry).unwrap(), vec![]);
    assert_eq!(
        from_env.secret_source(&registry, "pkg.crm.apiKey"),
        Some(Source::Env("FERROBASE_PKG_CRM_API_KEY".into(), EnvSource::Process))
    );
}

#[test]
fn k8_a_value_on_the_section_pkg_is_an_error() {
    let registry = registry();
    let dir = ferrobase_testlog::private_tempdir();
    let error = with_file(dir.path(), "pkg = 1\n").check_packages(&registry).unwrap_err();
    assert!(error.message.contains("pkg"), "{error}");
    let error = with_file(dir.path(), "pkg.crm = 1\n").check_packages(&registry).unwrap_err();
    assert!(error.message.contains("pkg.crm"), "{error}");
    // The twin: the key of an unknown package is a warning.
    assert_eq!(with_file(dir.path(), "pkg.mail.port = 1\n").check_packages(&registry).unwrap().len(), 1);
}

fn keys(names: &[&str]) -> Vec<PackageKey> {
    names.iter().map(|name| PackageKey { key: (*name).into(), secret: false }).collect()
}

/// K2 (plan mail-2, ruling 2): a dotted key has the env name of its parts; two keys of one env name and a key below
/// another key are refused, and so is each key of another form. Each refusal has a twin that passes.
#[test]
fn env_names_of_dotted_keys() {
    let mut registry = Registry::new(test_keys()).unwrap();
    registry.add_package_keys("mailproto", &keys(&["relay.host", "queue.perDomain"])).unwrap();
    assert_eq!(Registry::env_name("pkg.mailproto.queue.perDomain"), "FERROBASE_PKG_MAILPROTO_QUEUE_PER_DOMAIN");
    assert_eq!(
        registry.by_env_name("FERROBASE_PKG_MAILPROTO_QUEUE_PER_DOMAIN").map(|info| info.key),
        Some("pkg.mailproto.queue.perDomain")
    );
    assert_eq!(registry.by_env_name("FERROBASE_PKG_MAILPROTO_RELAY_HOST").map(|info| info.key), Some("pkg.mailproto.relay.host"));

    let refusal = |names: &[&str]| Registry::new(test_keys()).unwrap().add_package_keys("mailproto", &keys(names)).unwrap_err().message;
    let message = refusal(&["relay.host", "relayHost"]);
    assert!(message.contains("one env name"), "{message}");
    for names in [["relay", "relay.host"], ["relay.host", "relay"]] {
        let message = refusal(&names);
        assert!(message.contains("is below the key"), "{names:?}: {message}");
    }
    let long = "a".repeat(49);
    for bad in ["a..b", ".a", "a.", "a.B", "a.b.c.d", "a.1b", long.as_str()] {
        let message = refusal(&[bad]);
        assert!(message.contains("1 to 3 parts"), "{bad}: the message names the form: {message}");
    }
    // The twins.
    let longest = "a".repeat(48);
    for good in [&["relay.host", "relay.port"][..], &["relay", "relays.host"], &["a.b.c"], &[longest.as_str()]] {
        Registry::new(test_keys()).unwrap().add_package_keys("mailproto", &keys(good)).unwrap();
    }
}

/// K3 (plan mail-2, B1): a TOML table is a path to its leaves, so `[pkg.mailproto.relay]` with `host` sets the dotted key.
/// A value on `pkg.mailproto.relay` is a key that is not declared.
#[test]
fn a_toml_table_gives_the_dotted_key() {
    let mut registry = Registry::new(test_keys()).unwrap();
    registry.add_package_keys("mailproto", &keys(&["relay.host"])).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let layers = with_file(dir.path(), "[pkg.mailproto.relay]\nhost = \"smtp.test\"\n");
    assert_eq!(layers.check_packages(&registry).unwrap(), vec![]);
    let (value, source) = text(layers.raw(&registry, "pkg.mailproto.relay.host"));
    assert_eq!(value, "smtp.test");
    assert!(matches!(source, Source::File(_)));
    let error = with_file(dir.path(), "pkg.mailproto.relay = 1\n").check_packages(&registry).unwrap_err();
    assert!(error.message.contains("pkg.mailproto.relay") && error.message.contains("is not a key of the package"), "{error}");
}

#[test]
fn k6_the_early_check_still_refuses_a_core_secret_in_the_file() {
    let registry = registry();
    let dir = ferrobase_testlog::private_tempdir();
    let layers = with_file(dir.path(), "probe.secret = \"x\"\n");
    assert!(layers.check(&registry).unwrap_err().message.contains("is a secret"));
}
