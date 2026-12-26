//! The declaration of a Rust package and its check (plan 4b, Task 1).

use std::time::Duration;

use ferrobase_js::{Cardinality, RegistryDecl, RegistryForm, ValueFault};
use ferrobase_packages::manifest::{ClientParts, ConfigType, ManifestError, PackageKind, compile_js};
use ferrobase_packages::rust::{
    AuditDecl, AuditReaders, CapabilitiesDecl, ClientDecl, EmbeddedMigration, HelpTokenDecl, KeyDecl, ListenerDecl, ListenerTls, NavDecl,
    PackageDecl, SettingsDecl, WrappedTable, audit_registrations, compile_rust, duration_ms, full_key,
};
use ferrobase_pkg_fbtest::CLIENT_PROBE_DECL;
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
    schema: Some(r#"{"formatVersion":7,"collections":{}}"#),
    migrations: &[EmbeddedMigration { name: "0001_init.sql", sql: HEADER }],
    private_tables: &["_demo_state"],
    registries: &[HOOKS],
    config: &[
        KeyDecl { key: "greeting", key_type: ConfigType::String, default: Some("\"hi\""), description: "The greeting" },
        KeyDecl { key: "window", key_type: ConfigType::Duration, default: Some("\"5m\""), description: "The window" },
    ],
    secrets: &[KeyDecl { key: "token", key_type: ConfigType::String, default: None, description: "The token" }],
    required: &["token"],
    listeners: &[ListenerDecl { name: "greet", port: 7070, tls: ListenerTls::None }],
    top_level_paths: &["/.well-known/demo"],
    exact_paths: &[],
    capabilities: CapabilitiesDecl { fetch: &[], sql: false },
    has_seed: false,
    client: None,
    wrapped_tables: &[],
    audit: &[],
};

fn refused(decl: &PackageDecl) -> ManifestError {
    compile_rust(decl).expect_err("the decl is refused")
}

/// A valid wrapped table of `GOOD`.
const SEALED: WrappedTable = WrappedTable {
    table: "_demo_state",
    label: "state",
    select: "SELECT id, aad, value FROM _demo_state WHERE value IS NOT NULL",
    update: "UPDATE _demo_state SET value = ?1 WHERE id = ?2",
    reset: "UPDATE _demo_state SET value = NULL",
};

