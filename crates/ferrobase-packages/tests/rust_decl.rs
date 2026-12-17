//! The declaration of a Rust package and its check (plan 4b, Task 1).

use std::time::Duration;

use ferrobase_js::{Cardinality, RegistryDecl, RegistryForm, ValueFault};
use ferrobase_packages::manifest::{ConfigType, ManifestError, PackageKind, compile_js};
use ferrobase_packages::rust::{
    CapabilitiesDecl, EmbeddedMigration, KeyDecl, ListenerDecl, PackageDecl, compile_rust, duration_ms, full_key,
};
use serde_json::{Value, json};

fn accept(_: &Value) -> Result<(), ValueFault> {
    Ok(())
}

const HEADER: &str = "-- ferrobase migration, format 1\n-- up\nCREATE TABLE _demo_state(id TEXT PRIMARY KEY);\n";

const HOOKS: RegistryDecl = RegistryDecl {
    name: "demo.hooks",
    form: RegistryForm::Function,
    cardinality: Cardinality::Many,
    check: accept,
    limit: Duration::from_secs(5),
    max_entries: 8,
    failure: "a failed hook is skipped",
};

const GOOD: PackageDecl = PackageDecl {
    name: "demo",
    version: "1.2.0",
    crate_name: "demo-crate",
    description: "A demo package",
    peer_versions: &[],
    schema: Some(r#"{"formatVersion":6,"collections":{}}"#),
    migrations: &[EmbeddedMigration { name: "0001_init.sql", sql: HEADER }],
    private_tables: &["_demo_state"],
    registries: &[HOOKS],
    config: &[
        KeyDecl { key: "greeting", key_type: ConfigType::String, default: Some("\"hi\""), description: "The greeting" },
        KeyDecl { key: "window", key_type: ConfigType::Duration, default: Some("\"5m\""), description: "The window" },
    ],
    secrets: &[KeyDecl { key: "token", key_type: ConfigType::String, default: None, description: "The token" }],
    required: &["token"],
    listeners: &[ListenerDecl { name: "greet", port: 7070 }],
    top_level_paths: &["/.well-known/demo"],
    capabilities: CapabilitiesDecl { fetch: &[], sql: false },
    has_seed: false,
};

fn refused(decl: &PackageDecl) -> ManifestError {
    compile_rust(decl).expect_err("the decl is refused")
}

#[test]
fn a_good_decl_compiles() {
    let manifest = compile_rust(&GOOD).expect("GOOD compiles");
    assert_eq!(manifest.kind, PackageKind::Rust);
    assert_eq!(manifest.name, "demo");
    assert_eq!(manifest.version, "1.2.0");
    assert_eq!(manifest.description, "A demo package");
    assert!(manifest.peer_versions.is_empty());
    assert!(manifest.optional_peers.is_empty());
    assert!(manifest.peer_sources.is_empty());
    assert!(manifest.schema.is_none() && manifest.migrations.is_none() && manifest.server.is_none() && manifest.seed.is_none());
    assert_eq!(manifest.config.keys().map(String::as_str).collect::<Vec<_>>(), ["greeting", "window"]);
    assert_eq!(manifest.config["window"].default, Some(json!("5m")));
    assert_eq!(manifest.config["greeting"].default, Some(json!("hi")));
    assert_eq!(manifest.secrets.keys().map(String::as_str).collect::<Vec<_>>(), ["token"]);
    assert_eq!(manifest.secrets["token"].description, "The token");
    assert_eq!(manifest.client, ferrobase_packages::manifest::ClientParts::default());
    assert!(manifest.native_modules.is_empty());
    assert_eq!(manifest.capabilities.listen, ["greet"]);
    let text = manifest.to_json().expect("json");
    let back: ferrobase_packages::manifest::CompiledManifest = serde_json::from_str(&text).expect("parses back");
    assert_eq!(back, manifest);
    assert_eq!(serde_json::from_str::<Value>(&text).expect("value"), serde_json::to_value(&manifest).expect("value"));
}

#[test]
fn a_peer_and_a_hyphenated_listener_compile() {
    let decl = PackageDecl { peer_versions: &[("other", "^1.0")], listeners: &[ListenerDecl { name: "mail-imap", port: 143 }], ..GOOD };
    let manifest = compile_rust(&decl).expect("compiles");
    assert_eq!(manifest.peer_versions.get("other").map(String::as_str), Some("^1.0"));
    assert_eq!(manifest.required_peers(), ["other"]);
    assert_eq!(manifest.capabilities.listen, ["mail-imap"]);
}

#[test]
fn each_field_has_its_code() {
    const DUP_CONFIG: [KeyDecl; 2] = [
        KeyDecl { key: "greeting", key_type: ConfigType::String, default: None, description: "One" },
        KeyDecl { key: "greeting", key_type: ConfigType::String, default: None, description: "Two" },
    ];
    let cases: Vec<(&str, PackageDecl, &str, &str)> = vec![
        ("name with a capital", PackageDecl { name: "Demo", ..GOOD }, "manifest_name", "name"),
        ("reserved name", PackageDecl { name: "test", ..GOOD }, "manifest_name", "name"),
        ("version", PackageDecl { version: "1.2", ..GOOD }, "manifest_version", "version"),
        ("description", PackageDecl { description: "", ..GOOD }, "manifest_description", "description"),
        ("peer ferrobase", PackageDecl { peer_versions: &[("ferrobase", "*")], ..GOOD }, "manifest_peers", "peerVersions"),
        ("peer range", PackageDecl { peer_versions: &[("x", "not a range")], ..GOOD }, "manifest_range", "peerVersions.x"),
        ("own peer", PackageDecl { peer_versions: &[("demo", "*")], ..GOOD }, "manifest_peers", "peerVersions"),
        (
            "config key",
            PackageDecl {
                config: &[KeyDecl { key: "Greeting", key_type: ConfigType::String, default: None, description: "G" }],
                required: &[],
                ..GOOD
            },
            "manifest_key",
            "config",
        ),
        ("config key twice", PackageDecl { config: &DUP_CONFIG, required: &[], ..GOOD }, "manifest_key", "config.greeting"),
        (
            "secret of a type other than string",
            PackageDecl { secrets: &[KeyDecl { key: "token", key_type: ConfigType::Int, default: None, description: "T" }], ..GOOD },
            "manifest_key",
            "secrets.token",
        ),
        (
            "secret with a default",
            PackageDecl {
                secrets: &[KeyDecl { key: "token", key_type: ConfigType::String, default: Some("\"x\""), description: "T" }],
                ..GOOD
            },
            "manifest_key",
            "secrets.token",
        ),
        (
            "key in config and in secrets",
            PackageDecl {
                secrets: &[KeyDecl { key: "greeting", key_type: ConfigType::String, default: None, description: "T" }],
                required: &[],
                ..GOOD
            },
            "manifest_key",
            "secrets.greeting",
        ),
        (
            "default that is not JSON",
            PackageDecl {
                config: &[KeyDecl { key: "greeting", key_type: ConfigType::String, default: Some("{"), description: "G" }],
                ..GOOD
            },
            "manifest_key",
            "config.greeting.default",
        ),
        (
            "default of the wrong JSON type",
            PackageDecl {
                config: &[KeyDecl { key: "days", key_type: ConfigType::Int, default: Some("\"30\""), description: "D" }],
                ..GOOD
            },
            "manifest_key",
            "config.days.default",
        ),
        (
            "duration default of another form",
            PackageDecl {
                config: &[KeyDecl { key: "window", key_type: ConfigType::Duration, default: Some("\"5 minutes\""), description: "W" }],
                ..GOOD
            },
            "manifest_key",
            "config.window.default",
        ),
        ("required names no key", PackageDecl { required: &["nope"], ..GOOD }, "manifest_required", "required"),
        ("required config key with a default", PackageDecl { required: &["greeting"], ..GOOD }, "manifest_required", "required"),
        (
            "private table of another package",
            PackageDecl { private_tables: &["_other_state"], ..GOOD },
            "manifest_private_table",
            "privateTables",
        ),
        (
            "private table twice",
            PackageDecl { private_tables: &["_demo_state", "_demo_state"], ..GOOD },
            "manifest_private_table",
            "privateTables",
        ),
        (
            "registry of another package",
            PackageDecl { registries: &[RegistryDecl { name: "other.hooks", ..HOOKS }], ..GOOD },
            "manifest_registry",
            "registries",
        ),
        (
            "registry that the catalogue refuses",
            PackageDecl { registries: &[RegistryDecl { max_entries: 0, ..HOOKS }], ..GOOD },
            "manifest_registry",
            "registries",
        ),
        (
            "listener name",
            PackageDecl { listeners: &[ListenerDecl { name: "Greet", port: 7070 }], ..GOOD },
            "manifest_listener",
            "listeners",
        ),
        ("listener port", PackageDecl { listeners: &[ListenerDecl { name: "greet", port: 0 }], ..GOOD }, "manifest_listener", "listeners"),
        (
            "listener twice",
            PackageDecl { listeners: &[ListenerDecl { name: "greet", port: 1 }, ListenerDecl { name: "greet", port: 2 }], ..GOOD },
            "manifest_listener",
            "listeners",
        ),
        ("path with ..", PackageDecl { top_level_paths: &["/x/../y"], ..GOOD }, "manifest_path", "topLevelPaths"),
        ("path with a trailing slash", PackageDecl { top_level_paths: &["/x/"], ..GOOD }, "manifest_path", "topLevelPaths"),
        ("path twice", PackageDecl { top_level_paths: &["/x", "/x"], ..GOOD }, "manifest_path", "topLevelPaths"),
        (
            "migration name",
            PackageDecl { migrations: &[EmbeddedMigration { name: "1_init.sql", sql: HEADER }], ..GOOD },
            "manifest_migration",
            "migrations",
        ),
        (
            "migrations out of order",
            PackageDecl {
                migrations: &[EmbeddedMigration { name: "0002_b.sql", sql: HEADER }, EmbeddedMigration { name: "0001_a.sql", sql: HEADER }],
                ..GOOD
            },
            "manifest_migration",
            "migrations",
        ),
        (
            "migration with no header",
            PackageDecl { migrations: &[EmbeddedMigration { name: "0001_init.sql", sql: "-- up\nSELECT 1;\n" }], ..GOOD },
            "manifest_migration",
            "migrations",
        ),
        ("schema", PackageDecl { schema: Some("{"), ..GOOD }, "manifest_schema", "schema"),
    ];
    assert!(!cases.is_empty());
    for (what, decl, code, field) in cases {
        let error = refused(&decl);
        assert_eq!((error.code, error.field.as_str()), (code, field), "{what}: {error}");
        assert_eq!(error.file, "rust:demo-crate", "{what}");
    }
    assert!(compile_rust(&GOOD).is_ok(), "the twin of each row");
}

#[test]
fn a_decl_refuses_more_than_256_entries_in_a_list() {
    let names = |count: usize| -> &'static [&'static str] {
        let texts: Vec<&'static str> = (0..count).map(|i| &*Box::leak(format!("_demo_t{i}").into_boxed_str())).collect();
        Box::leak(texts.into_boxed_slice())
    };
    compile_rust(&PackageDecl { private_tables: names(256), ..GOOD }).expect("256 entries pass");
    let error = refused(&PackageDecl { private_tables: names(257), ..GOOD });
    assert_eq!((error.code, error.field.as_str()), ("manifest_private_table", "privateTables"));
    assert!(error.message.contains("256"), "{error}");
}

