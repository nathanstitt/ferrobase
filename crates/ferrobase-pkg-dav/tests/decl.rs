//! The declaration of `dav`, its settings and its registry types text (plan dav-2, Task 3).
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::package_scope::{PackageDb, PackageScope};
use ferrobase_data::{Database, Options, PackageAccess, PackageName, Peers, Schema};
use ferrobase_js::{PackageSecretError, PackageSecrets, RegistryForm};
use ferrobase_packages::manifest::ConfigType;
use ferrobase_packages::rust::{compile_rust, duration_ms};
use ferrobase_packages::rust_package::{PackageContext, RustPackage, RustPackages};
use ferrobase_pkg_dav::{DECL, Dav, DavSettings};
use serde_json::{Value, json};
use zeroize::Zeroizing;

struct NoSecrets;

impl PackageSecrets for NoSecrets {
    fn get(&self, _package: &PackageName, _key: &str) -> Result<Option<Zeroizing<String>>, PackageSecretError> {
        Ok(None)
    }
}

/// A context of `dav` on a real database with the private tables, with `settings`.
fn context(settings: BTreeMap<String, Option<Value>>) -> (PackageContext, tempfile::TempDir) {
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("mode");
    let database = Database::open(&dir.path().join("data"), Schema::default(), Options::default()).expect("open");
    let package = PackageName::parse("dav").expect("name");
    let access = Arc::new(PackageAccess::new(BTreeMap::from([(package.clone(), Peers::default())])));
    let scope = PackageScope {
        package: package.clone(),
        private_tables: DECL.private_tables.iter().map(|table| (*table).to_string()).collect(),
        access,
    };
    let cx = PackageContext::new(
        package,
        PackageDb::new(Arc::new(database), scope),
        Arc::new(|| None),
        settings,
        Arc::new(NoSecrets),
        BTreeMap::new(),
    );
    (cx, dir)
}

/// D1 (B2): the decl passes the check of `compile_rust`, and has the names, the paths and the tables of spec 6.1.
#[test]
fn the_decl_compiles() {
    let manifest = compile_rust(&DECL).expect("the decl compiles");
    assert_eq!(manifest.name, "dav");
    assert_eq!(DECL.crate_name, "ferrobase-pkg-dav");
    assert!(DECL.schema.is_none());
    assert_eq!(DECL.migrations.iter().map(|migration| migration.name).collect::<Vec<_>>(), ["0001_dav.sql"]);
    assert_eq!(DECL.private_tables, ["_dav_copies", "_dav_inbox", "_dav_props", "_dav_sync_names", "_dav_walk_folders", "_dav_walks"]);
    assert_eq!(DECL.top_level_paths, ["/dav", "/.well-known/caldav", "/.well-known/carddav"]);
    assert_eq!(
        DECL.registries.iter().map(|registry| (registry.name, registry.form)).collect::<Vec<_>>(),
        [
            ("dav.calendars", RegistryForm::Data),
            ("dav.addressbooks", RegistryForm::Data),
            ("dav.files", RegistryForm::Data),
            ("dav.hooks", RegistryForm::Function)
        ]
    );
    let hooks = &DECL.registries[3];
    assert_eq!((hooks.max_entries, hooks.limit), (64, Duration::from_secs(5)));
    assert!(DECL.registries[..3].iter().all(|registry| registry.max_entries == 16));
    assert!(DECL.secrets.is_empty() && DECL.required.is_empty() && DECL.listeners.is_empty());
    assert!(DECL.capabilities.fetch.is_empty() && !DECL.capabilities.sql);
    assert!(!DECL.has_seed && DECL.client.is_none());

    let keys: Vec<_> = DECL.config.iter().map(|key| (key.key, key.key_type)).collect();
    assert_eq!(keys.len(), 13);
    for (key, key_type) in &keys {
        let want = match *key {
            "realm" => ConfigType::String,
            "syncRetention" | "lockMaxDuration" => ConfigType::Duration,
            _ => ConfigType::Int,
        };
        assert_eq!(*key_type, want, "the type of {key}");
    }
}

/// D2: the settings of a context with no value are the defaults of spec 21; a value of the context wins.
#[test]
fn the_settings_have_the_spec_defaults() {
    let (cx, _dir) = context(BTreeMap::new());
    assert_eq!(
        DavSettings::from_context(&cx),
        DavSettings {
            realm: "Ferrobase".to_string(),
            max_object_bytes: 10_485_760,
            max_xml_bytes: 1_048_576,
            max_xml_depth: 64,
            max_expand_instances: 1000,
            max_series_instances: 100_000,
            max_multiget_hrefs: 1000,
            max_answer_bytes: 67_108_864,
            max_tree_items: 10_000,
            sync_retention: Duration::from_secs(30 * 24 * 3600),
            lock_max_duration: Duration::from_secs(600),
            max_locks: 10_000,
            max_locks_per_user: 100,
        }
    );

    // A duration is milliseconds in a context (the binary parses the text `30d` before it gives the value).
    let settings = BTreeMap::from([
        ("maxTreeItems".to_string(), Some(json!(5))),
        ("realm".to_string(), Some(json!("Other"))),
        ("syncRetention".to_string(), Some(json!(1500))),
        ("lockMaxDuration".to_string(), None),
    ]);
    let (cx, _dir) = context(settings);
    let got = DavSettings::from_context(&cx);
    assert_eq!(got.max_tree_items, 5);
    assert_eq!(got.realm, "Other");
    assert_eq!(got.sync_retention, Duration::from_millis(1500));
    assert_eq!(got.lock_max_duration, Duration::from_secs(600), "a key with no value has its default");
    assert_eq!(got.max_locks, 10_000);
}