/// D1 (plan mail-1b, ruling 4): each rule of a wrapped table is `manifest_wrapped`; `GOOD` with one valid entry
/// compiles, and so does a `reset` that is a `DELETE` (the twins).
#[test]
fn wrapped_tables_are_checked() {
    const TWO_TABLES: &[&str] = &["_demo_state", "_demo_other"];
    let cases: Vec<(&str, PackageDecl)> = vec![
        (
            "a table that is not private",
            PackageDecl {
                wrapped_tables: &[WrappedTable {
                    table: "_demo_gone",
                    select: "SELECT id, aad, value FROM _demo_gone",
                    update: "UPDATE _demo_gone SET value = ?1 WHERE id = ?2",
                    reset: "DELETE FROM _demo_gone",
                    ..SEALED
                }],
                ..GOOD
            },
        ),
        ("a bad label", PackageDecl { wrapped_tables: &[WrappedTable { label: "Bad", ..SEALED }], ..GOOD }),
        ("an empty label", PackageDecl { wrapped_tables: &[WrappedTable { label: "", ..SEALED }], ..GOOD }),
        (
            "a select that names another table",
            PackageDecl {
                private_tables: TWO_TABLES,
                wrapped_tables: &[WrappedTable {
                    select: "SELECT s.id, s.aad, s.value FROM _demo_state s JOIN _demo_other o ON o.id = s.id",
                    ..SEALED
                }],
                ..GOOD
            },
        ),
        (
            "an update that names another table",
            PackageDecl {
                private_tables: TWO_TABLES,
                wrapped_tables: &[WrappedTable {
                    update: "UPDATE _demo_state SET value = ?1 WHERE id = (SELECT id FROM _demo_other)",
                    ..SEALED
                }],
                ..GOOD
            },
        ),
        (
            "a reset that names another table",
            PackageDecl {
                private_tables: TWO_TABLES,
                wrapped_tables: &[WrappedTable { reset: "DELETE FROM _demo_other", ..SEALED }],
                ..GOOD
            },
        ),
        (
            "an update that does not name the table",
            PackageDecl { wrapped_tables: &[WrappedTable { update: "UPDATE x SET value = ?1 WHERE id = ?2", ..SEALED }], ..GOOD },
        ),
        (
            "an update that starts with DELETE",
            PackageDecl { wrapped_tables: &[WrappedTable { update: "DELETE FROM _demo_state WHERE id = ?2", ..SEALED }], ..GOOD },
        ),
        (
            "a select that starts with UPDATE",
            PackageDecl { wrapped_tables: &[WrappedTable { select: "UPDATE _demo_state SET value = NULL", ..SEALED }], ..GOOD },
        ),
        (
            "a reset that starts with INSERT",
            PackageDecl { wrapped_tables: &[WrappedTable { reset: "INSERT INTO _demo_state (id) VALUES ('x')", ..SEALED }], ..GOOD },
        ),
        ("a table given two times", PackageDecl { wrapped_tables: &[SEALED, WrappedTable { label: "other", ..SEALED }], ..GOOD }),
    ];
    assert!(!cases.is_empty());
    for (what, decl) in cases {
        let Err(error) = compile_rust(&decl) else { panic!("{what}: the decl compiles") };
        assert_eq!((error.code, error.field.as_str()), ("manifest_wrapped", "wrappedTables"), "{what}: {error}");
        assert_eq!(error.file, "rust:demo-crate", "{what}");
    }
    compile_rust(&PackageDecl { wrapped_tables: &[SEALED], ..GOOD }).expect("one valid entry compiles");
    compile_rust(&PackageDecl { wrapped_tables: &[WrappedTable { reset: "DELETE FROM _demo_state", ..SEALED }], ..GOOD })
        .expect("a reset that deletes compiles");
    compile_rust(&PackageDecl { private_tables: TWO_TABLES, wrapped_tables: &[SEALED], ..GOOD })
        .expect("a second private table is no other table of a text");
    const OTHER: WrappedTable = WrappedTable {
        table: "_demo_other",
        select: "SELECT id, aad, value FROM _demo_other",
        update: "UPDATE _demo_other SET value = ?1 WHERE id = ?2",
        reset: "DELETE FROM _demo_other",
        ..SEALED
    };
    compile_rust(&PackageDecl { private_tables: TWO_TABLES, wrapped_tables: &[SEALED, OTHER], ..GOOD })
        .expect("the twin of a table given two times: two tables compile");
    compile_rust(&ferrobase_pkg_fbtest::DECL).expect("the decl of fbtest compiles");
    assert_eq!(ferrobase_pkg_fbtest::DECL.wrapped_tables.len(), 1, "fbtest has its wrapped table");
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
    // A decl with `client: None` has no client part (plan 4e, RC0).
    assert_eq!(manifest.client, ClientParts::default());
    assert!(manifest.native_modules.is_empty());
    assert_eq!(manifest.capabilities.listen, ["greet"]);
    let text = manifest.to_json().expect("json");
    let back: ferrobase_packages::manifest::CompiledManifest = serde_json::from_str(&text).expect("parses back");
    assert_eq!(back, manifest);
    assert_eq!(serde_json::from_str::<Value>(&text).expect("value"), serde_json::to_value(&manifest).expect("value"));
}

#[test]
fn a_peer_and_a_hyphenated_listener_compile() {
    let decl = PackageDecl {
        peer_versions: &[("other", "^1.0")],
        listeners: &[ListenerDecl { name: "mail-imap", port: 143, tls: ListenerTls::None }],
        ..GOOD
    };
    let manifest = compile_rust(&decl).expect("compiles");
    assert_eq!(manifest.peer_versions.get("other").map(String::as_str), Some("^1.0"));
    assert_eq!(manifest.required_peers(), ["other"]);
    assert_eq!(manifest.capabilities.listen, ["mail-imap"]);
}

