//! The layers of sources: their order and their checks (Task 4 of part 1e-1).

use std::{collections::BTreeMap, os::unix::fs::PermissionsExt as _, path::PathBuf};

use ferrobase_config::{ConfigFile, EnvSource, EnvValues, KeySpec, Layers, Level, Place, Raw, Registry, Source, test_keys};
use serde_json::json;

fn env(process: &[(&str, &str)], file: &[(&str, &str)]) -> EnvValues {
    let map = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>();
    EnvValues::new(map(process), map(file))
}
fn file(dir: &std::path::Path, text: &str) -> ConfigFile {
    let path = dir.join("ferrobase.toml");
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    ConfigFile::read(&path).unwrap()
}
fn text(raw: Option<(Raw, Source)>) -> (String, Source) {
    match raw.unwrap() {
        (Raw::Texts(items), source) => (items.join(","), source),
        (Raw::Json(value), source) => (value.to_string(), source),
    }
}
const MARKER: &str = "fb-marker-secret-value-7c21";

/// The key is of the section `seed`: `package.json` is read only below a top key of the one list (`AppKey`).
#[test]
fn l1_sources_in_order() {
    let dir = ferrobase_testlog::private_tempdir();
    let mut keys = test_keys();
    keys.push(KeySpec { key: "seed.number", place: Place::Start, repeat: false, level: Level::Org });
    let registry = Registry::new(keys).unwrap();
    let mut layers = Layers {
        flags: vec![("seed.number".into(), "1".into())],
        env: env(&[("FERROBASE_SEED_NUMBER", "2")], &[("FERROBASE_SEED_NUMBER", "3")]),
        file: Some(file(dir.path(), "seed.number = 4\n")),
        package_json: json!({"ferrobase": {"seed": {"number": 5}}}),
        ..Layers::default()
    };
    layers.check(&registry).unwrap();
    assert_eq!(text(layers.raw(&registry, "seed.number")), ("1".to_string(), Source::Flag("--set seed.number".into())));
    layers.flags.clear();
    assert_eq!(
        text(layers.raw(&registry, "seed.number")),
        ("2".to_string(), Source::Env("FERROBASE_SEED_NUMBER".into(), EnvSource::Process))
    );
    layers.env = env(&[], &[("FERROBASE_SEED_NUMBER", "3")]);
    assert_eq!(text(layers.raw(&registry, "seed.number")), ("3".to_string(), Source::Env("FERROBASE_SEED_NUMBER".into(), EnvSource::File)));
    layers.env = env(&[], &[]);
    let (value, source) = text(layers.raw(&registry, "seed.number"));
    assert_eq!(value, "4");
    assert!(matches!(source, Source::File(_)));
    layers.file = None;
    assert_eq!(text(layers.raw(&registry, "seed.number")), ("5".to_string(), Source::Package));
    layers.package_json = json!(null);
    assert!(layers.raw(&registry, "seed.number").is_none());
}

#[test]
fn l2_a_deployment_key_never_reads_package_json() {
    let registry = Registry::new(test_keys()).unwrap();
    let layers = Layers { package_json: json!({"ferrobase": {"probe": {"host": "a"}}}), ..Layers::default() };
    let error = layers.check(&registry).err().unwrap();
    assert!(error.message.contains("probe.host"), "{}", error.message);
    assert!(layers.raw(&registry, "probe.host").is_none());
    let twin = Layers { flags: vec![("probe.host".into(), "a".into())], ..Layers::default() };
    twin.check(&registry).unwrap();
    assert_eq!(text(twin.raw(&registry, "probe.host")).0, "a", "the twin: a flag gives a deployment key");
    // The same below a section that the layers read (`seed` is in `AppKey`): the refusal and no read.
    let mut keys = test_keys();
    keys.push(KeySpec { key: "seed.host", place: Place::Deployment, repeat: false, level: Level::Org });
    let listed = Registry::new(keys).unwrap();
    let layers = Layers { package_json: json!({"ferrobase": {"seed": {"host": "a"}}}), ..Layers::default() };
    let error = layers.check(&listed).err().unwrap();
    assert!(error.message.contains("seed.host"), "{}", error.message);
    assert!(layers.raw(&listed, "seed.host").is_none());
}

