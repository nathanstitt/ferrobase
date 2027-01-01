//! The npm rules on recorded real packages (plan 4g, Task 10, spec 24 risk 5): RP1-RP4.
//!
//! `tests/fixtures/npm-real/` holds the abbreviated packuments and the tarballs that `examples/record_npm.rs` read from
//! the public registry in 2026-12. The fake registry serves them, so no test reaches the network. The packuments keep
//! each version that the registry listed (so the pick runs on real version lists), except the pre-release versions of
//! `use-sync-external-store` (about 2 400; the recorder drops them, see its header); the tarballs are the recorded
//! versions only.
//! The registry has newer versions than the recorded ones (`debug` 4.4.3, `zustand` 5.1.0): a test that needs a
//! recorded tarball names the exact version.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ferrobase_data::{LockRow, PackageName};
use ferrobase_packages::npm::fake::{FakePackage, FakeRegistry, FakeVersion};
use ferrobase_packages::npm::store::make_writable_for_tests;
use ferrobase_packages::npm::{
    AppPin, DepSpec, DepsInput, DepsRefusal, DepsRoot, EdgeTarget, HttpRegistry, Integrity, Modules, NpmName, NpmVersion, Packument,
    Platform, Registry, RegistrySettings, Resolved, Store, UnpackLimits, parse_edges, resolve_deps,
};
use sha1::{Digest, Sha1};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/npm-real");
const LIMIT: u64 = 64 * 1024 * 1024;
const LIMITS: UnpackLimits = UnpackLimits { max_bytes: 256 * 1024 * 1024, max_entries: 100_000 };
/// 1% of the name budget (2 000) and of the row budget (10 000) of ruling 29.
const NAME_BUDGET_PERCENT: usize = 20;
const ROW_BUDGET_PERCENT: usize = 100;

/// The recorded names.
const RECORDED: [&str; 8] =
    ["debug", "ms", "zustand", "use-sync-external-store", "nanoid", "@floating-ui/core", "@floating-ui/utils", "tslib"];

/// The recorded tarballs: name and version.
const TARBALLS: [(&str, &str); 9] = [
    ("debug", "4.4.1"),
    ("ms", "2.1.3"),
    ("ms", "0.1.0"),
    ("zustand", "5.0.6"),
    ("use-sync-external-store", "1.5.0"),
    ("nanoid", "5.1.5"),
    ("@floating-ui/core", "1.7.2"),
    ("@floating-ui/utils", "0.2.10"),
    ("tslib", "2.8.1"),
];

/// The roots of the exact recorded versions (a tarball is recorded for each).
const PINNED: [(&str, &str); 7] = [
    ("debug", "4.4.1"),
    ("zustand", "5.0.6"),
    ("use-sync-external-store", "1.5.0"),
    ("nanoid", "5.1.5"),
    ("@floating-ui/core", "1.7.2"),
    ("@floating-ui/utils", "0.2.10"),
    ("tslib", "2.8.1"),
];

/// The roots of ranges (the registry picks the version that is the newest today).
const RANGES: [(&str, &str); 5] =
    [("debug", "^4"), ("zustand", "^5"), ("use-sync-external-store", "^1.5"), ("nanoid", "^5"), ("@floating-ui/core", "^1")];

fn name(text: &str) -> NpmName {
    NpmName::parse(text).expect("name")
}

fn fixture_dir() -> PathBuf {
    PathBuf::from(FIXTURES)
}

fn recorded_packument(text: &str) -> Packument {
    let path = fixture_dir().join(format!("{}.json", name(text).url_part()));
    let bytes = fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    Packument::parse(&bytes, &name(text)).expect("the recorded packument parses")
}