/// K4: the TLS mode is a part of the decl, and a listener with a TLS mode compiles as one with none.
#[test]
fn the_listener_tls_is_in_the_decl() {
    static LISTENERS: [[ListenerDecl; 1]; 3] = [
        [ListenerDecl { name: "smtp", port: 587, tls: ListenerTls::None }],
        [ListenerDecl { name: "smtp", port: 587, tls: ListenerTls::Implicit }],
        [ListenerDecl { name: "smtp", port: 587, tls: ListenerTls::StartTls }],
    ];
    for (listeners, tls) in LISTENERS.iter().zip([ListenerTls::None, ListenerTls::Implicit, ListenerTls::StartTls]) {
        let decl = PackageDecl { listeners, ..GOOD };
        assert_eq!(decl.listeners[0].tls, tls);
        let manifest = compile_rust(&decl).expect("compiles");
        assert_eq!(manifest.capabilities.listen, ["smtp"]);
    }
    assert_ne!(ListenerTls::StartTls, ListenerTls::Implicit);
    assert_ne!(ListenerTls::StartTls, ListenerTls::None);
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
            PackageDecl { listeners: &[ListenerDecl { name: "Greet", port: 7070, tls: ListenerTls::None }], ..GOOD },
            "manifest_listener",
            "listeners",
        ),
        (
            "listener port",
            PackageDecl { listeners: &[ListenerDecl { name: "greet", port: 0, tls: ListenerTls::None }], ..GOOD },
            "manifest_listener",
            "listeners",
        ),
        (
            "listener twice",
            PackageDecl {
                listeners: &[
                    ListenerDecl { name: "greet", port: 1, tls: ListenerTls::None },
                    ListenerDecl { name: "greet", port: 2, tls: ListenerTls::None },
                ],
                ..GOOD
            },
            "manifest_listener",
            "listeners",
        ),
        ("path with ..", PackageDecl { top_level_paths: &["/x/../y"], ..GOOD }, "manifest_path", "topLevelPaths"),
        ("path with a trailing slash", PackageDecl { top_level_paths: &["/x/"], ..GOOD }, "manifest_path", "topLevelPaths"),
        ("path twice", PackageDecl { top_level_paths: &["/x", "/x"], ..GOOD }, "manifest_path", "topLevelPaths"),
        ("exact path not declared", PackageDecl { exact_paths: &["/x"], ..GOOD }, "manifest_path", "exactPaths"),
        (
            "exact path twice",
            PackageDecl { exact_paths: &["/.well-known/demo", "/.well-known/demo"], ..GOOD },
            "manifest_path",
            "exactPaths",
        ),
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

/// The client part of the test package `fbclient`, for the rows of RC0 that change one field of it.
const CLIENT: ClientDecl = CLIENT_PROBE_DECL.client.unwrap();

fn with_client(client: ClientDecl) -> PackageDecl {
    PackageDecl { client: Some(client), ..CLIENT_PROBE_DECL }
}

