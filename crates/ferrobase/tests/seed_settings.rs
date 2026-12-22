//! The keys `seed.clock`, `seed.env` and `seed.limitMs` (plan 4d, Task 6, rulings 13, 18, 46): library tests, no server.
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt as _, time::Duration};

use ferrobase::{
    AuthStart,
    seed_settings::{seed_env_of, seed_limit_of, seed_start_of},
    serve_settings,
};
use ferrobase_config::{EnvValues, Layers};
use ferrobase_data::seed::SeedStart;
use serde_json::json;

/// The layers of a data directory that holds `ferrobase.toml` with `text`.
fn from_file(dir: &std::path::Path, text: &str) -> Layers {
    let path = dir.join("ferrobase.toml");
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let start = AuthStart { flags: vec![("http.publicUrl".into(), "https://a.example".into())], ..Default::default() };
    serve_settings::layers(dir, None, None, &start).unwrap()
}

fn from_env(name: &str, value: &str) -> Layers {
    Layers { env: EnvValues::new(BTreeMap::from([(name.to_string(), value.to_string())]), BTreeMap::new()), ..Layers::default() }
}

#[test]
fn both_registries_have_the_keys() {
    for registry in [serve_settings::registry().unwrap(), serve_settings::dev_registry().unwrap()] {
        for key in ["seed.clock", "seed.env", "seed.limitMs"] {
            assert!(registry.spec(key).is_some(), "{key}");
        }
    }
}

/// Ruling 18: `fixed` is the default; `today` comes from the env, the file or `package.json`; another value is refused
/// with the key and the place.
#[test]
fn the_clock() {
    let registry = serve_settings::registry().unwrap();
    assert_eq!(seed_start_of(&Layers::default(), &registry).unwrap(), SeedStart::Fixed);
    assert_eq!(seed_start_of(&from_env("FERROBASE_SEED_CLOCK", "today"), &registry).unwrap(), SeedStart::Today);
    assert_eq!(seed_start_of(&from_env("FERROBASE_SEED_CLOCK", "fixed"), &registry).unwrap(), SeedStart::Fixed);
    let dir = ferrobase_testlog::private_tempdir();
    let file = from_file(dir.path(), "[seed]\nclock = \"today\"\n");
    file.check(&registry).unwrap();
    assert_eq!(seed_start_of(&file, &registry).unwrap(), SeedStart::Today);
    let package = Layers { package_json: json!({ "ferrobase": { "seed": { "clock": "today" } } }), ..Layers::default() };
    package.check(&registry).unwrap();
    assert_eq!(seed_start_of(&package, &registry).unwrap(), SeedStart::Today);
    let error = format!("{:#}", seed_start_of(&from_env("FERROBASE_SEED_CLOCK", "tomorrow"), &registry).unwrap_err());
    assert!(error.contains("seed.clock") && error.contains("FERROBASE_SEED_CLOCK") && error.contains("fixed"), "{error}");
    assert!(!error.contains("tomorrow"), "no value in the text: {error}");
}

/// Ruling 13: `--env` first, then `seed.env`, then the default of the command; the name has the grammar.
#[test]
fn the_environment() {
    let registry = serve_settings::registry().unwrap();
    let none = Layers::default();
    assert_eq!(seed_env_of(None, &none, &registry, "dev").unwrap().as_str(), "dev");
    let set = from_env("FERROBASE_SEED_ENV", "demo");
    assert_eq!(seed_env_of(None, &set, &registry, "dev").unwrap().as_str(), "demo");
    assert_eq!(seed_env_of(Some("staging-2"), &set, &registry, "dev").unwrap().as_str(), "staging-2", "the flag wins");
    let package = Layers { package_json: json!({ "ferrobase": { "seed": { "env": "ci" } } }), ..Layers::default() };
    assert_eq!(seed_env_of(None, &package, &registry, "test").unwrap().as_str(), "ci");
    for bad in ["Test", "1a", "a_b", "", &"a".repeat(33)] {
        let error = format!("{:#}", seed_env_of(Some(bad), &none, &registry, "dev").unwrap_err());
        assert!(error.contains("seed_env_name") && error.contains("--env"), "{bad}: {error}");
    }
    let error = format!("{:#}", seed_env_of(None, &from_env("FERROBASE_SEED_ENV", "No"), &registry, "dev").unwrap_err());
    assert!(error.contains("seed_env_name") && error.contains("FERROBASE_SEED_ENV"), "{error}");
    assert_eq!(seed_env_of(Some(&"a".repeat(32)), &none, &registry, "dev").unwrap().as_str().len(), 32, "32 characters pass");
}

/// Ruling 46: `--seed-limit-ms` first, then `seed.limitMs`, then 600,000 ms; 1 to 86,400,000.
#[test]
fn the_limit() {
    let registry = serve_settings::registry().unwrap();
    let none = Layers::default();
    assert_eq!(seed_limit_of(None, &none, &registry).unwrap(), Duration::from_millis(600_000));
    let set = from_env("FERROBASE_SEED_LIMIT_MS", "5000");
    assert_eq!(seed_limit_of(None, &set, &registry).unwrap(), Duration::from_millis(5000));
    assert_eq!(seed_limit_of(Some(7000), &set, &registry).unwrap(), Duration::from_millis(7000), "the flag wins");
    let package = Layers { package_json: json!({ "ferrobase": { "seed": { "limitMs": 9000 } } }), ..Layers::default() };
    assert_eq!(seed_limit_of(None, &package, &registry).unwrap(), Duration::from_millis(9000));
    assert_eq!(seed_limit_of(Some(1), &none, &registry).unwrap(), Duration::from_millis(1));
    assert_eq!(seed_limit_of(Some(86_400_000), &none, &registry).unwrap(), Duration::from_millis(86_400_000));
    for flag in [0, 86_400_001] {
        let error = format!("{:#}", seed_limit_of(Some(flag), &none, &registry).unwrap_err());
        assert!(error.contains("invalid_config") && error.contains("--seed-limit-ms"), "{flag}: {error}");
    }
    for text in ["0", "86400001", "ten", "-1"] {
        let error = format!("{:#}", seed_limit_of(None, &from_env("FERROBASE_SEED_LIMIT_MS", text), &registry).unwrap_err());
        assert!(error.contains("invalid_config") && error.contains("seed.limitMs"), "{text}: {error}");
    }
}