#[test]
fn l3_a_secret_only_from_the_env_and_never_as_a_value() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = Registry::new(test_keys()).unwrap();
    let wrong = [
        Layers { flags: vec![("probe.secret".into(), MARKER.into())], ..Layers::default() },
        Layers { file: Some(file(dir.path(), &format!("probe.secret = \"{MARKER}\"\n"))), ..Layers::default() },
        Layers { package_json: json!({"ferrobase": {"probe": {"secret": MARKER}}}), ..Layers::default() },
    ];
    for layers in &wrong {
        let error = layers.check(&registry).err().unwrap();
        assert!(error.message.contains("probe.secret") && error.message.contains("FERROBASE_PROBE_SECRET"), "{}", error.message);
        assert!(error.message.contains("ferrobase config secret set"), "{}", error.message);
        assert!(!error.message.contains(MARKER), "{}", error.message);
        assert!(!layers.raw(&registry, "probe.secret").is_some_and(|(raw, _)| raw == Raw::Texts(vec![MARKER.into()])));
    }
    let right = Layers { env: env(&[], &[("FERROBASE_PROBE_SECRET", MARKER)]), ..Layers::default() };
    right.check(&registry).unwrap();
    assert!(right.raw(&registry, "probe.secret").is_none(), "a secret value never leaves through the layers");
    assert_eq!(right.secret_source(&registry, "probe.secret"), Some(Source::Env("FERROBASE_PROBE_SECRET".into(), EnvSource::File)));
}

#[test]
fn l4_repeat_and_unknown_flags() {
    let registry = Registry::new(test_keys()).unwrap();
    let twice = Layers { flags: vec![("probe.number".into(), "1".into()), ("probe.number".into(), "2".into())], ..Layers::default() };
    assert!(twice.check(&registry).err().unwrap().message.contains("more than one time"));
    let named_and_set = Layers {
        flags: vec![("probe.number".into(), "1".into()), ("probe.number".into(), "2".into())],
        flag_names: [("probe.number".to_string(), "--probe-number".to_string())].into(),
        ..Layers::default()
    };
    let error = named_and_set.check(&registry).err().unwrap();
    assert!(error.message.contains("more than one time") && error.message.contains("probe.number"), "{}", error.message);
    assert!(!error.message.contains('2'), "{}", error.message);
    let list = Layers { flags: vec![("probe.list".into(), "a".into()), ("probe.list".into(), "b".into())], ..Layers::default() };
    list.check(&registry).unwrap();
    assert_eq!(text(list.raw(&registry, "probe.list")).0, "a,b");
    let unknown = Layers { flags: vec![("probe.nothing".into(), MARKER.into())], ..Layers::default() };
    let error = unknown.check(&registry).err().unwrap();
    assert!(error.message.contains("probe.nothing"), "{}", error.message);
    assert!(!error.message.contains(MARKER), "{}", error.message);
}

#[test]
fn l5_unknown_names_of_a_section_stop_and_others_pass() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = Registry::new(test_keys()).unwrap();
    let typo = Layers { env: env(&[("FERROBASE_PROBE_NUMBR", "1")], &[]), ..Layers::default() };
    let error = typo.check(&registry).err().unwrap();
    assert!(error.message.contains("FERROBASE_PROBE_NUMBR") && error.message.contains("process environment"), "{}", error.message);
    let other = Layers {
        env: env(&[("FERROBASE_PUBLIC_X", "1"), ("FERROBASE_SECRET_KEY", "k"), ("FERROBASE_TEST_HOLD_MAIN", "1")], &[]),
        ..Layers::default()
    };
    other.check(&registry).unwrap();
    let in_file = Layers { file: Some(file(dir.path(), "probe.numbr = 1\n")), ..Layers::default() };
    let error = in_file.check(&registry).err().unwrap();
    assert!(error.message.contains("probe.numbr") && error.message.contains("ferrobase.toml"), "{}", error.message);
}