/// RC0 (plan 4e, Task 11): the client part of a decl compiles into the manifest with the rules of a JS manifest.
#[test]
fn a_rust_decl_compiles_its_client() {
    let manifest = compile_rust(&CLIENT_PROBE_DECL).expect("fbclient compiles");
    let nav = manifest.client.nav.as_ref().expect("a nav entry");
    assert_eq!((nav.label.as_str(), nav.icon.as_str(), nav.order), ("Test", "flask", 99));
    assert_eq!(manifest.client.settings.len(), 1);
    let screen = &manifest.client.settings[0];
    assert_eq!((screen.id.as_str(), screen.label.as_str(), screen.component.as_str()), ("main", "Main", "settings/main"));
    assert_eq!(manifest.client.routes.as_deref(), Some("routes"));
    assert_eq!(manifest.client.help.as_deref(), Some("help"));
    // Ruling 15 of plan wrong-side-imports: a decl has no `client.only`; the whole companion is client code.
    assert_eq!(manifest.client.only, Vec::<String>::new());
    assert_eq!(
        manifest.client.help_tokens.iter().map(|(token, source)| (token.as_str(), source.setting.as_str())).collect::<Vec<_>>(),
        [("fbclient-greeting", "greeting")]
    );
    assert!(manifest.native_modules.is_empty());
    // The npm name of the companion is no field of the stored form.
    assert!(!manifest.to_json().expect("json").contains("fbclient-client"));

    let plain = compile_rust(&ferrobase_pkg_fbtest::DECL).expect("fbtest compiles");
    assert_eq!(plain.client, ClientParts::default());
    assert!(plain.native_modules.is_empty());

    let modules = compile_rust(&with_client(ClientDecl { native_modules: &["react-native-keychain", "@scope/native"], ..CLIENT }))
        .expect("native modules compile");
    assert_eq!(modules.native_modules, ["react-native-keychain", "@scope/native"]);
    let bare = compile_rust(&with_client(ClientDecl {
        routes: None,
        public_routes: None,
        help: None,
        nav: None,
        settings: &[],
        help_tokens: &[],
        ..CLIENT
    }))
    .expect("a client part with only the npm name compiles");
    assert_eq!(bare.client, ClientParts::default());

    // Ruling 2 of plan package-mounts: the public routes directory of the companion.
    let public = compile_rust(&with_client(ClientDecl { public_routes: Some("public"), ..CLIENT })).expect("public routes compile");
    assert_eq!((public.client.routes.as_deref(), public.client.public_routes.as_deref()), (Some("routes"), Some("public")));
    assert_eq!(manifest.client.public_routes, None);
}