fn recorded_tarball(text: &str, version: &str) -> Vec<u8> {
    let path = fixture_dir().join("tarballs").join(format!("{}-{version}.tgz", name(text).dir_part()));
    fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn linux() -> Platform {
    Platform { os: "linux".to_owned(), cpu: "x64".to_owned(), libc: Some("glibc".to_owned()) }
}

/// The root package: one version that depends on `deps`.
fn app_package(deps: &[(&str, &str)]) -> FakePackage {
    let files = vec![
        ("package.json".to_owned(), b"{\"name\":\"acme-app\",\"version\":\"1.0.0\"}".to_vec()),
        ("index.js".to_owned(), b"export const app = 1\n".to_vec()),
    ];
    let dependencies = deps.iter().map(|(dep, range)| ((*dep).to_owned(), (*range).to_owned())).collect();
    FakePackage {
        name: "acme-app".to_owned(),
        versions: vec![FakeVersion { version: "1.0.0".to_owned(), files, dependencies, ..FakeVersion::default() }],
        ..FakePackage::default()
    }
}

/// The fake registry that serves a recorded directory and the root package, a client of it, and the packuments that the
/// client read (the resolver is synchronous: it reads a map).
struct Real {
    /// The server stops when it drops.
    _fake: FakeRegistry,
    registry: HttpRegistry,
    packuments: BTreeMap<NpmName, Arc<Packument>>,
}

impl Real {
    async fn start(dir: &Path, names: &[&str], deps: &[(&str, &str)]) -> Real {
        let fake = FakeRegistry::start_recorded(dir, vec![app_package(deps)]).await;
        let settings = RegistrySettings::new(&fake.url(), None, LIMIT).expect("settings");
        let registry = HttpRegistry::new(settings).expect("client");
        let mut packuments = BTreeMap::new();
        for text in names.iter().copied().chain(["acme-app"]) {
            let key = name(text);
            let bytes = match registry.packument(&key).await {
                Ok(bytes) => bytes,
                Err(error) => panic!("the packument of {text}: {error}"),
            };
            packuments.insert(key.clone(), Arc::new(Packument::parse(&bytes, &key).expect("the served packument parses")));
        }
        Real { _fake: fake, registry, packuments }
    }

    async fn all(deps: &[(&str, &str)]) -> Real {
        Real::start(&fixture_dir(), &RECORDED, deps).await
    }

    fn resolve(&self) -> Result<Resolved, DepsRefusal> {
        let app = name("acme-app");
        let meta = self.packuments.get(&app).and_then(|packument| packument.versions.get("1.0.0")).expect("the root version").clone();
        let roots = [DepsRoot { package: PackageName::parse("crm").expect("package"), npm: app.clone(), meta, git: None }];
        let pins = [AppPin { name: name("react"), version: NpmVersion::parse("19.1.0").expect("version") }];
        let package_npm_names = BTreeSet::from([app]);
        let platform = linux();
        let input = DepsInput {
            roots: &roots,
            pins: &pins,
            locked: &[],
            kept: &[],
            package_npm_names: &package_npm_names,
            trusted: &BTreeSet::new(),
            platform: &platform,
        };
        resolve_deps(&input, &mut self.packuments.clone())
    }

    fn resolved(&self) -> Resolved {
        match self.resolve() {
            Ok(resolved) => resolved,
            Err(refusal) => panic!("the resolve was refused: {refusal:?}"),
        }
    }
}

fn names_of(resolved: &Resolved) -> BTreeSet<&str> {
    resolved.rows.iter().map(|row| row.name.as_str()).collect()
}

fn row<'a>(resolved: &'a Resolved, npm: &str) -> &'a LockRow {
    resolved.rows.iter().find(|row| row.name == npm).unwrap_or_else(|| panic!("no row of {npm}: {:?}", names_of(resolved)))
}

/// The version that the dependency edge `key` of the row `from` reaches.
fn dependency_version(resolved: &Resolved, from: &str, key: &str) -> String {
    let edges = parse_edges(&row(resolved, from).dependencies).expect("edges");
    match edges.get(key).map(|edge| &edge.to) {
        Some(EdgeTarget::Version(version)) => version.clone(),
        other => panic!("{from} has no version edge to {key}: {other:?}"),
    }
}

