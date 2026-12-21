//! The registry of keys: the env names, the rules of the key set and the lists.

use ferrobase_config::{KeySpec, Level, Place, Registry};

const fn start(key: &'static str) -> KeySpec {
    KeySpec { key, place: Place::Start, repeat: false, level: Level::Org }
}

#[test]
fn r1_env_names_follow_the_rule_of_1c() {
    assert_eq!(Registry::env_name("serverCode.writeRuntimes"), "FERROBASE_SERVER_CODE_WRITE_RUNTIMES");
    assert_eq!(Registry::env_name("auth.argon2.memoryKiB"), "FERROBASE_AUTH_ARGON2_MEMORY_KIB");
    assert_eq!(Registry::env_name("http.publicUrl"), "FERROBASE_HTTP_PUBLIC_URL");
}

#[test]
fn r2_a_key_once_and_no_key_below_a_key() {
    let twice = Registry::new([start("a.b"), start("a.b")]).err().unwrap();
    assert!(twice.message.contains("a.b"), "{}", twice.message);
    let below = Registry::new([start("a.b"), start("a.b.c")]).err().unwrap();
    assert!(below.message.contains("a.b.c"), "{}", below.message);
    let one_env = Registry::new([start("a.bC"), start("a.b.c")]).err().unwrap();
    assert!(one_env.message.contains("a.bC") && one_env.message.contains("FERROBASE_A_B_C"), "{}", one_env.message);
    assert!(Registry::new([start("one")]).is_err(), "a key has two parts at least");
}

#[test]
fn r2b_the_section_pkg_is_for_packages() {
    for key in ["pkg.crm.syncDays", "pkg.x", "pkgX.y"] {
        let error = Registry::new([start(key)]).err().unwrap_or_else(|| panic!("{key} was accepted"));
        assert!(error.message.contains(key), "{}", error.message);
    }
    assert!(Registry::new([start("pk.x"), start("pkgs.y")]).is_ok(), "the twin: other sections pass");
}

#[test]
fn r3_section_names_and_families() {
    let mut registry = Registry::new([start("serverCode.writeRuntimes"), start("auth.roles")]).unwrap();
    registry.allow_env_family("FERROBASE_AUTH_PROVIDER_", "_CLIENT_SECRET");
    assert!(registry.is_section_env_name("FERROBASE_SERVER_CODE_WRITE_RUNTIME"));
    assert!(!registry.is_section_env_name("FERROBASE_PUBLIC_X"));
    assert!(!registry.is_section_env_name("FERROBASE_SECRET_KEY"));
    assert!(!registry.is_section_env_name("FERROBASE_TEST_HOLD_MAIN"));
    assert!(registry.is_family_env_name("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET"));
    assert_eq!(registry.by_env_name("FERROBASE_AUTH_ROLES").map(|spec| spec.key), Some("auth.roles"));
}

#[test]
fn r4_a_section_prefix_inside_another_is_refused() {
    let error = Registry::new([start("foo.a"), start("fooBar.b")]).err().unwrap();
    assert!(error.message.contains("fooBar"), "{}", error.message);
}

#[test]
fn r6_the_form_of_a_key_is_checked() {
    for key in ["a..b", "a.B", "a.1b", "A.b", "a.b-c", "a.", ".b"] {
        let error = Registry::new([start(key)]).err().unwrap_or_else(|| panic!("{key} must be refused"));
        assert!(error.message.contains(key), "{}", error.message);
    }
    assert!(Registry::new([start("a.b1C2")]).is_ok(), "the twin: a digit and a capital after the first letter fit");
}

#[test]
fn r7_the_unit_kib_is_one_word() {
    assert_eq!(Registry::env_name("a.memoryKiB"), "FERROBASE_A_MEMORY_KIB");
    assert_eq!(Registry::env_name("a.memoryKib"), "FERROBASE_A_MEMORY_KIB");
    assert_eq!(Registry::env_name("a.maxKiBLimit"), "FERROBASE_A_MAX_KIB_LIMIT");
    assert_eq!(Registry::env_name("a.kibble"), "FERROBASE_A_KIBBLE");
}

#[test]
fn r8_a_name_that_is_not_in_a_family() {
    let mut registry = Registry::new([start("auth.roles")]).unwrap();
    registry.allow_env_family("FERROBASE_AUTH_PROVIDER_", "_CLIENT_SECRET");
    assert!(registry.is_family_env_name("FERROBASE_AUTH_PROVIDER_G_CLIENT_SECRET"), "the twin: one letter between fits");
    assert!(!registry.is_family_env_name("FERROBASE_AUTH_PROVIDER__CLIENT_SECRET"), "an empty middle");
    assert!(!registry.is_family_env_name("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_ID"), "a wrong suffix");
    assert!(!registry.is_family_env_name("FERROBASE_AUTH_OTHER_GOOGLE_CLIENT_SECRET"), "a wrong prefix");
    assert!(!registry.is_family_env_name("FERROBASE_AUTH_PROVIDER_CLIENT_SECRET"), "the prefix and the suffix overlap");
}

#[test]
fn r9_an_error_shows_its_message() {
    let error = Registry::new([start("a.b"), start("a.b")]).err().unwrap();
    assert_eq!(error.to_string(), error.message);
    assert!(!error.message.is_empty());
    let boxed: Box<dyn std::error::Error> = Box::new(error.clone());
    assert_eq!(boxed.to_string(), error.message);
}

#[test]
fn a_repeated_secret_key_is_listed_apart() {
    let keys = [
        KeySpec { key: "a.token", place: Place::Secret, repeat: false, level: Level::Org },
        KeySpec { key: "a.tokens", place: Place::Secret, repeat: true, level: Level::Org },
        KeySpec { key: "a.list", place: Place::Deployment, repeat: true, level: Level::Shard },
    ];
    let registry = Registry::new(keys).unwrap();
    assert_eq!(registry.repeat_secret_keys().collect::<Vec<_>>(), vec!["a.tokens"]);
    assert_eq!(registry.secret_keys().collect::<Vec<_>>(), vec!["a.token", "a.tokens"]);
}

#[test]
fn r5_secret_keys_are_listed() {
    let registry = Registry::new(ferrobase_config::test_keys()).unwrap();
    let secrets: Vec<_> = registry.secret_keys().collect();
    assert_eq!(secrets, vec!["probe.secret"]);
    assert_eq!(registry.keys().count(), 4);
}