/// RC0, the refusals: each row has the code and the field. The twin is the first test of RC0.
#[test]
fn a_rust_client_part_is_checked() {
    const INT_CONFIG: [KeyDecl; 2] = [
        KeyDecl { key: "count", key_type: ConfigType::Int, default: Some("1"), description: "A count" },
        KeyDecl { key: "greeting", key_type: ConfigType::String, default: Some("\"hello\""), description: "The greeting" },
    ];
    let screen = |component: &'static str| -> &'static [SettingsDecl] {
        Box::leak(vec![SettingsDecl { id: "main", label: "Main", component }].into_boxed_slice())
    };
    let token = |setting: &'static str| -> &'static [HelpTokenDecl] {
        Box::leak(vec![HelpTokenDecl { name: "fbclient-greeting", setting }].into_boxed_slice())
    };
    let cases: Vec<(&str, PackageDecl, &str, &str)> = vec![
        (
            "component that climbs out",
            with_client(ClientDecl { settings: screen("../x"), ..CLIENT }),
            "manifest_client",
            "client.settings[0].component",
        ),
        (
            "hidden component",
            with_client(ClientDecl { settings: screen(".hidden/x"), ..CLIENT }),
            "manifest_client",
            "client.settings[0].component",
        ),
        (
            "routes under node_modules",
            with_client(ClientDecl { routes: Some("node_modules/x"), ..CLIENT }),
            "manifest_client",
            "client.routes",
        ),
        ("routes that climb out", with_client(ClientDecl { routes: Some("../x"), ..CLIENT }), "manifest_client", "client.routes"),
        (
            "public routes that climb out",
            with_client(ClientDecl { public_routes: Some("../x"), ..CLIENT }),
            "manifest_client",
            "client.publicRoutes",
        ),
        (
            "hidden public routes",
            with_client(ClientDecl { public_routes: Some("a/.x"), ..CLIENT }),
            "manifest_client",
            "client.publicRoutes",
        ),
        (
            "public routes inside the routes",
            with_client(ClientDecl { public_routes: Some("routes/public"), ..CLIENT }),
            "manifest_client",
            "client.publicRoutes",
        ),
        (
            "routes inside the public routes",
            with_client(ClientDecl { routes: Some("routes/x"), public_routes: Some("routes"), ..CLIENT }),
            "manifest_client",
            "client.publicRoutes",
        ),
        (
            "public routes that are the routes",
            with_client(ClientDecl { public_routes: Some("routes"), ..CLIENT }),
            "manifest_client",
            "client.publicRoutes",
        ),
        ("hidden help", with_client(ClientDecl { help: Some("docs/.help"), ..CLIENT }), "manifest_client", "client.help"),
        ("absolute help", with_client(ClientDecl { help: Some("/help"), ..CLIENT }), "manifest_client", "client.help"),
        ("npm name with a space", with_client(ClientDecl { npm: "Bad Name", ..CLIENT }), "manifest_client", "client.npm"),
        ("empty npm name", with_client(ClientDecl { npm: "", ..CLIENT }), "manifest_client", "client.npm"),
        (
            "token of a secret",
            with_client(ClientDecl { help_tokens: token("token"), ..CLIENT }),
            "manifest_client",
            "client.helpTokens.fbclient-greeting",
        ),
        (
            "token of an int",
            PackageDecl { config: &INT_CONFIG, ..with_client(ClientDecl { help_tokens: token("count"), ..CLIENT }) },
            "manifest_client",
            "client.helpTokens.fbclient-greeting",
        ),
        (
            "token given two times",
            with_client(ClientDecl {
                help_tokens: &[
                    HelpTokenDecl { name: "fbclient-greeting", setting: "greeting" },
                    HelpTokenDecl { name: "fbclient-greeting", setting: "greeting" },
                ],
                ..CLIENT
            }),
            "manifest_client",
            "client.helpTokens.fbclient-greeting",
        ),
        (
            "nav label",
            with_client(ClientDecl { nav: Some(NavDecl { label: "", icon: "flask", order: 1 }), ..CLIENT }),
            "manifest_client",
            "client.nav.label",
        ),
        ("native module", with_client(ClientDecl { native_modules: &["Bad Module"], ..CLIENT }), "manifest_native_module", "nativeModules"),
    ];
    assert!(!cases.is_empty());
    for (what, decl, code, field) in cases {
        let error = refused(&decl);
        assert_eq!((error.code, error.field.as_str()), (code, field), "{what}: {error}");
        assert_eq!(error.file, "rust:ferrobase-pkg-fbtest", "{what}");
    }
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
    let dir = ferrobase_testlog::private_tempdir();
    let value = json!({
        "name": "notes", "version": "1.0.0", "description": "Notes", "peerVersions": {"ferrobase": "*"},
        "config": {"window": {"type": "duration", "default": window, "description": "x"}}
    });
    compile_js(dir.path(), "notes", &value.to_string()).map(|_| ())
}

/// The schema of the audit tests: `notes` is read by its owner only and has a relation of each kind; `projects` is read
/// by each user, `teams` by a member only.
const AUDITED: &str = r#"{"formatVersion":7,"collections":{
    "projects":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":null,"update":null,"delete":null}},
    "teams":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":{"_user":{"role":{"_eq":"member"}}},"create":null,"update":null,"delete":null}},
    "notes":{"fields":{
        "title":{"type":"text","required":false},
        "secret":{"type":"text","required":false,"read":{"_user":{"role":{"_eq":"admin"}}}},
        "owner":{"type":"relation","target":"users","required":true,"onDelete":"cascade"},
        "project":{"type":"relation","target":"projects","required":true,"onDelete":"cascade"},
        "team":{"type":"relation","target":"teams","required":true,"onDelete":"cascade"},
        "loose":{"type":"relation","target":"teams","required":false,"onDelete":"setNull"},
        "guard":{"type":"relation","target":"teams","required":true,"onDelete":"cascade","read":{"_user":{"role":{"_eq":"admin"}}}}
    },"indexes":[],"rules":{"read":{"owner":{"_eq":{"_user":"id"}}},"create":null,"update":null,"delete":null}}}}"#;