/// RP1: each recorded packument parses, the pick runs on its real list, and each recorded version has a sha512 value.
#[test]
fn the_real_packuments_parse_and_pick() {
    for text in RECORDED {
        let packument = recorded_packument(text);
        assert!(!packument.versions.is_empty(), "{text} has versions");
        assert!(packument.dist_tags.contains_key("latest"), "{text} has the tag latest");
    }
    // Real lists: `debug` has dozens of versions, and `ms` has 2011 ones beside the 2.1.3 of today.
    let debug = recorded_packument("debug");
    assert!(debug.versions.len() > 50, "{} versions", debug.versions.len());
    let key = name("debug");
    let caret = DepSpec::parse("^4").expect("range");
    let picked = debug.pick(&caret.target(&key).expect("a registry spec").1).expect("^4 picks a version");
    assert_eq!(picked.version.as_str(), debug.dist_tags["latest"], "a range that latest satisfies picks latest");
    let exact = DepSpec::parse("4.4.1").expect("range");
    assert_eq!(debug.pick(&exact.target(&key).expect("a registry spec").1).map(|meta| meta.version.as_str()), Some("4.4.1"));
    assert!(debug.versions.get("4.4.1").is_some_and(|meta| meta.dependencies.contains_key("ms")));
    for (text, version) in TARBALLS {
        let meta = recorded_packument(text).versions.get(version).cloned().unwrap_or_else(|| panic!("{text}@{version} is recorded"));
        let integrity = meta.integrity(&name(text)).unwrap_or_else(|error| panic!("{text}@{version}: {error}"));
        assert!(integrity.to_sri().starts_with("sha512-"), "{text}@{version}");
    }
}

/// RP2: the tree of five roots, with the ranges of a real app, and the pin `react 19.1.0`.
#[tokio::test]
async fn the_real_tree_resolves() {
    let real = Real::all(&RANGES).await;
    let resolved = real.resolved();
    let names = names_of(&resolved);
    for expected in ["acme-app", "debug", "ms", "zustand", "use-sync-external-store", "nanoid", "@floating-ui/core", "@floating-ui/utils"] {
        assert!(names.contains(expected), "{expected} is in {names:?}");
    }
    for absent in ["react", "immer", "@types/react", "tslib"] {
        assert!(!names.contains(absent), "{absent} is not in {names:?}");
    }
    // `ms` is under `debug` and `@floating-ui/utils` under `@floating-ui/core`: the edge reaches a row that exists.
    let ms = dependency_version(&resolved, "debug", "ms");
    assert!(resolved.rows.iter().any(|row| row.name == "ms" && row.version == ms));
    let utils = dependency_version(&resolved, "@floating-ui/core", "@floating-ui/utils");
    assert!(resolved.rows.iter().any(|row| row.name == "@floating-ui/utils" && row.version == utils));
    // The peer `react` of `use-sync-external-store` is the app's copy: an edge, and no row.
    let peers = parse_edges(&row(&resolved, "use-sync-external-store").peers).expect("edges");
    assert_eq!(peers.get("react").map(|edge| &edge.to), Some(&EdgeTarget::App));
    // The optional peers of `zustand` that nothing else reaches are not installed, and have no edge.
    let zustand = parse_edges(&row(&resolved, "zustand").peers).expect("edges");
    assert_eq!(zustand.get("react").map(|edge| &edge.to), Some(&EdgeTarget::App));
    assert!(zustand.contains_key("use-sync-external-store"), "reached by a root: {zustand:?}");
    assert!(!zustand.contains_key("immer") && !zustand.contains_key("@types/react"), "{zustand:?}");
    assert!(names.len() < NAME_BUDGET_PERCENT, "{} names", names.len());
    assert!(resolved.rows.len() < ROW_BUDGET_PERCENT, "{} rows", resolved.rows.len());
}

/// The twin of RP2: when no root reaches `use-sync-external-store`, the optional peers of `zustand` stay out.
#[tokio::test]
async fn the_optional_peers_of_zustand_are_not_installed_alone() {
    let real = Real::all(&[("zustand", "^5")]).await;
    let resolved = real.resolved();
    assert_eq!(names_of(&resolved), BTreeSet::from(["acme-app", "zustand"]));
    let peers = parse_edges(&row(&resolved, "zustand").peers).expect("edges");
    assert_eq!(peers.keys().map(String::as_str).collect::<Vec<_>>(), ["react"]);
}