#[test]
fn l6_a_json_key_is_one_string_and_debug_holds_no_value() {
    let dir = ferrobase_testlog::private_tempdir();
    let mut keys = test_keys();
    keys.push(KeySpec { key: "probe.csp", place: Place::Start, repeat: false, level: Level::Org });
    let registry = Registry::new(keys).unwrap();
    let table = Layers { file: Some(file(dir.path(), "[probe.csp]\nscript-src = [\"'self'\"]\n")), ..Layers::default() };
    let error = table.check(&registry).err().unwrap();
    assert!(error.message.contains("probe.csp") && error.message.contains("one JSON string"), "{}", error.message);
    let string = Layers { file: Some(file(dir.path(), "probe.csp = '{\"script-src\": [\"https://a.example\"]}'\n")), ..Layers::default() };
    string.check(&registry).unwrap();
    let layers = Layers {
        flags: vec![("probe.number".into(), MARKER.into())],
        env: env(&[("FERROBASE_PROBE_SECRET", MARKER)], &[]),
        file: Some(file(dir.path(), "probe.number = 1\n")),
        package_json: json!({"ferrobase": {"probe": {"list": [MARKER]}}}),
        ..Layers::default()
    };
    let debug = format!("{layers:?}");
    assert!(!debug.contains(MARKER), "{debug}");
    for shown in ["probe.number", "FERROBASE_PROBE_SECRET", "ferrobase.toml", "package.json"] {
        assert!(debug.contains(shown), "the twin: {shown} is shown: {debug}");
    }
    let raw = format!("{:?}", Raw::Texts(vec![MARKER.into(), "b".into()]));
    assert!(!raw.contains(MARKER) && raw.contains("Texts") && raw.contains('2'), "{raw}");
    let json_raw = format!("{:?}", Raw::Json(json!({"a": MARKER})));
    assert!(!json_raw.contains(MARKER) && json_raw.contains("Json"), "{json_raw}");
}

#[test]
fn l7_a_source_in_the_words_of_a_message() {
    assert_eq!(Source::Flag("--public-url".into()).describe("http.publicUrl"), "the flag --public-url");
    assert_eq!(Source::Flag("--set probe.number".into()).describe("probe.number"), "the flag --set probe.number");
    assert_eq!(
        Source::Env("FERROBASE_PROBE_NUMBER".into(), EnvSource::Process).describe("probe.number"),
        "FERROBASE_PROBE_NUMBER of the process environment"
    );
    assert_eq!(
        Source::Env("FERROBASE_PROBE_NUMBER".into(), EnvSource::File).describe("probe.number"),
        "FERROBASE_PROBE_NUMBER of the .env file"
    );
    assert_eq!(Source::File(PathBuf::from("/d/ferrobase.toml")).describe("probe.number"), "/d/ferrobase.toml (the configuration file)");
    assert_eq!(Source::Package.describe("probe.number"), "package.json ferrobase.probe.number");
    assert_eq!(Source::Default.describe("probe.number"), "the default");
}

#[test]
fn l8_a_named_flag_names_itself_in_the_source() {
    let registry = Registry::new(test_keys()).unwrap();
    let layers = Layers {
        flags: vec![("probe.number".into(), "1".into())],
        flag_names: [("probe.number".to_string(), "--probe-number".to_string())].into(),
        ..Layers::default()
    };
    layers.check(&registry).unwrap();
    assert_eq!(text(layers.raw(&registry, "probe.number")), ("1".to_string(), Source::Flag("--probe-number".into())));
    let error = Layers { flags: vec![("probe.secret".into(), MARKER.into())], flag_names: layers.flag_names.clone(), ..Layers::default() }
        .check(&registry)
        .err()
        .unwrap();
    assert!(error.message.contains("the flag --set probe.secret"), "{}", error.message);
}

#[test]
fn l8b_a_set_flag_does_not_take_the_name_of_the_named_flag() {
    let registry = Registry::new(test_keys()).unwrap();
    let names: BTreeMap<String, String> = [("probe.number".to_string(), "--probe-number".to_string())].into();
    let set = Layers { set_flags: vec![("probe.number".into(), "1".into())], flag_names: names.clone(), ..Layers::default() };
    set.check(&registry).unwrap();
    assert_eq!(text(set.raw(&registry, "probe.number")), ("1".to_string(), Source::Flag("--set probe.number".into())));
    let both = Layers {
        flags: vec![("probe.number".into(), "1".into())],
        set_flags: vec![("probe.number".into(), "2".into())],
        flag_names: names,
        ..Layers::default()
    };
    let message = both.check(&registry).err().unwrap().message;
    assert!(message.contains("probe.number") && message.contains("more than one time"), "{message}");
    let list =
        Layers { flags: vec![("probe.list".into(), "a".into())], set_flags: vec![("probe.list".into(), "b".into())], ..Layers::default() };
    list.check(&registry).unwrap();
    assert_eq!(text(list.raw(&registry, "probe.list")).0, "a,b", "a list key takes each flag");
}