/// One audit decl of `notes` with `title`.
const NOTES_TITLE: AuditDecl =
    AuditDecl { collection: "notes", fields: &["title"], redact: &[], parent: None, readers: AuditReaders::Rule };

/// A2 (audit-read Task 1): a decl with `AuditReaders::Managers` compiles, and its registration keeps the readers.
#[test]
fn an_audit_decl_with_managers_compiles_and_keeps_its_readers() {
    const MANAGED: [AuditDecl; 2] = [
        AuditDecl { readers: AuditReaders::Managers, ..NOTES_TITLE },
        AuditDecl { collection: "projects", fields: &["name"], redact: &[], parent: None, readers: AuditReaders::Rule },
    ];
    let decl = PackageDecl { schema: Some(AUDITED), audit: &MANAGED, ..GOOD };
    compile_rust(&decl).expect("a decl with managers compiles");
    let package = ferrobase_data::PackageName::parse("demo").unwrap();
    let readers: Vec<(String, AuditReaders)> =
        audit_registrations(&package, &decl).into_iter().map(|registration| (registration.collection, registration.readers)).collect();
    assert_eq!(readers, [("notes".to_string(), AuditReaders::Managers), ("projects".to_string(), AuditReaders::Rule)]);
}

/// A3 (audit-read Task 4): a decl with a redacted field that has a field read rule, and no recorded field, compiles, and
/// its registration keeps the redacted fields.
#[test]
fn an_audit_decl_with_redacted_fields_compiles_and_keeps_them() {
    const REDACTED: [AuditDecl; 1] = [AuditDecl { fields: &[], redact: &["secret", "title"], ..NOTES_TITLE }];
    let decl = PackageDecl { schema: Some(AUDITED), audit: &REDACTED, ..GOOD };
    compile_rust(&decl).expect("a decl with redacted fields compiles");
    let package = ferrobase_data::PackageName::parse("demo").unwrap();
    let redact: Vec<Vec<String>> = audit_registrations(&package, &decl).into_iter().map(|registration| registration.redact).collect();
    assert_eq!(redact, [vec!["secret".to_string(), "title".to_string()]]);
}