/// RP3: each recorded tarball goes through the store, and the module tree of the pinned tree is made.
#[tokio::test]
async fn the_real_tarballs_unpack() {
    let data = ferrobase_testlog::private_tempdir();
    let app = ferrobase_testlog::private_tempdir();
    let store = Store::open(data.path()).expect("store");
    for (text, version) in TARBALLS {
        let meta = recorded_packument(text).versions.get(version).cloned().expect("recorded version");
        let integrity = meta.integrity(&name(text)).expect("integrity");
        let put = store.put(&integrity, &recorded_tarball(text, version), &LIMITS);
        assert!(put.is_ok(), "{text}@{version}: {put:?}");
        assert!(store.contains(&integrity), "{text}@{version}");
    }
    let real = Real::all(&PINNED).await;
    let resolved = real.resolved();
    assert_eq!(resolved.rows.len(), PINNED.len() + 2, "the root, the pinned roots and ms: {:?}", names_of(&resolved));
    for row in &resolved.rows {
        // The recorded tarballs are in the store; the root package is served by the fake.
        if row.name == "acme-app" {
            let bytes = real.registry.tarball(&name("acme-app"), &row.resolved).await.expect("the root tarball");
            let integrity = Integrity::parse(&row.integrity).expect("integrity");
            assert!(store.put(&integrity, &bytes, &LIMITS).is_ok());
        }
        assert!(store.contains(&Integrity::parse(&row.integrity).expect("integrity")), "{}@{}", row.name, row.version);
    }
    let react = app.path().join("node_modules/react");
    fs::create_dir_all(&react).expect("react dir");
    fs::write(react.join("package.json"), "{\"name\":\"react\",\"version\":\"19.1.0\"}").expect("react package.json");
    let modules = Modules::open(data.path()).expect("modules");
    let report = modules.materialize(&store, &resolved.rows, app.path()).expect("the module tree is made");
    assert_eq!(report.made.len(), resolved.rows.len(), "{report:?}");
    // The `exports` map of `nanoid` is in its package.json, and its files are in the tree.
    let nanoid = modules.package_dir(&name("nanoid"), &NpmVersion::parse("5.1.5").expect("version"), None);
    let manifest = fs::read_to_string(nanoid.join("package.json")).expect("package.json");
    assert!(manifest.contains("\"exports\""), "nanoid has an exports map");
    make_writable_for_tests(data.path()).expect("writable");
}

/// The recorder checks `ms@0.1.0` against its sha1 value when it has no sha512 value (pre-flight F34): the recorded
/// tarball has the `shasum` of its packument entry.
#[test]
fn the_old_tarball_has_its_shasum() {
    let meta = recorded_packument("ms").versions.get("0.1.0").cloned().expect("ms 0.1.0");
    let shasum = meta.shasum.expect("a shasum");
    assert_eq!(data_encoding::HEXLOWER.encode(&Sha1::digest(recorded_tarball("ms", "0.1.0"))), shasum);
}

/// The fixture of RP4: a copy of the recorded `ms` packument whose 2011 entry has the sha1 value only (as the registry
/// served it when the recorder was designed; it has a sha512 value now).
fn sha1_only_ms() -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    let mut packument: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture_dir().join("ms.json")).expect("ms.json")).expect("json");
    let dist = packument["versions"]["0.1.0"]["dist"].as_object_mut().expect("the dist of ms 0.1.0");
    assert!(dist.remove("integrity").is_some(), "the entry had a sha512 value");
    assert!(dist.contains_key("shasum"));
    fs::write(dir.path().join("ms.json"), serde_json::to_vec(&packument).expect("json")).expect("write");
    dir
}

