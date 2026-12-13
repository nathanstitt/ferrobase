//! The keys of `serve` and the configuration file (Task 6 of part 1e-1): library tests, no server.
use std::os::unix::fs::PermissionsExt as _;

use ferrobase::{
    AuthStart,
    serve_settings::{self, ServeGiven},
};

/// A start whose data directory holds `ferrobase.toml` with `text`.
fn config(dir: &std::path::Path, text: &str) -> AuthStart {
    let path = dir.join("ferrobase.toml");
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    AuthStart { flags: vec![("http.publicUrl".into(), "https://a.example".into())], env_file: None, config: None, ..Default::default() }
}

#[test]
fn s1_the_file_sets_serve_and_server_code_and_a_flag_wins() {
    let dir = tempfile::tempdir().unwrap();
    let start = config(
        dir.path(),
        "[http]\nport = 9001\nsourceMaps = true\n[serverCode]\nwriteRuntimes = 3\nsharedThreads = 1\n[retention]\ntombstoneDays = 30\n",
    );
    let registry = serve_settings::registry().unwrap();
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    let values = serve_settings::resolve(&ServeGiven::default(), &layers, &registry).unwrap();
    assert_eq!(values.port, 9001);
    assert!(values.source_maps);
    assert_eq!(values.retention.tombstones, std::time::Duration::from_secs(30 * 24 * 3600));
    let mut flags = ferrobase::ServerCodeFlags::default();
    let filled = flags.fill_from(&layers, &registry).unwrap();
    let code = flags.settings_with_sources(&filled).unwrap();
    assert_eq!((code.write_runtimes, code.shared_threads), (3, 1));
    let given = ServeGiven { port: Some(9100), ..ServeGiven::default() };
    assert_eq!(serve_settings::resolve(&given, &layers, &registry).unwrap().port, 9100);
    let prebuilt = ServeGiven { prebuilt: true, ..ServeGiven::default() };
    let error = format!("{:#}", serve_settings::resolve(&prebuilt, &layers, &registry).err().unwrap());
    assert!(error.contains("http.sourceMaps") && error.contains("--prebuilt") && error.contains("ferrobase.toml"), "{error}");
}

#[test]
fn s2_a_wrong_value_names_the_key_and_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let start = config(dir.path(), "[serverCode]\nwriteRuntimes = 0\n");
    let registry = serve_settings::registry().unwrap();
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    let mut flags = ferrobase::ServerCodeFlags::default();
    let error = format!("{:#}", flags.fill_from(&layers, &registry).err().unwrap());
    assert!(error.contains("serverCode.writeRuntimes") && error.contains("ferrobase.toml"), "{error}");
    let start = config(dir.path(), "[serverCode]\njobRetryBaseMs = 5000\njobRetryMaxMs = 1000\n");
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    let mut flags = ferrobase::ServerCodeFlags::default();
    let filled = flags.fill_from(&layers, &registry).unwrap();
    let error = format!("{:#}", flags.settings_with_sources(&filled).err().unwrap());
    assert!(error.contains("--job-retry-base-ms") && error.contains("(from ") && error.contains("ferrobase.toml"), "{error}");
    // The twin: `settings()` has no source, so the same values give the message of today.
    let plain = format!("{:#}", flags.settings().err().unwrap());
    assert!(plain.contains("--job-retry-base-ms") && !plain.contains("(from "), "{plain}");
}

#[test]
fn s3_the_registry_holds_each_flag_of_serve_once() {
    let registry = serve_settings::registry().unwrap();
    let keys: Vec<_> = registry.keys().map(|spec| spec.key).collect();
    assert_eq!(keys.iter().filter(|key| key.starts_with("serverCode.")).count(), 25);
    assert_eq!(keys.len(), 44 + 25 + 9);
    assert!(registry.spec("serverCode.jobRetryBaseMs").is_some());
    assert_eq!(registry.secret_keys().count(), 0, "the shipped registry has no test key");
}

#[test]
fn s4_an_env_typo_of_server_code_stops_and_the_env_wins_over_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let start = config(dir.path(), "[serverCode]\nhookDepth = 4\n");
    let registry = serve_settings::registry().unwrap();
    let mut layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    layers.env =
        ferrobase_config::EnvValues::new([("FERROBASE_SERVER_CODE_HOOK_DEPTH".to_string(), "6".to_string())].into(), Default::default());
    layers.check(&registry).unwrap();
    let mut flags = ferrobase::ServerCodeFlags::default();
    let filled = flags.fill_from(&layers, &registry).unwrap();
    assert_eq!(flags.settings_with_sources(&filled).unwrap().hook_depth, 6);
    layers.env =
        ferrobase_config::EnvValues::new([("FERROBASE_SERVER_CODE_HOOK_DEPT".to_string(), "6".to_string())].into(), Default::default());
    assert!(layers.check(&registry).err().unwrap().message.contains("FERROBASE_SERVER_CODE_HOOK_DEPT"));
}

#[test]
fn s6_a_set_flag_is_named_as_set_and_a_named_flag_as_itself() {
    let dir = tempfile::tempdir().unwrap();
    let registry = serve_settings::registry().unwrap();
    let load = |start: &AuthStart| {
        let layers = serve_settings::layers(dir.path(), None, None, start).unwrap();
        ferrobase_auth::settings::AuthSettings::load(&layers, &registry).err().unwrap().message
    };
    let named = AuthStart { flags: vec![("http.publicUrl".into(), "nope".into())], ..Default::default() };
    let message = load(&named);
    assert!(message.contains("the flag --public-url"), "{message}");
    let set = AuthStart { set: vec![("http.publicUrl".into(), "nope".into())], ..Default::default() };
    let message = load(&set);
    assert!(message.contains("the flag --set http.publicUrl") && !message.contains("the flag --public-url"), "{message}");
    let both = AuthStart {
        flags: vec![("http.publicUrl".into(), "https://a.example".into())],
        set: vec![("http.publicUrl".into(), "https://b.example".into())],
        ..Default::default()
    };
    let message = load(&both);
    assert!(message.contains("http.publicUrl") && message.contains("more than one time"), "{message}");
}

#[test]
fn s7_each_flag_of_server_code_is_a_key() {
    use clap::Args as _;
    let command = ferrobase::ServerCodeFlags::augment_args(clap::Command::new("t"));
    let flags: Vec<String> = command.get_arguments().filter_map(|arg| arg.get_long().map(str::to_string)).collect();
    assert!(!flags.is_empty());
    let registry = serve_settings::registry().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let layers = serve_settings::layers(dir.path(), None, None, &AuthStart::default()).unwrap();
    for flag in &flags {
        assert!(layers.flag_names.values().any(|named| named == &format!("--{flag}")), "--{flag} has no key");
    }
    for spec in ferrobase::ServerCodeSettings::KEYS {
        assert!(registry.spec(spec.key).is_some());
        assert!(
            layers.flag_names.get(spec.key).is_some_and(|named| flags.iter().any(|flag| named == &format!("--{flag}"))),
            "{} has no flag",
            spec.key
        );
    }
}
