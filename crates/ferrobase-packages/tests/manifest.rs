//! The compiled manifest and its validator (spec 5.1 and 5.3).

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use ferrobase_packages::manifest::{CompiledManifest, ManifestError, compile_js};
use serde_json::{Value, json};
use tempfile::TempDir;

/// Makes `<tmp>/packages/notes/` with the named files; a name that ends in `/` is a directory.
fn package(files: &[&str]) -> (TempDir, PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).expect("mode");
    let dir = tmp.path().join("packages").join("notes");
    fs::create_dir_all(&dir).expect("package dir");
    for file in files {
        let path = dir.join(file);
        if file.ends_with('/') {
            fs::create_dir_all(&path).expect("directory");
        } else {
            fs::create_dir_all(path.parent().expect("parent")).expect("parent dir");
            fs::write(&path, "").expect("file");
        }
    }
    (tmp, dir)
}

fn base() -> Value {
    json!({"name": "notes", "version": "1.0.0", "description": "Notes", "peerVersions": {"ferrobase": "*"}})
}

fn with(extra: &[(&str, Value)]) -> Value {
    let mut value = base();
    for (key, field) in extra {
        value[*key] = field.clone();
    }
    value
}

fn run(dir: &Path, value: &Value) -> Result<CompiledManifest, ManifestError> {
    compile_js(dir, "notes", &value.to_string())
}

fn ok(value: &Value) -> CompiledManifest {
    let (_tmp, dir) = package(&[]);
    run(&dir, value).unwrap_or_else(|error| panic!("{value}: {error}"))
}

fn refused(value: &Value, code: &str) -> ManifestError {
    let (_tmp, dir) = package(&["schema.ts"]);
    let error = run(&dir, value).expect_err(&value.to_string());
    assert_eq!(error.code, code, "{value}: {error}");
    error
}

#[test]
fn a_typo_is_an_error() {
    let typo = json!({"name": "notes", "version": "1.0.0", "description": "Notes", "peerVersion": {"ferrobase": "*"}});
    let error = refused(&typo, "manifest_field");
    assert!(error.message.contains("peerVersion"), "{error}");
    assert_eq!(error.field, "peerVersion");
    assert_eq!(error.package, "notes");
    assert_eq!(error.file, "packages/notes/manifest.ts");

    refused(&with(&[("version", json!(1))]), "manifest_field");
    refused(&with(&[("client", json!({"route": "routes"}))]), "manifest_field");
    refused(&json!({"version": "1.0.0", "description": "Notes", "peerVersions": {"ferrobase": "*"}}), "manifest_field");
    refused(&with(&[("capabilities", json!({"fetch": [], "sqll": true}))]), "manifest_field");
    ok(&base());
}

#[test]
fn the_name() {
    let error = refused(&with(&[("name", json!("crm"))]), "manifest_name");
    assert!(error.message.contains("the name \"crm\" differs from the directory packages/notes"), "{error}");
    let error = refused(&with(&[("name", json!("app"))]), "manifest_name");
    assert!(error.message.contains("reserved"), "{error}");
    let long = "x".repeat(5000);
    let error = refused(&with(&[("name", json!(long))]), "manifest_name");
    assert!(error.message.len() < 300, "an unbounded text is not echoed");
    assert_eq!(ok(&base()).name, "notes");
}

#[test]
fn the_compiled_form() {
    let (_tmp, dir) = package(&["schema.ts", "server/index.ts", "migrations/"]);
    let manifest = run(&dir, &base()).expect("compiles");
    assert_eq!(
        manifest.to_json().expect("json"),
        r#"{"formatVersion":1,"kind":"js","name":"notes","version":"1.0.0","description":"Notes","peerVersions":{"ferrobase":"*"},"optionalPeers":[],"schema":"schema.ts","migrations":"migrations","server":"server/index.ts","seed":null,"config":{},"secrets":{},"capabilities":{"fetch":[],"sql":false,"listen":[]},"client":{"routes":null,"nav":null,"settings":[],"help":null},"nativeModules":[]}"#
    );

    let bare = ok(&base());
    assert_eq!((bare.schema, bare.migrations, bare.server, bare.seed), (None, None, None, None));

    let (_tmp, dir) = package(&["seed.ts"]);
    assert_eq!(run(&dir, &base()).expect("compiles").seed.as_deref(), Some("seed.ts"));
    // A default of the wrong kind is no default.
    let (_tmp, dir) = package(&["schema.ts/", "migrations"]);
    let manifest = run(&dir, &base()).expect("compiles");
    assert_eq!((manifest.schema, manifest.migrations), (None, None));
}

