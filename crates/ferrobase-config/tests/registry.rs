//! The registry of keys: the env names, the rules of the key set and the lists.

use ferrobase_config::{KeySpec, Place, Registry};

const fn start(key: &'static str) -> KeySpec {
    KeySpec { key, place: Place::Start, repeat: false }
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
fn r5_secret_keys_are_listed() {
    let registry = Registry::new(ferrobase_config::test_keys()).unwrap();
    let secrets: Vec<_> = registry.secret_keys().collect();
    assert_eq!(secrets, vec!["probe.secret"]);
    assert_eq!(registry.keys().count(), 4);
}