#[test]
fn the_full_key_has_the_package_name() {
    assert_eq!(full_key("demo", "greeting"), "pkg.demo.greeting");
}

#[test]
fn durations() {
    for (text, ms) in [("250ms", 250), ("30s", 30_000), ("5m", 300_000), ("2h", 7_200_000), ("7d", 604_800_000)] {
        assert_eq!(duration_ms(text), Some(ms), "{text}");
    }
    for text in ["", "5", "5 m", "-5s", "1.5h", "5M", "9999999999999d", "999999999999d", "ms", "s"] {
        assert_eq!(duration_ms(text), None, "{text:?}");
    }
}

fn js_manifest(window: &str) -> Result<(), ManifestError> {
    let dir = tempfile::tempdir().expect("tempdir");
    let value = json!({
        "name": "notes", "version": "1.0.0", "description": "Notes", "peerVersions": {"ferrobase": "*"},
        "config": {"window": {"type": "duration", "default": window, "description": "x"}}
    });
    compile_js(dir.path(), "notes", &value.to_string()).map(|_| ())
}

#[test]
fn a_js_duration_default_is_checked() {
    let error = js_manifest("5 minutes").expect_err("a text of another form");
    assert_eq!((error.code, error.field.as_str()), ("manifest_key", "config.window.default"));
    js_manifest("5m").expect("the twin");
}