/// RP4: a package that only has a sha1 value is refused, and its twin with the sha512 value resolves.
#[tokio::test]
async fn an_old_sha1_package_is_refused() {
    let dir = sha1_only_ms();
    let real = Real::start(dir.path(), &["ms"], &[("ms", "0.1.0")]).await;
    let refusal = real.resolve().expect_err("a sha1-only package is refused");
    assert_eq!(refusal.code, "npm_integrity_missing");
    assert!(refusal.details.iter().any(|detail| detail.contains("ms@0.1.0")), "{refusal:?}");

    let real = Real::start(&fixture_dir(), &["ms"], &[("ms", "0.1.0")]).await;
    let resolved = real.resolved();
    assert!(resolved.rows.iter().any(|row| row.name == "ms" && row.version == "0.1.0"));
}

/// The names of the recorded alias tree of `@isaacs/cliui` 8.0.2 (the tarballs of its versions are recorded).
const CLIUI_TREE: [&str; 11] = [
    "@isaacs/cliui",
    "ansi-regex",
    "ansi-styles",
    "color-convert",
    "color-name",
    "eastasianwidth",
    "emoji-regex",
    "is-fullwidth-code-point",
    "string-width",
    "strip-ansi",
    "wrap-ansi",
];

/// A real tree with `npm:` aliases: `@isaacs/cliui` has `string-width-cjs: npm:string-width@^4.2.0` beside the plain
/// `string-width@^5.1.2`. Each alias is an edge with the target name, and its row is a second version of the target.
#[tokio::test]
async fn a_real_alias_tree_resolves_and_materializes() {
    let real = Real::start(&fixture_dir(), &CLIUI_TREE, &[("@isaacs/cliui", "8.0.2")]).await;
    let resolved = real.resolved();
    let edges = parse_edges(&row(&resolved, "@isaacs/cliui").dependencies).expect("edges");
    for (alias, target) in [("string-width-cjs", "string-width"), ("strip-ansi-cjs", "strip-ansi"), ("wrap-ansi-cjs", "wrap-ansi")] {
        let edge = edges.get(alias).unwrap_or_else(|| panic!("no edge {alias}: {edges:?}"));
        assert_eq!(edge.name.as_deref(), Some(target), "{alias}");
        assert!(matches!(edge.to, EdgeTarget::Version(_)), "{alias}");
    }
    assert_eq!(edges["string-width-cjs"].to, EdgeTarget::Version("4.2.3".to_owned()));
    assert_eq!(edges["string-width"].to, EdgeTarget::Version("5.1.2".to_owned()));
    let widths: Vec<&str> = resolved.rows.iter().filter(|row| row.name == "string-width").map(|row| row.version.as_str()).collect();
    assert_eq!(widths, ["4.2.3", "5.1.2"]);

    let data = ferrobase_testlog::private_tempdir();
    let app = ferrobase_testlog::private_tempdir();
    let store = Store::open(data.path()).expect("store");
    for row in &resolved.rows {
        let bytes = match real.registry.tarball(&name(&row.name), &row.resolved).await {
            Ok(bytes) => bytes,
            Err(error) => panic!("the tarball of {}@{}: {error}", row.name, row.version),
        };
        let integrity = Integrity::parse(&row.integrity).expect("integrity");
        let put = store.put(&integrity, &bytes, &LIMITS);
        assert!(put.is_ok(), "{}@{}: {put:?}", row.name, row.version);
    }
    let modules = Modules::open(data.path()).expect("modules");
    let report = modules.materialize(&store, &resolved.rows, app.path()).expect("the module tree is made");
    assert_eq!(report.made.len(), resolved.rows.len(), "{report:?}");
    // The alias directory holds the target package, in the node_modules of the entry of `@isaacs/cliui`.
    let alias = data.path().join("packages/modules/@isaacs+cliui@8.0.2/node_modules/string-width-cjs/package.json");
    let manifest: serde_json::Value = serde_json::from_slice(&fs::read(&alias).expect("the alias directory")).expect("json");
    assert_eq!((manifest["name"].as_str(), manifest["version"].as_str()), (Some("string-width"), Some("4.2.3")));
    make_writable_for_tests(data.path()).expect("writable");
}