#[test]
fn l9_the_shapes_of_a_file() {
    let dir = ferrobase_testlog::private_tempdir();
    let mut keys = test_keys();
    keys.push(KeySpec { key: "probe.csp", place: Place::Start, repeat: false, level: Level::Org });
    let registry = Registry::new(keys).unwrap();
    let ok = Layers { file: Some(file(dir.path(), "[probe]\nnumber = 1\nlist = [\"a\", \"b\"]\n")), ..Layers::default() };
    ok.check(&registry).unwrap();
    assert_eq!(text(ok.raw(&registry, "probe.list")).0, "a,b");
    assert_eq!(text(ok.raw(&registry, "probe.number")).0, "1");
    let refused = [
        ("[probe.number]\nx = 1\n", "probe.number"),
        ("probe.csp.script-src = [\"a\"]\n", "probe.csp"),
        ("[nothing]\nx = 1\n", "nothing"),
        ("probe.secret = \"x\"\n", "probe.secret"),
    ];
    for (toml, key) in refused {
        let layers = Layers { file: Some(file(dir.path(), toml)), ..Layers::default() };
        let error = layers.check(&registry).err().unwrap_or_else(|| panic!("{toml} must be refused"));
        assert!(error.message.contains(key) && error.message.contains("ferrobase.toml"), "{toml}: {}", error.message);
    }
    let table = Layers { file: Some(file(dir.path(), "[probe.number]\nx = 1\n")), ..Layers::default() };
    assert!(table.raw(&registry, "probe.number").is_none(), "a table is no value");
}

#[test]
fn l10_a_family_name_and_the_names_of_the_env_file() {
    let mut registry = Registry::new(test_keys()).unwrap();
    registry.allow_env_family("FERROBASE_PROBE_ID_", "_SECRET");
    let family = Layers { env: env(&[("FERROBASE_PROBE_ID_G_SECRET", MARKER)], &[]), ..Layers::default() };
    family.check(&registry).unwrap();
    let typo = Layers { env: env(&[], &[("FERROBASE_PROBE_NUMBR", "1")]), ..Layers::default() };
    let error = typo.check(&registry).err().unwrap();
    assert!(error.message.contains("FERROBASE_PROBE_NUMBR") && error.message.contains(".env file"), "{}", error.message);
}

#[test]
fn l11_the_source_of_a_secret() {
    let registry = Registry::new(test_keys()).unwrap();
    let both = Layers { env: env(&[("FERROBASE_PROBE_SECRET", "a")], &[("FERROBASE_PROBE_SECRET", "b")]), ..Layers::default() };
    assert_eq!(both.secret_source(&registry, "probe.secret"), Some(Source::Env("FERROBASE_PROBE_SECRET".into(), EnvSource::Process)));
    assert_eq!(Layers::default().secret_source(&registry, "probe.secret"), None);
    assert_eq!(both.secret_source(&registry, "probe.number"), None, "a key that is not a secret has no secret source");
    assert_eq!(both.secret_source(&registry, "probe.nothing"), None);
}

#[test]
fn l12_a_key_of_another_section_in_package_json_is_not_checked_here() {
    let mut keys = test_keys();
    keys.push(KeySpec { key: "seed.number", place: Place::Start, repeat: false, level: Level::Org });
    let registry = Registry::new(keys).unwrap();
    let layers =
        Layers { package_json: json!({"ferrobase": {"other": {"x": 1}, "seed": {"number": 2}}, "name": "app"}), ..Layers::default() };
    layers.check(&registry).unwrap();
    assert!(layers.raw(&registry, "probe.number").is_none());
    assert_eq!(text(layers.raw(&registry, "seed.number")), ("2".to_string(), Source::Package), "the twin: a key of the registry is read");
}

/// Fix G: the check of the section `pkg` refuses a `ferrobase` that is not an object; the start never reads it.
#[test]
fn check_packages_refuses_a_ferrobase_that_is_not_an_object() {
    let registry = Registry::new(test_keys()).unwrap();
    for wrong in [json!({"ferrobase": []}), json!({"ferrobase": "x"}), json!({"ferrobase": 1})] {
        let layers = Layers { package_json: wrong, ..Layers::default() };
        let message = layers.check_packages(&registry).err().unwrap().message;
        assert!(message.contains("package.json ferrobase must be an object"), "{message}");
    }
    let twin = Layers { package_json: json!({"ferrobase": {"pkg": {}}}), ..Layers::default() };
    twin.check_packages(&registry).unwrap();
}