/// A1 (design of the audit log, section 3.3): each refusal of an audit decl stops the start in `compile_rust`, with the
/// code `audit_registration`, the field `audit` and the reason.
#[test]
fn audit_decls_are_checked() {
    const MANY: [AuditDecl; 65] = [NOTES_TITLE; 65];
    let cases: Vec<(&[AuditDecl], &str)> = vec![
        (&[AuditDecl { collection: "users", ..NOTES_TITLE }], "the collection \"users\" is not a collection of the package demo"),
        (&[AuditDecl { collection: "gone", ..NOTES_TITLE }], "the collection \"gone\" is not a collection of the package demo"),
        (&[NOTES_TITLE, NOTES_TITLE], "the collection demo/notes is registered two times"),
        (&[AuditDecl { fields: &["nope"], ..NOTES_TITLE }], "the collection demo/notes has no field \"nope\""),
        (&[AuditDecl { fields: &["id"], ..NOTES_TITLE }], "the field \"id\" of demo/notes is a system column"),
        (&[AuditDecl { fields: &["title", "title"], ..NOTES_TITLE }], "the field \"title\" of demo/notes is given two times"),
        (
            &[AuditDecl { fields: &["secret"], ..NOTES_TITLE }],
            "the field \"secret\" of demo/notes has a read rule: an audit row has one read rule for all its values",
        ),
        (&[AuditDecl { fields: &[], ..NOTES_TITLE }], "the registration of demo/notes names 0 fields; it names 1 to 64"),
        (&[AuditDecl { redact: &["title"], ..NOTES_TITLE }], "the field \"title\" of demo/notes is both recorded and redacted"),
        (&[AuditDecl { redact: &["_version"], ..NOTES_TITLE }], "the field \"_version\" of demo/notes is a system column"),
        (
            &[AuditDecl { redact: &["team"], parent: Some("team"), ..NOTES_TITLE }],
            "the parent \"team\" of demo/notes is redacted: each reader of a row reads its parent",
        ),
        (
            &[AuditDecl { parent: Some("guard"), ..NOTES_TITLE }],
            "the parent \"guard\" of demo/notes has a read rule: each reader of a row reads its parent",
        ),
        (&[AuditDecl { parent: Some("loose"), ..NOTES_TITLE }], "the parent \"loose\" of demo/notes is not a required relation field"),
        (&[AuditDecl { parent: Some("title"), ..NOTES_TITLE }], "the parent \"title\" of demo/notes is not a required relation field"),
        (
            &[AuditDecl { parent: Some("project"), ..NOTES_TITLE }],
            "the parent \"project\" of demo/notes is wider than the record: each signed-in user reads demo/projects",
        ),
        (&MANY, "the package has 65 audit decls; it has at most 64"),
    ];
    for (audit, reason) in cases {
        let error = refused(&PackageDecl { schema: Some(AUDITED), audit, ..GOOD });
        assert_eq!((error.code, error.field.as_str(), error.message.as_str()), ("audit_registration", "audit", reason));
    }
    // A decl with no schema has no collection.
    let error = refused(&PackageDecl { audit: &[NOTES_TITLE], schema: None, ..GOOD });
    assert_eq!(
        (error.code, error.message.as_str()),
        ("audit_registration", "the collection \"notes\" is not a collection of the package demo")
    );
    // The twins: a parent whose target has a conditional rule, and a parent into a built-in collection (its read rule is
    // checked at the start, with the merged schema), compile.
    const CONDITIONAL: [AuditDecl; 2] =
        [AuditDecl { parent: Some("team"), ..NOTES_TITLE }, AuditDecl { collection: "projects", fields: &["name"], ..NOTES_TITLE }];
    compile_rust(&PackageDecl { schema: Some(AUDITED), audit: &CONDITIONAL, ..GOOD }).expect("a parent with a conditional rule compiles");
    const CORE_PARENT: [AuditDecl; 1] = [AuditDecl { parent: Some("owner"), ..NOTES_TITLE }];
    compile_rust(&PackageDecl { schema: Some(AUDITED), audit: &CORE_PARENT, ..GOOD })
        .expect("a parent into a built-in collection compiles");
}

#[test]
fn a_js_duration_default_is_checked() {
    let error = js_manifest("5 minutes").expect_err("a text of another form");
    assert_eq!((error.code, error.field.as_str()), ("manifest_key", "config.window.default"));
    js_manifest("5m").expect("the twin");
}

/// `GOOD` with one config key, `key`, that has no default.
fn with_config_key(key: &str) -> PackageDecl {
    let key: &'static str = String::from(key).leak();
    let config: &'static [KeyDecl] = Box::leak(Box::new([KeyDecl { key, key_type: ConfigType::String, default: None, description: "K" }]));
    PackageDecl { config, required: &[], ..GOOD }
}

/// K1 (plan mail-2, ruling 2): a setting key is 1 to 3 parts of `[a-z][a-zA-Z0-9]*` joined by `.`, at most 48 bytes.
/// Each refused key has a twin that compiles.
#[test]
fn dotted_keys_pass() {
    let decl = PackageDecl {
        config: &[
            KeyDecl { key: "relay.host", key_type: ConfigType::String, default: None, description: "The relay" },
            KeyDecl { key: "queue.perDomain", key_type: ConfigType::Int, default: Some("4"), description: "Per domain" },
            KeyDecl { key: "a.b.c", key_type: ConfigType::Bool, default: Some("true"), description: "Three parts" },
        ],
        secrets: &[KeyDecl { key: "relay.password", key_type: ConfigType::String, default: None, description: "The password" }],
        required: &["relay.password"],
        ..GOOD
    };
    let manifest = compile_rust(&decl).expect("dotted keys compile");
    assert_eq!(manifest.config.keys().map(String::as_str).collect::<Vec<_>>(), ["a.b.c", "queue.perDomain", "relay.host"]);
    assert_eq!(manifest.secrets.keys().map(String::as_str).collect::<Vec<_>>(), ["relay.password"]);

    let long = "a".repeat(49);
    let longest = "a".repeat(48);
    let cases = [
        ("a..b", "a.b"),
        (".a", "a"),
        ("a.", "a"),
        ("a.B", "a.bB"),
        ("a.b.c.d", "a.b.c"),
        ("a.1b", "a.b1"),
        (long.as_str(), longest.as_str()),
    ];
    assert!(!cases.is_empty());
    for (bad, twin) in cases {
        let error = refused(&with_config_key(bad));
        assert_eq!((error.code, error.field.as_str()), ("manifest_key", "config"), "{bad}: {error}");
        assert!(error.message.contains("1 to 3 parts"), "{bad}: the message names the form: {error}");
        let manifest = compile_rust(&with_config_key(twin)).unwrap_or_else(|error| panic!("the twin {twin}: {error}"));
        assert!(manifest.config.contains_key(twin), "{twin}");
    }
}