#[test]
fn paths_stay_in_the_package() {
    for bad in ["../x.ts", "/etc/passwd", "./schema.ts", "a\\b.ts", "", "missing.ts", "dir", "a//b.ts", "a/../schema.ts", &"x".repeat(256)]
    {
        let (_tmp, dir) = package(&["schema.ts", "dir/"]);
        let error = run(&dir, &with(&[("schema", json!(bad))])).expect_err(bad);
        assert_eq!(error.code, "manifest_path", "{bad:?}: {error}");
        assert_eq!(error.field, "schema", "{bad:?}");
        assert!(error.message.len() < 300, "an unbounded text is not echoed");
    }
    let (tmp, dir) = package(&[]);
    fs::write(tmp.path().join("outside.ts"), "").expect("outside");
    symlink(tmp.path().join("outside.ts"), dir.join("schema.ts")).expect("link");
    let error = run(&dir, &with(&[("schema", json!("schema.ts"))])).expect_err("link out");
    assert_eq!((error.code, error.field.as_str()), ("manifest_path", "schema"));
    // The link is refused as a default too.
    let error = run(&dir, &base()).expect_err("link out as default");
    assert_eq!((error.code, error.field.as_str()), ("manifest_path", "schema"));

    let (_tmp, dir) = package(&["schema.ts", "migrations/", "routes/", "help/", "server/index.ts", "seed.ts"]);
    let value = with(&[
        ("schema", json!("schema.ts")),
        ("migrations", json!("migrations")),
        ("server", json!("server/index.ts")),
        ("seed", json!("seed.ts")),
        ("client", json!({"routes": "routes", "help": "help"})),
    ]);
    assert_eq!(run(&dir, &value).expect("twin").server.as_deref(), Some("server/index.ts"));
    // A directory where a file is needed, and the reverse.
    let error = run(&dir, &with(&[("migrations", json!("schema.ts"))])).expect_err("file for directory");
    assert_eq!((error.code, error.field.as_str()), ("manifest_path", "migrations"));
    let error = run(&dir, &with(&[("client", json!({"routes": "missing"}))])).expect_err("missing routes");
    assert_eq!((error.code, error.field.as_str()), ("manifest_path", "client.routes"));
}

#[test]
fn peers() {
    let no_ferrobase = with(&[("peerVersions", json!({"mail": "^1"}))]);
    assert_eq!(refused(&no_ferrobase, "manifest_peers").field, "peerVersions");
    let missing = json!({"name": "notes", "version": "1.0.0", "description": "Notes"});
    assert_eq!(refused(&missing, "manifest_peers").field, "peerVersions");
    refused(&with(&[("peerVersions", json!({"ferrobase": "*", "notes": "^1"}))]), "manifest_peers");
    refused(&with(&[("peerVersions", json!({"ferrobase": "*", "app": "^1"}))]), "manifest_peers");
    refused(&with(&[("peerVersions", json!({"ferrobase": "*", "Bad-Name": "^1"}))]), "manifest_peers");
    let error = refused(&with(&[("peerVersions", json!({"ferrobase": "*", "mail": "^^1"}))]), "manifest_range");
    assert_eq!(error.field, "peerVersions.mail");
    let error = refused(&with(&[("peerVersions", json!({"ferrobase": "*", "mail": "x"}))]), "manifest_range");
    assert_eq!(error.field, "peerVersions.mail");
    refused(&with(&[("optionalPeers", json!(["calendar"]))]), "manifest_peers");
    refused(&with(&[("optionalPeers", json!(["ferrobase"]))]), "manifest_peers");
    let peers = json!({"ferrobase": "*", "mail": "^1.2", "calendar": "^2"});
    refused(&with(&[("peerVersions", peers.clone()), ("optionalPeers", json!(["calendar", "calendar"]))]), "manifest_peers");

    let manifest = ok(&with(&[("peerVersions", peers), ("optionalPeers", json!(["calendar"]))]));
    assert_eq!(manifest.required_peers(), vec!["mail"]);
    assert_eq!(manifest.optional_peers, vec!["calendar".to_string()]);
}

#[test]
fn config_and_secrets() {
    let key = |name: &str, value: Value| with(&[("config", json!({ name: value }))]);
    let days = json!({"type": "int", "default": 30, "description": "Days"});
    refused(&key("SyncDays", days.clone()), "manifest_key");
    refused(&key(&"a".repeat(49), days.clone()), "manifest_key");
    refused(&with(&[("secrets", json!({"1key": {"description": "A"}}))]), "manifest_key");
    refused(
        &with(&[("config", json!({"syncDays": days.clone()})), ("secrets", json!({"syncDays": {"description": "A"}}))]),
        "manifest_key",
    );
    refused(&key("syncDays", json!({"type": "int", "default": "30", "description": "Days"})), "manifest_key");
    refused(&key("syncDays", json!({"type": "int", "default": 1.5, "description": "Days"})), "manifest_key");
    refused(&key("syncDays", json!({"type": "int", "default": 9_223_372_036_854_775_808_u64, "description": "Days"})), "manifest_key");
    refused(&key("flag", json!({"type": "bool", "default": "true", "description": "Flag"})), "manifest_key");
    refused(&key("every", json!({"type": "duration", "default": 5, "description": "Every"})), "manifest_key");
    refused(&key("syncDays", json!({"type": "int", "default": 1, "description": ""})), "manifest_description");
    refused(&with(&[("secrets", json!({"token": {"description": "a\nb"}}))]), "manifest_description");
    refused(&key("syncDays", json!({"type": "float", "description": "Days"})), "manifest_field");

    let manifest = ok(&key("syncDays", days));
    assert_eq!(manifest.config.len(), 1);
    assert!(manifest.config.contains_key("syncDays"));
    ok(&key("a".repeat(48).as_str(), json!({"type": "duration", "default": "5m", "description": "Every"})));
    ok(&with(&[("secrets", json!({"token": {"description": "A token"}}))]));
}

