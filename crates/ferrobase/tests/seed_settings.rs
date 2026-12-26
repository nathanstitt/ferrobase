//! The keys `seed.clock`, `seed.utcOffsetMinutes`, `seed.env` and `seed.limitMs` (plan 4d, Task 6, rulings 13, 18,
//! 46): library tests, no server.
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt as _, time::Duration};

use ferrobase::{
    AuthStart,
    seed_settings::{seed_env_of, seed_limit_of, seed_start_of, seed_utc_offset_of},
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
        for key in ["seed.clock", "seed.utcOffsetMinutes", "seed.env", "seed.limitMs"] {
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
    let now = seed_start_of(&from_env("FERROBASE_SEED_CLOCK", "now"), &registry).unwrap();
    assert_eq!((now, now.start_ms(1_234)), (SeedStart::Now, 1_234), "`now` is the system time of the run");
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

/// A day `YYYY-MM-DD` is a start of its own (its noon); a text that is not a real day of the calendar is refused with
/// `invalid_config` and the key, from each source.
#[test]
fn the_clock_takes_a_day() {
    let registry = serve_settings::registry().unwrap();
    let noon = 1_773_576_000_000; // 2026-03-15T12:00:00.000Z
    let parsed = seed_start_of(&from_env("FERROBASE_SEED_CLOCK", "2026-03-15"), &registry);
    assert!(matches!(parsed, Ok(SeedStart::Day(_))), "{parsed:?}");
    let day = parsed.unwrap();
    assert_eq!(day.start_ms(0), noon);
    let leap = seed_start_of(&from_env("FERROBASE_SEED_CLOCK", "2024-02-29"), &registry).unwrap();
    assert_eq!(leap.start_ms(0), 1_709_208_000_000);
    let package = Layers { package_json: json!({ "ferrobase": { "seed": { "clock": "2026-03-15" } } }), ..Layers::default() };
    package.check(&registry).unwrap();
    assert_eq!(seed_start_of(&package, &registry).unwrap(), day);
    let dir = ferrobase_testlog::private_tempdir();
    let file = from_file(dir.path(), "[seed]\nclock = \"2026-03-15\"\n");
    file.check(&registry).unwrap();
    assert_eq!(seed_start_of(&file, &registry).unwrap(), day);
    for bad in ["2026-13-01", "2026-02-30", "2025-02-29", "15-03-2026", "2026-3-15", "2026-03-15T00:00", "noon", ""] {
        let refused = seed_start_of(&from_env("FERROBASE_SEED_CLOCK", bad), &registry);
        assert!(refused.is_err(), "{bad}: {refused:?}");
        let error = format!("{:#}", refused.unwrap_err());
        assert!(
            error.contains("invalid_config") && error.contains("seed.clock") && error.contains("FERROBASE_SEED_CLOCK"),
            "{bad}: {error}"
        );
        assert!(error.contains("YYYY-MM-DD"), "the text names the form of a day: {error}");
    }
}

/// `seed.utcOffsetMinutes` is 0 by default; the env, the file and `package.json` (a number or a text) give it, with an
/// optional sign, from -840 to 840. Another value is refused with `invalid_config`, the key and the place, and no value.
#[test]
fn the_utc_offset() {
    let registry = serve_settings::registry().unwrap();
    assert_eq!(seed_utc_offset_of(&Layers::default(), &registry).unwrap(), 0);
    for (text, want) in [("0", 0), ("-840", -840), ("840", 840), ("+60", 60), ("-300", -300), ("+0", 0), ("060", 60)] {
        let layers = from_env("FERROBASE_SEED_UTC_OFFSET_MINUTES", text);
        assert_eq!(seed_utc_offset_of(&layers, &registry).unwrap(), want, "{text}");
    }
    for (value, want) in [(json!(-300), -300), (json!(840), 840), (json!("+60"), 60), (json!("-840"), -840)] {
        let package = Layers { package_json: json!({ "ferrobase": { "seed": { "utcOffsetMinutes": value } } }), ..Layers::default() };
        package.check(&registry).unwrap();
        assert_eq!(seed_utc_offset_of(&package, &registry).unwrap(), want, "{value}");
    }
    let dir = ferrobase_testlog::private_tempdir();
    for (text, want) in [("utcOffsetMinutes = -300", -300), ("utcOffsetMinutes = \"+60\"", 60)] {
        let file = from_file(dir.path(), &format!("[seed]\n{text}\n"));
        file.check(&registry).unwrap();
        assert_eq!(seed_utc_offset_of(&file, &registry).unwrap(), want, "{text}");
    }
    for bad in ["841", "-841", "1.5", "abc", "", "+", "-", "+-60", "60m", "99999999999"] {
        let refused = seed_utc_offset_of(&from_env("FERROBASE_SEED_UTC_OFFSET_MINUTES", bad), &registry);
        assert!(refused.is_err(), "{bad}: {refused:?}");
        let error = format!("{:#}", refused.unwrap_err());
        assert!(
            error.contains("invalid_config")
                && error.contains("seed.utcOffsetMinutes")
                && error.contains("FERROBASE_SEED_UTC_OFFSET_MINUTES"),
            "{bad}: {error}"
        );
        // A text of one character (a sign) is in any message; the longer ones must not be.
        assert!(bad.len() < 2 || !error.contains(bad), "no value in the text: {error}");
    }
    for value in [json!(841), json!(-841), json!(1.5), json!("abc"), json!(true)] {
        let package = Layers { package_json: json!({ "ferrobase": { "seed": { "utcOffsetMinutes": value } } }), ..Layers::default() };
        let refused = seed_utc_offset_of(&package, &registry);
        assert!(refused.is_err(), "{value}: {refused:?}");
        let error = format!("{:#}", refused.unwrap_err());
        assert!(error.contains("invalid_config") && error.contains("seed.utcOffsetMinutes"), "{value}: {error}");
    }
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