/// K1 (plan mail-2, ruling 2): a key below another key is `manifest_key`, also across config and secrets; a key that
/// only starts with the same letters passes (the twin). The field names the entry of the inner key (`secrets.…` for a
/// secret).
#[test]
fn a_key_below_another_key_is_refused() {
    const RELAY: KeyDecl = KeyDecl { key: "relay", key_type: ConfigType::String, default: None, description: "R" };
    const RELAY_HOST: KeyDecl = KeyDecl { key: "relay.host", key_type: ConfigType::String, default: None, description: "H" };
    const RELAYS_HOST: KeyDecl = KeyDecl { key: "relays.host", key_type: ConfigType::String, default: None, description: "H" };
    let cases = [
        (PackageDecl { config: &[RELAY, RELAY_HOST], required: &[], ..GOOD }, "config.relay.host"),
        (PackageDecl { config: &[RELAY_HOST, RELAY], required: &[], ..GOOD }, "config.relay.host"),
        (PackageDecl { config: &[RELAY], secrets: &[RELAY_HOST], required: &[], ..GOOD }, "secrets.relay.host"),
    ];
    for (decl, field) in &cases {
        let error = refused(decl);
        assert_eq!((error.code, error.field.as_str()), ("manifest_key", *field), "{error}");
        assert!(error.message.contains("is below the key"), "{error}");
    }
    let manifest = compile_rust(&PackageDecl { config: &[RELAY, RELAYS_HOST], required: &[], ..GOOD }).expect("the twin compiles");
    assert_eq!(manifest.config.keys().map(String::as_str).collect::<Vec<_>>(), ["relay", "relays.host"]);
}

/// K4 (plan mail-2, ruling 38): a segment of a top-level path may hold `A-Z`. Each refused path has a twin that compiles.
#[test]
fn an_upper_case_path_is_a_path() {
    let manifest = compile_rust(&PackageDecl { top_level_paths: &["/Autodiscover/Autodiscover.xml"], ..GOOD }).expect("compiles");
    assert_eq!(manifest.name, "demo");
    // The twin of the two `exactPaths` refusals: a declared path that is exact one time.
    compile_rust(&PackageDecl { exact_paths: &["/.well-known/demo"], ..GOOD }).expect("an exact path that is declared compiles");
    static CASES: [([&str; 1], [&str; 1]); 3] = [(["/a b"], ["/a-b"]), (["/x/"], ["/x"]), (["/../x"], ["/x/.y"])];
    for (bad, twin) in &CASES {
        let error = refused(&PackageDecl { top_level_paths: bad, ..GOOD });
        assert_eq!((error.code, error.field.as_str()), ("manifest_path", "topLevelPaths"), "{}: {error}", bad[0]);
        assert!(error.message.contains("A-Z"), "{}: the message names the form: {error}", bad[0]);
        compile_rust(&PackageDecl { top_level_paths: twin, ..GOOD }).unwrap_or_else(|error| panic!("the twin {}: {error}", twin[0]));
    }
}