/// D2b: each default in the `KeyDecl` list of the decl is the default of `DavSettings`, so the two copies cannot drift.
#[test]
fn the_keydecl_defaults_are_the_settings_defaults() {
    let (cx, _dir) = context(BTreeMap::new());
    let settings = DavSettings::from_context(&cx);
    let default = |key: &str| -> Value {
        let decl = DECL.config.iter().find(|decl| decl.key == key).unwrap_or_else(|| panic!("no key {key}"));
        serde_json::from_str(decl.default.unwrap_or_else(|| panic!("no default for {key}"))).expect("a JSON default")
    };
    let number = |key: &str| default(key).as_u64().unwrap_or_else(|| panic!("{key} is not a number"));
    let milliseconds = |key: &str| {
        let text = default(key);
        let ms = duration_ms(text.as_str().unwrap_or_else(|| panic!("{key} is not a text"))).expect("a duration");
        Duration::from_millis(u64::try_from(ms).expect("positive"))
    };
    assert_eq!(default("realm").as_str(), Some(settings.realm.as_str()));
    assert_eq!(number("maxObjectBytes"), settings.max_object_bytes);
    assert_eq!(number("maxXmlBytes"), settings.max_xml_bytes as u64);
    assert_eq!(number("maxXmlDepth"), settings.max_xml_depth as u64);
    assert_eq!(number("maxExpandInstances"), settings.max_expand_instances as u64);
    assert_eq!(number("maxSeriesInstances"), settings.max_series_instances as u64);
    assert_eq!(number("maxMultigetHrefs"), settings.max_multiget_hrefs as u64);
    assert_eq!(number("maxAnswerBytes"), settings.max_answer_bytes as u64);
    assert_eq!(number("maxTreeItems"), settings.max_tree_items as u64);
    assert_eq!(milliseconds("syncRetention"), settings.sync_retention);
    assert_eq!(milliseconds("lockMaxDuration"), settings.lock_max_duration);
    assert_eq!(number("maxLocks"), settings.max_locks as u64);
    assert_eq!(number("maxLocksPerUser"), settings.max_locks_per_user as u64);
    assert_eq!(DECL.config.len(), 13, "each key of the decl is compared above");
}

/// D3: the types text of the package passes the check of `RustPackages::new` (it names only registries of the decl), and
/// it has each registry of the decl.
#[test]
fn the_types_text_names_only_dav_registries() {
    RustPackages::new(vec![Arc::new(Dav::default())]).expect("the types text passes");
    let text = Dav::default().registry_types().expect("a types text");
    for registry in DECL.registries {
        assert!(text.contains(&format!("'{}':", registry.name)), "the text names {}", registry.name);
    }
}

/// The key `kind` of `DavHookInput` in `text`: true when it is required (no `?`), and the members of its literal union.
fn hook_kinds_of_text(text: &str) -> (bool, BTreeSet<String>) {
    let input = text.split("interface DavHookInput {").nth(1).expect("the text has DavHookInput");
    let body = input.split('}').next().unwrap_or_default();
    let line = body.lines().map(str::trim).find(|line| line.starts_with("kind")).expect("DavHookInput has the key kind");
    let line = line.split("//").next().unwrap_or_default();
    let (key, union) = line.split_once(':').expect("the key kind has a type");
    (key == "kind", union.split('|').map(|member| member.trim().trim_matches('\'').to_string()).collect())
}

/// D4 (final review I2): the `kind` of `DavHookInput` in the types text is required, and its values are the kinds that
/// the hook call of `dav` matches (`hooks::HOOK_KINDS`): the registry suffixes. The client README has the same union.
#[test]
fn the_hook_kinds_of_the_types_text_are_the_kinds_of_the_hook_call() {
    let kinds: BTreeSet<String> = ferrobase_pkg_dav::hooks::HOOK_KINDS.iter().map(|kind| (*kind).to_string()).collect();
    let text = Dav::default().registry_types().expect("a types text");
    assert_eq!(hook_kinds_of_text(text), (true, kinds.clone()), "the d.ts key");
    let readme = include_str!("../../../client/README.md");
    let block = readme.split("```ts\ninterface DavHookInput {").nth(1).expect("the README has DavHookInput");
    assert_eq!(hook_kinds_of_text(&format!("interface DavHookInput {{{block}")), (true, kinds), "the README key");
}

/// D5 (final review M5): a `start` with a context that is not the one of `router` makes a new state, and writes the
/// `error` line `dav_state_mismatch` (the walks of the router's state then do not stop with the package). The twin: a
/// `start` with the context of `router` writes no such line.
#[test]
fn a_start_with_another_context_writes_a_line() {
    let (first, _first_dir) = context(BTreeMap::new());
    let (second, _second_dir) = context(BTreeMap::new());
    let (first, second) = (Arc::new(first), Arc::new(second));
    let mismatches = |start: &Arc<PackageContext>| {
        let dav = Dav::default();
        let (log, ()) = ferrobase_testlog::capture(|| {
            let _router = dav.router(&first);
            drop(dav.start(start.clone()));
        });
        log.events.iter().filter(|event| event.field("event") == Some("dav_state_mismatch") && event.level == tracing::Level::ERROR).count()
    };
    assert_eq!(mismatches(&second), 1, "another context");
    assert_eq!(mismatches(&first), 0, "the context of the router");
}