#[test]
fn l13_a_name_that_is_not_a_key_is_not_printed() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = Registry::new(test_keys()).unwrap();
    let marker = "fb-marker-token-7c23";
    let in_file = Layers { file: Some(file(dir.path(), &format!("{marker} = true\n"))), ..Layers::default() };
    let message = in_file.check(&registry).err().unwrap().message;
    assert!(!message.contains(marker) && message.contains("ferrobase.toml"), "{message}");
    let in_flag = Layers { flags: vec![(marker.to_string(), "x".to_string())], ..Layers::default() };
    let message = in_flag.check(&registry).err().unwrap().message;
    assert!(!message.contains(marker), "{message}");
    let named = Layers { flags: vec![("probe.nope".to_string(), "x".to_string())], ..Layers::default() };
    assert!(named.check(&registry).err().unwrap().message.contains("probe.nope"), "a key of the key form is named");
}

/// Final review M4: the refusal of a secret key in the file comes before the other checks of the file.
#[test]
fn l14_a_secret_in_the_file_is_refused_before_an_unknown_key() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = Registry::new(test_keys()).unwrap();
    let layers = Layers { file: Some(file(dir.path(), &format!("aaa.b = 1\n[probe]\nsecret = \"{MARKER}\"\n"))), ..Layers::default() };
    let message = layers.check(&registry).err().unwrap().message;
    assert!(message.contains("probe.secret") && message.contains("ferrobase config secret set"), "{message}");
    assert!(!message.contains(MARKER), "{message}");
}

/// Final review M9: the text for a deployment key in `package.json` names each other place.
#[test]
fn l15_a_deployment_key_in_package_json_names_the_file() {
    let registry = Registry::new(test_keys()).unwrap();
    let layers = Layers { package_json: json!({"ferrobase": {"probe": {"host": "x"}}}), ..Layers::default() };
    let message = layers.check(&registry).err().unwrap().message;
    assert!(message.contains("probe.host") && message.contains("configuration file"), "{message}");
}

/// Dev ignores the env names of the keys that it does not use, and still refuses a name that is no key.
#[test]
fn l16_ignored_env_names_pass_and_other_names_of_the_section_stop() {
    let mut registry = Registry::new(test_keys()).unwrap();
    let layers = Layers { env: env(&[("FERROBASE_PROBE_NUMBR", "1")], &[]), ..Layers::default() };
    assert!(layers.check(&registry).is_err(), "the twin: without the ignore the name stops");
    registry.ignore_env_of(["probe.numbr"]);
    layers.check(&registry).unwrap();
    let other = Layers { env: env(&[("FERROBASE_PROBE_NUMBX", "1")], &[]), ..Layers::default() };
    assert!(other.check(&registry).is_err());
}

/// One exact env name of a section is allowed (1e-6 ruling 3); a name that only starts with it still stops.
#[test]
fn an_allowed_env_name_is_not_refused() {
    let mut registry = Registry::new(test_keys()).unwrap();
    let layers = Layers { env: env(&[("FERROBASE_PROBE_KEY", "mk-allowed")], &[]), ..Layers::default() };
    assert!(layers.check(&registry).is_err(), "the twin: without the allowance the name stops");
    registry.allow_env_name("FERROBASE_PROBE_KEY");
    assert!(registry.is_allowed_env_name("FERROBASE_PROBE_KEY"));
    layers.check(&registry).unwrap();
    let file_layers = Layers { env: env(&[], &[("FERROBASE_PROBE_KEY", "mk-allowed")]), ..Layers::default() };
    file_layers.check(&registry).unwrap();
    assert!(!registry.is_allowed_env_name("FERROBASE_PROBE_KEYS"));
    let longer = Layers { env: env(&[("FERROBASE_PROBE_KEYS", "mk-allowed")], &[]), ..Layers::default() };
    let error = longer.check(&registry).expect_err("the longer name still stops").to_string();
    assert!(error.contains("FERROBASE_PROBE_KEYS") && !error.contains("mk-allowed"), "{error}");
}