#[test]
fn capabilities() {
    let caps = |value: Value| with(&[("capabilities", value)]);
    let manifest = ok(&caps(json!({"fetch": ["*.example.com", "api.example.com", "*"], "sql": true, "listen": ["imap"]})));
    assert!(manifest.capabilities.sql);
    assert_eq!(manifest.capabilities.fetch.len(), 3);
    for bad in ["exa mple.com", "-a.com", "*.*.com", "a..com", "a-.com", "A.com", "", "*.", &format!("{}.com", "a".repeat(64))] {
        refused(&caps(json!({ "fetch": [bad] })), "manifest_capability");
    }
    refused(&caps(json!({"fetch": ["a.com", "a.com"]})), "manifest_capability");
    refused(&caps(json!({"sql": false})), "manifest_capability");
    refused(&caps(json!({"listen": ["imap", "imap"]})), "manifest_capability");
    refused(&caps(json!({"listen": ["Imap"]})), "manifest_capability");
    refused(&caps(json!({"listen": [&"a".repeat(33)]})), "manifest_capability");
    assert!(!ok(&caps(json!({}))).capabilities.sql);
}

#[test]
fn client() {
    let client = |value: Value| with(&[("client", value)]);
    let (_tmp, dir) = package(&["routes/", "help/"]);
    let twin = client(json!({
        "routes": "routes",
        "nav": {"label": "Notes", "icon": "sticky-note", "order": 10},
        "settings": [{"id": "general", "label": "General", "component": "settings/General"}],
        "help": "help"
    }));
    let manifest = run(&dir, &twin).expect("spec 5.1 twin");
    assert_eq!(manifest.client.nav.as_ref().map(|nav| nav.order), Some(10));
    assert_eq!(manifest.client.settings.len(), 1);

    let screen = |id: &str, component: &str| json!({"id": id, "label": "General", "component": component});
    refused(&client(json!({"settings": [screen("general", "a"), screen("general", "b")]})), "manifest_client");
    refused(&client(json!({"settings": [screen("general", "../x")]})), "manifest_client");
    refused(&client(json!({"settings": [screen("general", "/x")]})), "manifest_client");
    refused(&client(json!({"settings": [screen("general", "a/./b")]})), "manifest_client");
    refused(&client(json!({"settings": [screen("General", "a")]})), "manifest_client");
    refused(&client(json!({"settings": [screen("general", "a b")]})), "manifest_client");
    refused(&client(json!({"settings": [{"id": "g", "label": "", "component": "a"}]})), "manifest_client");
    refused(&client(json!({"nav": {"label": "Notes", "icon": "Users", "order": 1}})), "manifest_client");
    refused(&client(json!({"nav": {"label": "", "icon": "users", "order": 1}})), "manifest_client");
    refused(&client(json!({"nav": {"label": "x".repeat(65), "icon": "users", "order": 1}})), "manifest_client");
    ok(&client(json!({"nav": {"label": "x".repeat(64), "icon": "users", "order": -1}})));
}

#[test]
fn native_modules_and_description() {
    let modules = |value: Value| with(&[("nativeModules", value)]);
    refused(&modules(json!(["React-Native"])), "manifest_native_module");
    refused(&modules(json!(["@op-engineering/op-sqlite", "@op-engineering/op-sqlite"])), "manifest_native_module");
    refused(&modules(json!(["@scope"])), "manifest_native_module");
    refused(&modules(json!(["@scope/"])), "manifest_native_module");
    refused(&modules(json!([""])), "manifest_native_module");
    refused(&modules(json!(["a".repeat(215)])), "manifest_native_module");
    assert_eq!(ok(&modules(json!(["@op-engineering/op-sqlite", "react-native-mmkv"]))).native_modules.len(), 2);
    ok(&modules(json!(["a".repeat(214)])));

    refused(&with(&[("description", json!(""))]), "manifest_description");
    refused(&with(&[("description", json!("a\nb"))]), "manifest_description");
    refused(&with(&[("description", json!("a".repeat(201)))]), "manifest_description");
    ok(&with(&[("description", json!("a".repeat(200)))]));
}

#[test]
fn the_version_is_checked() {
    assert_eq!(refused(&with(&[("version", json!("1.0"))]), "manifest_version").field, "version");
    assert_eq!(refused(&with(&[("version", json!("1.0.0+b"))]), "manifest_version").field, "version");
}