/// Fix G: `package.json` is read only below a top key of the one list (`AppKey`); the auth load refuses each other
/// top key, so no part reads a value that the start refuses.
#[test]
fn a_key_of_a_section_not_in_the_list_is_not_read_from_package_json() {
    let mut keys = test_keys();
    keys.push(KeySpec { key: "zzz.x", place: Place::Start, repeat: false, level: Level::Org });
    keys.push(KeySpec { key: "seed.x", place: Place::Start, repeat: false, level: Level::Org });
    let registry = Registry::new(keys).unwrap();
    let layers = Layers { package_json: json!({"ferrobase": {"zzz": {"x": 1}, "seed": {"x": 2}}}), ..Layers::default() };
    assert!(layers.raw(&registry, "zzz.x").is_none());
    assert_eq!(text(layers.raw(&registry, "seed.x")), ("2".to_string(), Source::Package), "the twin: a section of the list is read");
}

/// The key is `seed.number`, as in `l1_sources_in_order`: `package.json` is read only below a top key of `AppKey`.
#[test]
fn a_stored_value_is_below_the_file_and_above_package_json() {
    let dir = ferrobase_testlog::private_tempdir();
    let mut keys = test_keys();
    keys.push(KeySpec { key: "seed.number", place: Place::Start, repeat: false, level: Level::Org });
    let registry = Registry::new(keys).unwrap();
    let mut layers = Layers {
        stored: [("seed.number".to_string(), Raw::Texts(vec!["5".into()]))].into(),
        package_json: json!({"ferrobase": {"seed": {"number": 7}}}),
        ..Layers::default()
    };
    assert_eq!(layers.raw(&registry, "seed.number"), Some((Raw::Texts(vec!["5".into()]), Source::Stored)));
    layers.file = Some(file(dir.path(), "seed.number = 6\n"));
    let (value, source) = text(layers.raw(&registry, "seed.number"));
    assert_eq!(value, "6");
    assert!(matches!(source, Source::File(_)));
    layers.env = env(&[("FERROBASE_SEED_NUMBER", "2")], &[]);
    assert_eq!(
        text(layers.raw(&registry, "seed.number")),
        ("2".to_string(), Source::Env("FERROBASE_SEED_NUMBER".into(), EnvSource::Process))
    );
    layers.flags = vec![("seed.number".into(), "1".into())];
    assert_eq!(text(layers.raw(&registry, "seed.number")), ("1".to_string(), Source::Flag("--set seed.number".into())));
    layers.flags.clear();
    layers.env = env(&[], &[]);
    layers.file = None;
    layers.stored.clear();
    assert_eq!(text(layers.raw(&registry, "seed.number")), ("7".to_string(), Source::Package));
}

#[test]
fn a_stored_value_serves_a_deployment_key_and_never_a_secret() {
    let registry = Registry::new(test_keys()).unwrap();
    let layers = Layers {
        stored: [("probe.host".to_string(), Raw::Texts(vec!["a".into()])), ("probe.secret".to_string(), Raw::Texts(vec![MARKER.into()]))]
            .into(),
        ..Layers::default()
    };
    layers.check(&registry).unwrap();
    assert_eq!(layers.raw(&registry, "probe.host"), Some((Raw::Texts(vec!["a".into()]), Source::Stored)));
    assert!(layers.raw(&registry, "probe.secret").is_none(), "a secret value never leaves through the layers");
    assert!(layers.secret_source(&registry, "probe.secret").is_none());
}

#[test]
fn drop_stored_removes_only_the_named_keys() {
    let value = |key: &str| (key.to_string(), Raw::Texts(vec!["1".into()]));
    let mut layers = Layers {
        stored: [value("probe.number"), value("probe.host"), value("probe.list")].into(),
        flags: vec![("probe.number".into(), "2".into())],
        ..Layers::default()
    };
    layers.drop_stored(&["probe.number", "probe.list", "probe.nothing"]);
    assert_eq!(layers.stored.keys().collect::<Vec<_>>(), ["probe.host"]);
    assert_eq!(layers.flags.len(), 1, "another layer keeps its value");
}

#[test]
fn the_stored_source_is_the_database_in_a_message() {
    assert_eq!(Source::Stored.describe("probe.number"), "the database");
}

#[test]
fn the_debug_of_layers_names_no_stored_value() {
    let layers = Layers {
        stored: [("probe.number".to_string(), Raw::Texts(vec![MARKER.into()]))].into(),
        stored_ignored: [("probe.list".to_string(), MARKER.to_string())].into(),
        ..Layers::default()
    };
    let shown = format!("{layers:?}");
    assert!(shown.contains("probe.number") && shown.contains("probe.list"), "{shown}");
    assert!(!shown.contains(MARKER), "{shown}");
}
