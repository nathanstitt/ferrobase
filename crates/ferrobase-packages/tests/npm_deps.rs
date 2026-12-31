//! Tests of the npm dependency resolver (plan 4g, Task 7).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ferrobase_data::{GitIdentity, LockRow, PackageName};
use ferrobase_packages::npm::{
    AppPin, DepsInput, DepsRefusal, DepsRoot, Edge, EdgeTarget, FetchError, Metadata, NpmName, NpmVersion, Packument, Platform, Resolved,
    edges_json, parse_edges, resolve_deps,
};

const INTEGRITY: &str = "sha512-z4PhNX7vuL3xVChQ1m2AB9Yg5AULVxXcg/SpIdNs6c5H0NE8XYXysP+DGNKHfuwvY7kxvUdBeoGlODJ6+SfaPg==";

fn name(text: &str) -> NpmName {
    NpmName::parse(text).expect("name")
}

fn linux() -> Platform {
    Platform { os: "linux".to_owned(), cpu: "x64".to_owned(), libc: Some("glibc".to_owned()) }
}

/// One version entry: `body` is more JSON fields (with a leading comma), or empty.
fn entry(package: &str, version: &str, body: &str) -> String {
    format!(
        "\"{version}\": {{\"name\": \"{package}\", \"version\": \"{version}\", \"dist\": {{\"tarball\": \"http://r.test/{package}-{version}.tgz\", \"integrity\": \"{INTEGRITY}\"}}{body}}}"
    )
}

/// A packument with the dist-tags `tags`; each item is `(version, body)`.
fn packument_with_tags(package: &str, tags: &[(&str, &str)], versions: &[(&str, &str)]) -> Arc<Packument> {
    let entries: Vec<String> = versions.iter().map(|(version, body)| entry(package, version, body)).collect();
    let tags: Vec<String> = tags.iter().map(|(tag, version)| format!("\"{tag}\": \"{version}\"")).collect();
    let text = format!("{{\"name\": \"{package}\", \"dist-tags\": {{{}}}, \"versions\": {{{}}}}}", tags.join(","), entries.join(","));
    Arc::new(Packument::parse(text.as_bytes(), &name(package)).expect("packument"))
}

/// A packument whose `latest` is `latest`; each item is `(version, body)`.
fn packument_with_latest(package: &str, latest: &str, versions: &[(&str, &str)]) -> Arc<Packument> {
    packument_with_tags(package, &[("latest", latest)], versions)
}

/// A packument whose `latest` is its last version.
fn packument(package: &str, versions: &[(&str, &str)]) -> Arc<Packument> {
    let latest = versions.last().map_or("0.0.0", |(version, _)| *version);
    packument_with_latest(package, latest, versions)
}

type Map = BTreeMap<NpmName, Arc<Packument>>;

fn map(packuments: Vec<Arc<Packument>>) -> Map {
    packuments.into_iter().map(|packument| (packument.name.clone(), packument)).collect()
}

/// A root: the Ferrobase package `package` from the npm package `npm` at `version` with `body`.
fn root(package: &str, npm: &str, version: &str, body: &str) -> DepsRoot {
    let packument = packument(npm, &[(version, body)]);
    let meta = packument.versions.get(version).expect("version").clone();
    DepsRoot { package: PackageName::parse(package).expect("package"), npm: name(npm), meta, git: None }
}

fn pin(text: &str, version: &str) -> AppPin {
    AppPin { name: name(text), version: NpmVersion::parse(version).expect("version") }
}

fn lock_row(package: Option<&str>, npm: &str, version: &str, dependencies: &str, peers: &str) -> LockRow {
    LockRow {
        name: npm.to_owned(),
        version: version.to_owned(),
        integrity: INTEGRITY.to_owned(),
        resolved: format!("http://r.test/{npm}-{version}.tgz"),
        package: package.map(str::to_owned),
        dependencies: dependencies.to_owned(),
        peers: peers.to_owned(),
        optional: false,
        os: Vec::new(),
        cpu: Vec::new(),
        libc: Vec::new(),
        git: None,
    }
}

/// The input of one resolve.
struct Case {
    roots: Vec<DepsRoot>,
    pins: Vec<AppPin>,
    locked: Vec<LockRow>,
    kept: Vec<PackageName>,
    packages: BTreeSet<NpmName>,
    platform: Platform,
}

impl Case {
    fn new(roots: Vec<DepsRoot>) -> Case {
        let packages = roots.iter().map(|root| root.npm.clone()).collect();
        Case { roots, pins: Vec::new(), locked: Vec::new(), kept: Vec::new(), packages, platform: linux() }
    }

    fn run(&self, meta: &mut dyn Metadata) -> Result<Resolved, DepsRefusal> {
        let input = DepsInput {
            roots: &self.roots,
            pins: &self.pins,
            locked: &self.locked,
            kept: &self.kept,
            package_npm_names: &self.packages,
            trusted: &BTreeSet::new(),
            platform: &self.platform,
        };
        resolve_deps(&input, meta)
    }

    fn ok(&self, mut meta: Map) -> Resolved {
        self.run(&mut meta).expect("resolved")
    }

    fn refused(&self, mut meta: Map) -> DepsRefusal {
        self.run(&mut meta).expect_err("refused")
    }
}

/// The `(name, version)` of each row.
fn keys(resolved: &Resolved) -> Vec<(String, String)> {
    resolved.rows.iter().map(|row| (row.name.clone(), row.version.clone())).collect()
}

fn key(name: &str, version: &str) -> (String, String) {
    (name.to_owned(), version.to_owned())
}

fn row<'a>(resolved: &'a Resolved, npm: &str, version: &str) -> &'a LockRow {
    resolved.rows.iter().find(|row| row.name == npm && row.version == version).expect("row")
}

fn versions_of(resolved: &Resolved, npm: &str) -> Vec<String> {
    resolved.rows.iter().filter(|row| row.name == npm).map(|row| row.version.clone()).collect()
}

/// True when one warning starts with `code` and holds `part`.
fn warned(resolved: &Resolved, code: &str, part: &str) -> bool {
    resolved.warnings.iter().any(|warning| warning.starts_with(code) && warning.contains(part))
}

fn detail_has(refusal: &DepsRefusal, part: &str) -> bool {
    refusal.details.iter().any(|detail| detail.contains(part))
}

#[test]
fn a_chain_and_a_shared_dependency() {
    let crm = root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"debug": "^4"}"#);
    let cal = root("cal", "@acme/cal", "1.0.0", r#", "dependencies": {"ms": "^2"}"#);
    let index = || {
        map(vec![
            packument("debug", &[("4.3.4", r#", "dependencies": {"ms": "^2"}"#)]),
            packument("ms", &[("1.0.0", ""), ("2.1.2", ""), ("2.1.3", "")]),
        ])
    };
    let resolved = Case::new(vec![crm, cal]).ok(index());
    assert_eq!(keys(&resolved), vec![key("@acme/cal", "1.0.0"), key("@acme/crm", "1.0.0"), key("debug", "4.3.4"), key("ms", "2.1.3")]);
    assert_eq!(row(&resolved, "debug", "4.3.4").dependencies, r#"{"ms":{"range":"^2","to":"2.1.3"}}"#);
    assert_eq!(row(&resolved, "@acme/crm", "1.0.0").dependencies, r#"{"debug":{"range":"^4","to":"4.3.4"}}"#);
    assert_eq!(row(&resolved, "@acme/cal", "1.0.0").dependencies, r#"{"ms":{"range":"^2","to":"2.1.3"}}"#);
    assert_eq!(row(&resolved, "@acme/crm", "1.0.0").package.as_deref(), Some("crm"));
    assert_eq!(row(&resolved, "@acme/cal", "1.0.0").package.as_deref(), Some("cal"));
    let ms = row(&resolved, "ms", "2.1.3");
    assert_eq!(ms.package, None);
    assert_eq!(ms.integrity, INTEGRITY);
    assert_eq!(ms.resolved, "http://r.test/ms-2.1.3.tgz");
    assert_eq!(ms.peers, "{}");
    assert!(!ms.optional);
    assert!(resolved.warnings.is_empty(), "{:?}", resolved.warnings);

    // Two ranges that no one version satisfies give two rows of one name.
    let crm = root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"ms": "^1"}"#);
    let cal = root("cal", "@acme/cal", "1.0.0", r#", "dependencies": {"ms": "^2"}"#);
    let resolved = Case::new(vec![crm, cal]).ok(index());
    assert_eq!(versions_of(&resolved, "ms"), vec!["1.0.0", "2.1.3"]);
}

#[test]
fn locked_rows_are_kept() {
    let packuments = || vec![packument("ms", &[("2.1.2", ""), ("2.1.3", ""), ("3.0.0", "")]), packument("tiny", &[("1.0.0", "")])];
    let index = || map(packuments());
    let locked_ms = lock_row(None, "ms", "2.1.2", r#"{"tiny":{"range":"^1","to":"1.0.0"}}"#, "{}");
    let mut locked_tiny = lock_row(None, "tiny", "1.0.0", "{}", "{}");
    locked_tiny.os = vec!["linux".to_owned(), "darwin".to_owned()];
    let stray = lock_row(None, "stray", "1.0.0", "{}", "{}");

    // The locked `ms` 2.1.2 satisfies `^2`: it stays, with its locked edges, and the lock's platform lists suffice:
    // no packument is fetched.
    let mut case = Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"ms": "^2"}"#)]);
    case.locked = vec![locked_ms.clone(), locked_tiny.clone(), stray.clone()];
    let mut recording = Recording::new(packuments());
    let resolved = case.run(&mut recording).expect("resolved");
    assert!(recording.fetched.is_empty(), "{:?}", recording.fetched);
    assert_eq!(row(&resolved, "tiny", "1.0.0"), &locked_tiny);
    assert_eq!(keys(&resolved), vec![key("@acme/crm", "1.0.0"), key("ms", "2.1.2"), key("tiny", "1.0.0")]);
    assert_eq!(row(&resolved, "ms", "2.1.2"), &locked_ms);
    assert_eq!(row(&resolved, "@acme/crm", "1.0.0").dependencies, r#"{"ms":{"range":"^2","to":"2.1.2"}}"#);

    // `^3` has no locked fit: a new row; the locked rows that nothing reaches leave the set.
    let mut case = Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"ms": "^3"}"#)]);
    case.locked = vec![locked_ms.clone(), locked_tiny.clone(), stray.clone()];
    let resolved = case.ok(index());
    assert_eq!(keys(&resolved), vec![key("@acme/crm", "1.0.0"), key("ms", "3.0.0")]);

    // A kept package: its locked root and each row that it reaches, unchanged, with an empty `Metadata`.
    let old = lock_row(Some("old"), "@acme/old", "1.0.0", r#"{"left-pad":{"range":"1.3.0","to":"1.3.0"}}"#, "{}");
    let mut left_pad = lock_row(None, "left-pad", "1.3.0", "{}", "{}");
    left_pad.optional = false;
    let mut case = Case::new(Vec::new());
    case.locked = vec![stray, left_pad.clone(), old.clone()];
    case.kept = vec![PackageName::parse("old").expect("package")];
    case.packages.insert(name("@acme/old"));
    let resolved = case.ok(Map::new());
    assert_eq!(resolved.rows, vec![old, left_pad]);
}

#[test]
fn unsupported_and_platform() {
    let crm = |body: &str| Case::new(vec![root("crm", "@acme/crm", "1.0.0", body)]);

    // A git spec is a git edge (lane git, Task 7): a map of packuments has no git source.
    let refusal = crm(r#", "dependencies": {"r": "github:u/r"}"#).refused(Map::new());
    assert_eq!(refusal.code, "git_fetch_failed");
    assert!(detail_has(&refusal, "@acme/crm@1.0.0 → r@github:u/r: this resolve has no git source"), "{refusal:?}");
    let refusal = crm(r#", "dependencies": {"r": "git://x.test/u/r.git"}"#).refused(Map::new());
    assert_eq!(refusal.code, "git_spec_unsupported");
    assert!(detail_has(&refusal, "@acme/crm@1.0.0 → r@git://x.test/u/r.git: "), "{refusal:?}");

    let refusal = crm(r#", "dependencies": {"a": "npm:a@npm:b@1"}"#).refused(Map::new());
    assert_eq!(refusal.code, "npm_spec_unsupported");
    assert!(detail_has(&refusal, "alias of alias"), "{refusal:?}");

    let resolved = crm(r#", "optionalDependencies": {"r": "git+https://x.test/r.git"}"#).ok(Map::new());
    assert_eq!(row(&resolved, "@acme/crm", "1.0.0").dependencies, "{}");
    assert!(warned(&resolved, "npm_optional_skipped", "r@git+https://x.test/r.git"), "{:?}", resolved.warnings);
    assert_eq!(resolved.warnings.len(), 1);

    let win = || map(vec![packument("win", &[("1.0.0", r#", "os": ["win32"]"#)])]);
    let refusal = crm(r#", "dependencies": {"win": "^1"}"#).refused(win());
    assert_eq!(refusal.code, "npm_platform");
    assert!(detail_has(&refusal, "@acme/crm@1.0.0 → win@^1: "), "{refusal:?}");

    let resolved = crm(r#", "optionalDependencies": {"win": "^1"}"#).ok(win());
    assert!(versions_of(&resolved, "win").is_empty());
    assert!(warned(&resolved, "npm_optional_skipped", "win@^1"), "{:?}", resolved.warnings);

    // The twin: on win32 the same dependency resolves.
    let mut case = crm(r#", "dependencies": {"win": "^1"}"#);
    case.platform = Platform { os: "win32".to_owned(), cpu: "x64".to_owned(), libc: None };
    let resolved = case.ok(win());
    assert_eq!(versions_of(&resolved, "win"), vec!["1.0.0"]);
}

#[test]
fn a_peer_goes_to_the_pin() {
    let index = || {
        map(vec![
            packument("react", &[("18.3.1", ""), ("19.1.0", "")]),
            packument("use-x", &[("1.0.0", r#", "peerDependencies": {"react": "^18 || ^19"}"#)]),
            packument("use-y", &[("1.0.0", r#", "peerDependencies": {"react": "^17"}"#)]),
        ])
    };
    let with_pin = |body: &str| {
        let mut case = Case::new(vec![root("crm", "@acme/crm", "1.0.0", body)]);
        case.pins = vec![pin("react", "19.1.0")];
        case
    };

    let resolved = with_pin(r#", "dependencies": {"use-x": "^1"}"#).ok(index());
    assert_eq!(row(&resolved, "use-x", "1.0.0").peers, r#"{"react":{"range":"^18 || ^19","to":"app"}}"#);
    assert!(versions_of(&resolved, "react").is_empty());
    assert!(resolved.warnings.is_empty(), "{:?}", resolved.warnings);

    let resolved = with_pin(r#", "dependencies": {"use-y": "^1"}"#).ok(index());
    assert_eq!(row(&resolved, "use-y", "1.0.0").peers, r#"{"react":{"range":"^17","to":"app"}}"#);
    assert!(warned(&resolved, "npm_peer_range_unmet", "use-y@1.0.0 → react@^17"), "{:?}", resolved.warnings);

    let resolved = with_pin(r#", "dependencies": {"react": "^19"}"#).ok(index());
    assert_eq!(row(&resolved, "@acme/crm", "1.0.0").dependencies, r#"{"react":{"range":"^19","to":"app"}}"#);
    assert!(versions_of(&resolved, "react").is_empty());
    assert!(resolved.warnings.is_empty(), "{:?}", resolved.warnings);

    let resolved = with_pin(r#", "dependencies": {"react": "^18"}"#).ok(index());
    assert_eq!(versions_of(&resolved, "react"), vec!["18.3.1"]);
    assert_eq!(row(&resolved, "@acme/crm", "1.0.0").dependencies, r#"{"react":{"range":"^18","to":"18.3.1"}}"#);
    assert!(warned(&resolved, "npm_duplicate_of_app", "@acme/crm@1.0.0 → react@^18"), "{:?}", resolved.warnings);
}

#[test]
fn one_peer_version_for_the_set() {
    let index = |b_peer: &str| {
        map(vec![
            packument("a", &[("1.0.0", r#", "peerDependencies": {"zustand": "^4"}"#)]),
            packument("b", &[("1.0.0", &format!(r#", "peerDependencies": {{"zustand": "{b_peer}"}}"#))]),
            packument("zustand", &[("4.4.0", ""), ("4.5.2", ""), ("5.0.0", "")]),
        ])
    };
    let case = Case::new(vec![
        root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"a": "^1"}"#),
        root("cal", "@acme/cal", "1.0.0", r#", "dependencies": {"b": "^1"}"#),
    ]);

    let resolved = case.ok(index("^4.5"));
    assert_eq!(versions_of(&resolved, "zustand"), vec!["4.5.2"]);
    assert_eq!(row(&resolved, "a", "1.0.0").peers, r#"{"zustand":{"range":"^4","to":"4.5.2"}}"#);
    assert_eq!(row(&resolved, "b", "1.0.0").peers, r#"{"zustand":{"range":"^4.5","to":"4.5.2"}}"#);
    assert!(!row(&resolved, "zustand", "4.5.2").optional);

    let refusal = case.refused(index("^5"));
    assert_eq!(refusal.code, "npm_peer_conflict");
    assert!(detail_has(&refusal, "a@1.0.0 → zustand@^4: "), "{refusal:?}");
    assert!(detail_has(&refusal, "b@1.0.0 → zustand@^5: "), "{refusal:?}");
    let mut sorted = refusal.details.clone();
    sorted.sort();
    assert_eq!(refusal.details, sorted);
}

#[test]
fn an_optional_peer_is_not_installed_alone() {
    let a = r#", "peerDependencies": {"immer": "^10"}, "peerDependenciesMeta": {"immer": {"optional": true}}"#;
    let index = || {
        map(vec![
            packument("a", &[("1.0.0", a)]),
            packument("b", &[("1.0.0", r#", "dependencies": {"immer": "^10"}"#)]),
            packument("immer", &[("10.1.0", "")]),
        ])
    };
    let resolved = Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"a": "^1"}"#)]).ok(index());
    assert!(versions_of(&resolved, "immer").is_empty());
    assert_eq!(row(&resolved, "a", "1.0.0").peers, "{}");
    assert!(resolved.warnings.is_empty(), "{:?}", resolved.warnings);

    let resolved = Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"a": "^1", "b": "^1"}"#)]).ok(index());
    assert_eq!(versions_of(&resolved, "immer"), vec!["10.1.0"]);
    assert_eq!(row(&resolved, "a", "1.0.0").peers, r#"{"immer":{"range":"^10","to":"10.1.0"}}"#);
}

#[test]
fn a_package_is_no_npm_edge() {
    let case = |body: &str| {
        let mut case = Case::new(vec![root("crm", "@acme/crm", "1.0.0", body)]);
        case.packages.insert(name("@acme/ferrobase-calendar"));
        case
    };
    let resolved = case(r#", "peerDependencies": {"@acme/ferrobase-calendar": "^1"}"#).ok(Map::new());
    assert_eq!(keys(&resolved), vec![key("@acme/crm", "1.0.0")]);
    assert_eq!(row(&resolved, "@acme/crm", "1.0.0").peers, "{}");

    let refusal = case(r#", "dependencies": {"@acme/ferrobase-calendar": "^1"}"#).refused(Map::new());
    assert_eq!(refusal.code, "npm_dependency_is_package");
    assert!(detail_has(&refusal, "@acme/crm@1.0.0 → @acme/ferrobase-calendar@^1: "), "{refusal:?}");
    // Ruling 17 of plan package-imports: the text names the way that works.
    for part in ["peerDependencies", "peerVersions", "npm name"] {
        assert!(detail_has(&refusal, part), "{part}: {refusal:?}");
    }
}

#[test]
fn sha1_only_is_refused() {
    let old = r#"{"name": "old", "dist-tags": {"latest": "1.0.0"}, "versions": {"1.0.0": {"name": "old", "version": "1.0.0",
        "dist": {"tarball": "http://r.test/old-1.0.0.tgz", "shasum": "0123456789abcdef0123456789abcdef01234567"}}}}"#;
    let index = || map(vec![Arc::new(Packument::parse(old.as_bytes(), &name("old")).expect("packument"))]);
    let crm = |body: &str| Case::new(vec![root("crm", "@acme/crm", "1.0.0", body)]);

    let refusal = crm(r#", "dependencies": {"old": "^1"}"#).refused(index());
    assert_eq!(refusal.code, "npm_integrity_missing");
    assert!(detail_has(&refusal, "@acme/crm@1.0.0 → old@^1: "), "{refusal:?}");

    let resolved = crm(r#", "optionalDependencies": {"old": "^1"}"#).ok(index());
    assert!(versions_of(&resolved, "old").is_empty());
    assert!(warned(&resolved, "npm_optional_skipped", "old@^1"), "{:?}", resolved.warnings);
}

/// A `Metadata` that keeps its packuments in a list (in the order given) and records each `prefetch` and each fetch.
struct Recording {
    packuments: Vec<Arc<Packument>>,
    prefetched: Vec<Vec<String>>,
    fetched: Vec<String>,
}

impl Recording {
    fn new(packuments: Vec<Arc<Packument>>) -> Recording {
        Recording { packuments, prefetched: Vec::new(), fetched: Vec::new() }
    }
}

impl Metadata for Recording {
    fn prefetch(&mut self, names: &[NpmName]) {
        self.prefetched.push(names.iter().map(|name| name.as_str().to_owned()).collect());
    }

    fn packument(&mut self, name: &NpmName) -> Result<Arc<Packument>, FetchError> {
        self.fetched.push(name.as_str().to_owned());
        self.packuments
            .iter()
            .find(|packument| &packument.name == name)
            .cloned()
            .ok_or_else(|| FetchError { code: "npm_not_found", message: name.as_str().to_owned() })
    }
}

#[test]
fn the_result_does_not_depend_on_order() {
    let packuments = vec![
        packument("debug", &[("4.3.4", r#", "dependencies": {"ms": "^2", "supports-color": "^9"}"#)]),
        packument("ms", &[("2.1.2", ""), ("2.1.3", "")]),
        packument("supports-color", &[("9.4.0", "")]),
    ];
    let roots = vec![
        root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"debug": "^4"}"#),
        root("cal", "@acme/cal", "1.0.0", r#", "dependencies": {"ms": "^2"}"#),
    ];
    let locked = vec![lock_row(None, "stray", "1.0.0", "{}", "{}"), lock_row(None, "ms", "2.1.2", "{}", "{}")];

    let mut forward = Recording::new(packuments.clone());
    let mut case = Case::new(roots.clone());
    case.locked = locked.clone();
    let first = case.run(&mut forward).expect("resolved");

    let mut backward = Recording::new(packuments.into_iter().rev().collect());
    let mut case = Case::new(roots.into_iter().rev().collect());
    case.locked = locked.into_iter().rev().collect();
    let second = case.run(&mut backward).expect("resolved");

    assert_eq!(first.rows, second.rows);
    assert_eq!(first.warnings, second.warnings);
    assert_eq!(
        keys(&first),
        vec![
            key("@acme/cal", "1.0.0"),
            key("@acme/crm", "1.0.0"),
            key("debug", "4.3.4"),
            key("ms", "2.1.2"),
            key("supports-color", "9.4.0")
        ]
    );
    // The locked `ms` is reused from the lock: no prefetch and no fetch of it.
    assert_eq!(forward.prefetched, vec![vec!["debug".to_owned()], vec!["supports-color".to_owned()]]);
    assert!(!forward.fetched.contains(&"ms".to_owned()), "{:?}", forward.fetched);
    assert_eq!(forward.prefetched, backward.prefetched);
    for names in &forward.prefetched {
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, &sorted);
    }
}

#[test]
fn a_cycle_gives_one_row_each() {
    let index = map(vec![
        packument("a", &[("1.0.0", r#", "dependencies": {"b": "^1"}"#)]),
        packument("b", &[("1.0.0", r#", "dependencies": {"a": "^1"}"#)]),
    ]);
    let resolved = Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"a": "^1"}"#)]).ok(index);
    assert_eq!(keys(&resolved), vec![key("@acme/crm", "1.0.0"), key("a", "1.0.0"), key("b", "1.0.0")]);
    assert_eq!(row(&resolved, "a", "1.0.0").dependencies, r#"{"b":{"range":"^1","to":"1.0.0"}}"#);
    assert_eq!(row(&resolved, "b", "1.0.0").dependencies, r#"{"a":{"range":"^1","to":"1.0.0"}}"#);

    // A chain of new names: 2 000 names pass, 2 001 pass the name budget.
    let chain = |length: usize| {
        let mut packuments = Vec::new();
        for index in 1..=length {
            let body = if index < length { format!(r#", "dependencies": {{"n{}": "^1"}}"#, index + 1) } else { String::new() };
            packuments.push(packument(&format!("n{index}"), &[("1.0.0", &body)]));
        }
        map(packuments)
    };
    let case = Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"n1": "^1"}"#)]);
    let resolved = case.ok(chain(2_000));
    assert_eq!(resolved.rows.len(), 2_001);
    let refusal = case.refused(chain(2_001));
    assert_eq!(refusal.code, "npm_too_large");
    assert!(detail_has(&refusal, "2000 npm names"), "{refusal:?}");
}

#[test]
fn a_bundled_dependency_has_no_edge() {
    let index = map(vec![packument("x", &[("1.0.0", r#", "dependencies": {"y": "^1"}, "bundleDependencies": ["y"]"#)])]);
    let resolved = Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"x": "^1"}"#)]).ok(index);
    assert_eq!(keys(&resolved), vec![key("@acme/crm", "1.0.0"), key("x", "1.0.0")]);
    assert_eq!(row(&resolved, "x", "1.0.0").dependencies, "{}");
}

#[test]
fn an_alias_resolves_its_target() {
    let cliui = r#", "dependencies": {"string-width": "^5.1.2", "string-width-cjs": "npm:string-width@^4.2.0"}"#;
    let index = || {
        map(vec![
            packument("@isaacs/cliui", &[("8.0.2", cliui)]),
            packument_with_latest("string-width", "4.2.3", &[("4.2.3", ""), ("5.1.2", "")]),
        ])
    };
    let resolved = Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"@isaacs/cliui": "^8"}"#)]).ok(index());
    assert_eq!(versions_of(&resolved, "string-width"), vec!["4.2.3", "5.1.2"]);
    assert!(versions_of(&resolved, "string-width-cjs").is_empty());
    let text = &row(&resolved, "@isaacs/cliui", "8.0.2").dependencies;
    assert_eq!(
        text,
        r#"{"string-width":{"range":"^5.1.2","to":"5.1.2"},"string-width-cjs":{"range":"npm:string-width@^4.2.0","name":"string-width","to":"4.2.3"}}"#
    );
    let edges = parse_edges(text).expect("edges");
    assert_eq!(edges_json(&edges), *text);
    let alias = edges.get("string-width-cjs").expect("alias");
    assert_eq!(alias.name.as_deref(), Some("string-width"));
    assert_eq!(alias.to, EdgeTarget::Version("4.2.3".to_owned()));
    assert_eq!(alias.target("string-width-cjs"), "string-width");
    assert_eq!(edges.get("string-width").expect("plain").target("string-width"), "string-width");

    // No request is the tag `latest` (4.2.3 here, not the highest).
    let resolved = Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"sw": "npm:string-width"}"#)]).ok(index());
    assert_eq!(
        row(&resolved, "@acme/crm", "1.0.0").dependencies,
        r#"{"sw":{"range":"npm:string-width","name":"string-width","to":"4.2.3"}}"#
    );
}

#[test]
fn the_edge_json_has_one_form() {
    let mut edges = BTreeMap::new();
    edges.insert("react".to_owned(), Edge { range: "^19".to_owned(), name: None, to: EdgeTarget::App, git: None });
    edges.insert("x\"y".to_owned(), Edge { range: "^1".to_owned(), name: None, to: EdgeTarget::Version("1.0.0".to_owned()), git: None });
    assert_eq!(edges_json(&edges), r#"{"react":{"range":"^19","to":"app"},"x\"y":{"range":"^1","to":"1.0.0"}}"#);
    assert_eq!(edges_json(&BTreeMap::new()), "{}");
    assert!(parse_edges("{}").expect("empty").is_empty());
    assert!(parse_edges(r#"{"react":{"to":"app","range":"^19"}}"#).is_ok());
    for bad in [
        "[]",
        "not json",
        r#"{"react":{"range":"^19"}}"#,
        r#"{"react":{"range":"^19","to":"app","more":1}}"#,
        r#"{"react":{"range":1,"to":"app"}}"#,
        r#"{"../x":{"range":"^1","to":"1.0.0"}}"#,
        r#"{"x":{"range":"npm:../y@1","name":"../y","to":"1.0.0"}}"#,
        r#"{"x":{"range":"^1","to":"not a version"}}"#,
    ] {
        assert_eq!(parse_edges(bad).expect_err(bad).code, "npm_metadata", "{bad}");
    }
}

#[test]
fn two_aliases_of_one_target() {
    let index = || map(vec![packument_with_latest("x", "2.0.0", &[("1.0.0", ""), ("1.2.0", ""), ("2.0.0", "")])]);
    let crm = |body: &str| Case::new(vec![root("crm", "@acme/crm", "1.0.0", body)]);

    let resolved = crm(r#", "dependencies": {"x1": "npm:x@^1", "x2": "npm:x@^1.1"}"#).ok(index());
    assert_eq!(versions_of(&resolved, "x"), vec!["1.2.0"]);
    assert_eq!(
        row(&resolved, "@acme/crm", "1.0.0").dependencies,
        r#"{"x1":{"range":"npm:x@^1","name":"x","to":"1.2.0"},"x2":{"range":"npm:x@^1.1","name":"x","to":"1.2.0"}}"#
    );

    let resolved = crm(r#", "dependencies": {"x1": "npm:x@^1", "x2": "npm:x@^2"}"#).ok(index());
    assert_eq!(versions_of(&resolved, "x"), vec!["1.2.0", "2.0.0"]);
    assert_eq!(
        row(&resolved, "@acme/crm", "1.0.0").dependencies,
        r#"{"x1":{"range":"npm:x@^1","name":"x","to":"1.2.0"},"x2":{"range":"npm:x@^2","name":"x","to":"2.0.0"}}"#
    );
}

#[test]
fn an_alias_key_that_is_a_real_name() {
    let index = || {
        map(vec![
            packument("a", &[("1.0.0", r#", "dependencies": {"debug": "npm:@acme/debug-fork@^1"}"#)]),
            packument("b", &[("1.0.0", r#", "dependencies": {"debug": "^4"}"#)]),
            packument("@acme/debug-fork", &[("1.0.0", "")]),
            packument("debug", &[("4.3.4", "")]),
            packument("y", &[("1.0.0", "")]),
            packument("react", &[("19.1.0", "")]),
        ])
    };
    let crm = |body: &str| Case::new(vec![root("crm", "@acme/crm", "1.0.0", body)]);

    let resolved = crm(r#", "dependencies": {"a": "^1", "b": "^1"}"#).ok(index());
    assert_eq!(versions_of(&resolved, "@acme/debug-fork"), vec!["1.0.0"]);
    assert_eq!(versions_of(&resolved, "debug"), vec!["4.3.4"]);
    assert_eq!(
        row(&resolved, "a", "1.0.0").dependencies,
        r#"{"debug":{"range":"npm:@acme/debug-fork@^1","name":"@acme/debug-fork","to":"1.0.0"}}"#
    );
    assert_eq!(row(&resolved, "b", "1.0.0").dependencies, r#"{"debug":{"range":"^4","to":"4.3.4"}}"#);

    let resolved = crm(r#", "dependencies": {"a": "^1"}"#).ok(index());
    assert!(versions_of(&resolved, "debug").is_empty());

    let refusal = crm(r#", "dependencies": {"../x": "npm:y@1"}"#).refused(index());
    assert_eq!(refusal.code, "npm_name");
    assert!(detail_has(&refusal, "@acme/crm@1.0.0 → ../x@npm:y@1: "), "{refusal:?}");

    let mut case = crm(r#", "dependencies": {"r": "npm:react@^19"}"#);
    case.pins = vec![pin("react", "19.1.0")];
    let resolved = case.ok(index());
    assert_eq!(row(&resolved, "@acme/crm", "1.0.0").dependencies, r#"{"r":{"range":"npm:react@^19","name":"react","to":"app"}}"#);
    assert!(versions_of(&resolved, "react").is_empty());

    let mut case = crm(r#", "dependencies": {"cal": "npm:@acme/ferrobase-calendar@^1"}"#);
    case.packages.insert(name("@acme/ferrobase-calendar"));
    let refusal = case.refused(index());
    assert_eq!(refusal.code, "npm_dependency_is_package");
}

#[test]
fn two_names_of_one_directory_are_refused() {
    // Two dependants, so the two names are two rows (two keys of one row are refused by the entry rule).
    let index = |range: &str| {
        map(vec![
            packument("a", &[("1.0.0", r#", "dependencies": {"JSONStream": "^1"}"#)]),
            packument("b", &[("1.0.0", &format!(r#", "dependencies": {{"jsonstream": "{range}"}}"#))]),
            packument("JSONStream", &[("1.0.0", "")]),
            packument("jsonstream", &[("1.0.0", ""), ("2.0.0", "")]),
        ])
    };
    let case = Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"a": "^1", "b": "^1"}"#)]);
    let refusal = case.refused(index("^1"));
    assert_eq!(refusal.code, "npm_case_conflict");
    assert!(detail_has(&refusal, "JSONStream@1.0.0 and jsonstream@1.0.0"), "{refusal:?}");
    // The twin: other versions are other directories.
    let resolved = case.ok(index("^2"));
    assert_eq!(resolved.rows.len(), 5);
}

#[test]
fn an_optional_branch_that_fails_is_dropped() {
    let index = || {
        map(vec![
            packument("opt", &[("1.0.0", r#", "dependencies": {"missing": "^1", "shared": "^1"}"#)]),
            packument("missing", &[("2.0.0", "")]),
            packument("shared", &[("1.0.0", "")]),
            packument("watch", &[("1.0.0", r#", "dependencies": {"fsevents": "^2"}"#)]),
            packument("fsevents", &[("2.3.3", r#", "os": ["darwin"]"#)]),
            packument("needs-opt", &[("1.0.0", r#", "dependencies": {"opt": "^1"}"#)]),
        ])
    };
    let crm = |body: &str| Case::new(vec![root("crm", "@acme/crm", "1.0.0", body)]);

    // A required dependency of an optional dependency has no version: the optional branch is dropped.
    let resolved = crm(r#", "dependencies": {"shared": "^1"}, "optionalDependencies": {"opt": "^1"}"#).ok(index());
    assert_eq!(keys(&resolved), vec![key("@acme/crm", "1.0.0"), key("shared", "1.0.0")]);
    assert_eq!(row(&resolved, "@acme/crm", "1.0.0").dependencies, r#"{"shared":{"range":"^1","to":"1.0.0"}}"#);
    assert!(warned(&resolved, "npm_optional_skipped", "@acme/crm@1.0.0 → opt@^1"), "{:?}", resolved.warnings);
    assert!(warned(&resolved, "npm_optional_skipped", "missing@^1"), "{:?}", resolved.warnings);
    assert_eq!(resolved.warnings.len(), 1, "{:?}", resolved.warnings);

    // A platform-only package below an optional dependency (fsevents on linux): the branch is dropped.
    let resolved = crm(r#", "optionalDependencies": {"watch": "^1"}"#).ok(index());
    assert_eq!(keys(&resolved), vec![key("@acme/crm", "1.0.0")]);
    assert!(warned(&resolved, "npm_optional_skipped", "watch@^1"), "{:?}", resolved.warnings);

    // The same failures on a required path are refused.
    let refusal = crm(r#", "dependencies": {"opt": "^1"}"#).refused(index());
    assert_eq!(refusal.code, "npm_no_version");
    assert!(detail_has(&refusal, "opt@1.0.0 → missing@^1: "), "{refusal:?}");
    let refusal = crm(r#", "dependencies": {"watch": "^1"}"#).refused(index());
    assert_eq!(refusal.code, "npm_platform");
    // Optional from one dependant, required from another: refused.
    let refusal = crm(r#", "dependencies": {"needs-opt": "^1"}, "optionalDependencies": {"opt": "^1"}"#).refused(index());
    assert_eq!(refusal.code, "npm_no_version");
}

#[test]
fn a_peer_is_picked_again_with_every_range() {
    let index = |q_peer: &str| {
        map(vec![
            packument("a", &[("1.0.0", r#", "peerDependencies": {"p": "^1", "q": "^1"}"#)]),
            packument("q", &[("1.0.0", &format!(r#", "peerDependencies": {{"p": "{q_peer}"}}"#))]),
            packument("p", &[("1.0.0", ""), ("1.5.0", ""), ("1.9.0", ""), ("2.0.0", "")]),
        ])
    };
    let case = Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"a": "^1"}"#)]);

    // `q`, a peer row of the first round, asks `p@<1.9`: the first pick 1.9.0 does not fit; 1.5.0 fits both.
    let resolved = case.ok(index("<1.9"));
    assert_eq!(versions_of(&resolved, "p"), vec!["1.5.0"]);
    assert_eq!(row(&resolved, "a", "1.0.0").peers, r#"{"p":{"range":"^1","to":"1.5.0"},"q":{"range":"^1","to":"1.0.0"}}"#);
    assert_eq!(row(&resolved, "q", "1.0.0").peers, r#"{"p":{"range":"<1.9","to":"1.5.0"}}"#);

    // No common version: a conflict that names both entries.
    let refusal = case.refused(index("^2"));
    assert_eq!(refusal.code, "npm_peer_conflict");
    assert!(detail_has(&refusal, "a@1.0.0 → p@^1: "), "{refusal:?}");
    assert!(detail_has(&refusal, "q@1.0.0 → p@^2: "), "{refusal:?}");
}

#[test]
fn the_row_budget() {
    // `names` packages of six versions each, and one root that reaches each version through an alias.
    let case_of = |names: usize| {
        let mut packuments = Vec::new();
        let mut entries = Vec::new();
        for index in 1..=names {
            let texts: Vec<String> = (1..=6).map(|major| format!("{major}.0.0")).collect();
            let versions: Vec<(&str, &str)> = texts.iter().map(|version| (version.as_str(), "")).collect();
            packuments.push(packument(&format!("n{index}"), &versions));
            for major in 1..=6 {
                entries.push(format!(r#""k{index}-{major}": "npm:n{index}@{major}.0.0""#));
            }
        }
        let body = format!(r#", "dependencies": {{{}}}"#, entries.join(","));
        (Case::new(vec![root("crm", "@acme/crm", "1.0.0", &body)]), map(packuments))
    };
    let (case, index) = case_of(1_666);
    assert_eq!(case.ok(index).rows.len(), 9_997);
    let (case, index) = case_of(1_700);
    let refusal = case.refused(index);
    assert_eq!(refusal.code, "npm_too_large");
    assert!(detail_has(&refusal, "10000 rows"), "{refusal:?}");
}

#[test]
fn a_name_in_dependencies_and_peers_has_one_edge() {
    let index = || {
        map(vec![
            packument("x", &[("1.0.0", r#", "dependencies": {"react": "^18"}, "peerDependencies": {"react": "^18"}"#)]),
            packument("react", &[("18.3.1", ""), ("19.1.0", "")]),
        ])
    };
    let mut case = Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"x": "^1"}"#)]);
    let resolved = case.ok(index());
    assert_eq!(row(&resolved, "x", "1.0.0").dependencies, r#"{"react":{"range":"^18","to":"18.3.1"}}"#);
    assert_eq!(row(&resolved, "x", "1.0.0").peers, "{}");

    // With a pin outside the range: the regular entry still wins (its own copy), and no peer edge goes to the app.
    case.pins = vec![pin("react", "19.1.0")];
    let resolved = case.ok(index());
    assert_eq!(row(&resolved, "x", "1.0.0").dependencies, r#"{"react":{"range":"^18","to":"18.3.1"}}"#);
    assert_eq!(row(&resolved, "x", "1.0.0").peers, "{}");
    assert!(warned(&resolved, "npm_duplicate_of_app", "x@1.0.0 → react@^18"), "{:?}", resolved.warnings);
    assert!(!warned(&resolved, "npm_peer_range_unmet", ""), "{:?}", resolved.warnings);
}

#[test]
fn the_pass_budget() {
    // Each pass picks one more peer `p<n>` again (the second-round range `<1.9` of `q`), so `names` names take
    // `names + 1` passes.
    let case_of = |names: usize| {
        let ps: Vec<String> = (1..=names).map(|index| format!("p{index}")).collect();
        let peers = |range: &str| ps.iter().map(|p| format!(r#""{p}": "{range}""#)).collect::<Vec<_>>().join(",");
        let a_body = format!(r#", "peerDependencies": {{{}, "q": "^1"}}"#, peers("^1"));
        let q_body = format!(r#", "peerDependencies": {{{}}}"#, peers("<1.9"));
        let mut packuments = vec![packument("a", &[("1.0.0", &a_body)]), packument("q", &[("1.0.0", &q_body)])];
        packuments.extend(ps.iter().map(|p| packument(p, &[("1.5.0", ""), ("1.9.0", "")])));
        (Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"a": "^1"}"#)]), map(packuments))
    };
    let (case, index) = case_of(60);
    let resolved = case.ok(index);
    assert_eq!(versions_of(&resolved, "p60"), vec!["1.5.0"]);
    let (case, index) = case_of(65);
    let refusal = case.refused(index);
    assert_eq!(refusal.code, "npm_too_large");
    assert!(detail_has(&refusal, "64 passes"), "{refusal:?}");
}

#[test]
fn a_peer_conflict_under_an_optional_edge_drops_it() {
    let index = || {
        map(vec![
            packument("a", &[("1.0.0", r#", "peerDependencies": {"p": "^1"}"#)]),
            packument("o", &[("1.0.0", r#", "peerDependencies": {"p": "^2"}"#)]),
            packument("p", &[("1.0.0", ""), ("2.0.0", "")]),
        ])
    };
    let crm = |body: &str| Case::new(vec![root("crm", "@acme/crm", "1.0.0", body)]);
    let resolved = crm(r#", "dependencies": {"a": "^1"}, "optionalDependencies": {"o": "^1"}"#).ok(index());
    assert_eq!(keys(&resolved), vec![key("@acme/crm", "1.0.0"), key("a", "1.0.0"), key("p", "1.0.0")]);
    assert!(warned(&resolved, "npm_optional_skipped", "@acme/crm@1.0.0 → o@^1"), "{:?}", resolved.warnings);
    // The twin: both required.
    let refusal = crm(r#", "dependencies": {"a": "^1", "o": "^1"}"#).refused(index());
    assert_eq!(refusal.code, "npm_peer_conflict");
}

#[test]
fn a_peer_outside_a_regular_row_warns() {
    let index = |a_peer: &str| {
        map(vec![
            packument("a", &[("1.0.0", &format!(r#", "peerDependencies": {{"react": "{a_peer}"}}"#))]),
            packument("react", &[("18.3.1", ""), ("19.1.0", "")]),
        ])
    };
    let case = Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"react": "^19", "a": "^1"}"#)]);
    let resolved = case.ok(index("^18"));
    assert_eq!(versions_of(&resolved, "react"), vec!["18.3.1", "19.1.0"]);
    assert!(warned(&resolved, "npm_peer_unmet", "a@1.0.0 → react@^18"), "{:?}", resolved.warnings);
    // The twin: the regular row fits the peer.
    let resolved = case.ok(index("^19"));
    assert_eq!(versions_of(&resolved, "react"), vec!["19.1.0"]);
    assert!(resolved.warnings.is_empty(), "{:?}", resolved.warnings);
}

#[test]
fn a_new_peer_row_takes_latest_first() {
    let index = map(vec![
        packument("a", &[("1.0.0", r#", "peerDependencies": {"zustand": "^4"}"#)]),
        packument_with_latest("zustand", "4.4.0", &[("4.4.0", ""), ("4.5.2", "")]),
    ]);
    let resolved = Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"a": "^1"}"#)]).ok(index);
    assert_eq!(versions_of(&resolved, "zustand"), vec!["4.4.0"]);
}

#[test]
fn two_keys_of_one_row_that_differ_in_case_are_refused() {
    let index = || map(vec![packument("x", &[("1.0.0", "")])]);
    let crm = |body: &str| Case::new(vec![root("crm", "@acme/crm", "1.0.0", body)]);
    let refusal = crm(r#", "dependencies": {"Foo": "npm:x@^1", "foo": "npm:x@^1"}"#).refused(index());
    assert_eq!(refusal.code, "npm_case_conflict");
    assert!(detail_has(&refusal, "Foo"), "{refusal:?}");
    assert!(detail_has(&refusal, "foo"), "{refusal:?}");
    let resolved = crm(r#", "dependencies": {"Foo": "npm:x@^1", "bar": "npm:x@^1"}"#).ok(index());
    assert_eq!(versions_of(&resolved, "x"), vec!["1.0.0"]);
}

/// The case rule of the layout, the one rule that the module tree also calls (`npm_modules.rs`
/// `the_case_rule_is_the_layout_of_the_tree`): siblings of one directory conflict, other directories do not.
#[test]
fn the_case_rule_is_the_layout_of_the_tree() {
    let crm = |body: &str| Case::new(vec![root("crm", "@acme/crm", "1.0.0", body)]);
    let pair = || {
        map(vec![
            packument("a", &[("1.0.0", r#", "dependencies": {"JSONStream": "^1"}"#)]),
            packument("b", &[("1.0.0", r#", "dependencies": {"jsonstream": "^2"}"#)]),
            packument("JSONStream", &[("1.0.0", "")]),
            packument("jsonstream", &[("2.0.0", "")]),
        ])
    };
    // The pair as siblings of one entry: refused.
    let refusal = crm(r#", "dependencies": {"JSONStream": "^1", "jsonstream": "^2"}"#).refused(pair());
    assert_eq!(refusal.code, "npm_case_conflict");
    assert!(detail_has(&refusal, "JSONStream") && detail_has(&refusal, "jsonstream"), "{refusal:?}");
    // The pair in two directories (two rows at two versions, two dependants): accepted.
    let resolved = crm(r#", "dependencies": {"a": "^1", "b": "^1"}"#).ok(pair());
    assert_eq!(versions_of(&resolved, "JSONStream"), vec!["1.0.0"]);
    assert_eq!(versions_of(&resolved, "jsonstream"), vec!["2.0.0"]);

    let foo = |body: &str| map(vec![packument("foo", &[("1.0.0", ""), ("2.0.0", body)])]);
    // A dependency key `Foo` in the package `foo`.
    let refusal = crm(r#", "dependencies": {"foo": "^2"}"#).refused(foo(r#", "dependencies": {"Foo": "npm:foo@^1"}"#));
    assert_eq!(refusal.code, "npm_case_conflict");
    assert!(detail_has(&refusal, "foo@2.0.0/node_modules/Foo"), "{refusal:?}");
    // A package that depends on another version of itself.
    let refusal = crm(r#", "dependencies": {"foo": "^2"}"#).refused(foo(r#", "dependencies": {"foo": "^1"}"#));
    assert_eq!(refusal.code, "npm_case_conflict");
    assert!(detail_has(&refusal, "foo@2.0.0/node_modules/foo"), "{refusal:?}");
    // The twin: another key passes.
    let resolved = crm(r#", "dependencies": {"foo": "^2"}"#).ok(foo(r#", "dependencies": {"bar": "npm:foo@^1"}"#));
    assert_eq!(versions_of(&resolved, "foo"), vec!["1.0.0", "2.0.0"]);
}

#[test]
fn a_tag_peer_with_a_pin_checks_the_tag() {
    let index = |tag: &str| {
        map(vec![
            packument("use-z", &[("1.0.0", &format!(r#", "peerDependencies": {{"react": "{tag}"}}"#))]),
            packument_with_tags("react", &[("latest", "19.1.0"), ("next", "19.2.0-rc.1")], &[("19.1.0", ""), ("19.2.0-rc.1", "")]),
        ])
    };
    let mut case = Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"use-z": "^1"}"#)]);
    case.pins = vec![pin("react", "19.1.0")];
    let resolved = case.ok(index("next"));
    assert_eq!(row(&resolved, "use-z", "1.0.0").peers, r#"{"react":{"range":"next","to":"app"}}"#);
    assert!(warned(&resolved, "npm_peer_range_unmet", "use-z@1.0.0 → react@next"), "{:?}", resolved.warnings);
    let resolved = case.ok(index("latest"));
    assert!(resolved.warnings.is_empty(), "{:?}", resolved.warnings);
}

#[test]
fn a_reused_row_is_checked_against_the_platform() {
    let index = || {
        map(vec![
            packument("esb", &[("1.0.0", r#", "optionalDependencies": {"@esb/darwin": "1.0.0", "@esb/linux": "1.0.0"}"#)]),
            packument("@esb/darwin", &[("1.0.0", r#", "os": ["darwin"]"#)]),
            packument("@esb/linux", &[("1.0.0", r#", "os": ["linux"]"#)]),
        ])
    };
    // The lock of a darwin server: the stored `os` of `@esb/darwin` excludes linux.
    let locked_esb = lock_row(None, "esb", "1.0.0", r#"{"@esb/darwin":{"range":"1.0.0","to":"1.0.0"}}"#, "{}");
    let mut locked_darwin = lock_row(None, "@esb/darwin", "1.0.0", "{}", "{}");
    locked_darwin.optional = true;
    locked_darwin.os = vec!["darwin".to_owned()];
    let mut case = Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"esb": "^1"}"#)]);
    case.locked = vec![locked_esb.clone(), locked_darwin.clone()];

    // On linux the row is resolved again, at its locked version.
    let resolved = case.ok(index());
    assert_eq!(keys(&resolved), vec![key("@acme/crm", "1.0.0"), key("@esb/linux", "1.0.0"), key("esb", "1.0.0")]);
    assert_eq!(row(&resolved, "esb", "1.0.0").dependencies, r#"{"@esb/linux":{"range":"1.0.0","to":"1.0.0"}}"#);
    assert_eq!(row(&resolved, "@esb/linux", "1.0.0").os, vec!["linux".to_owned()], "a new row stores its platform lists");

    // The lock decides, not the packument: with no stored `os`, the row is reused on linux too.
    let mut no_lists = Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"esb": "^1"}"#)]);
    no_lists.locked = vec![locked_esb.clone(), lock_row(None, "@esb/darwin", "1.0.0", "{}", "{}")];
    assert_eq!(row(&no_lists.ok(index()), "esb", "1.0.0"), &locked_esb);

    // On darwin the locked rows are reused unchanged, with no fetch.
    case.platform = Platform { os: "darwin".to_owned(), cpu: "arm64".to_owned(), libc: None };
    let mut recording = Recording::new(index().into_values().collect());
    let resolved = case.run(&mut recording).expect("resolved");
    assert_eq!(row(&resolved, "esb", "1.0.0"), &locked_esb);
    assert!(versions_of(&resolved, "@esb/linux").is_empty());
    assert!(recording.fetched.is_empty(), "{:?}", recording.fetched);
}

#[test]
fn the_warnings_of_a_version() {
    let index = || {
        map(vec![
            packument("old", &[("1.0.0", r#", "deprecated": "use new""#)]),
            packument("gyp", &[("1.0.0", r#", "hasInstallScript": true"#)]),
            packument("musl-only", &[("1.0.0", r#", "libc": ["musl"]"#)]),
        ])
    };
    let crm = |body: &str| Case::new(vec![root("crm", "@acme/crm", "1.0.0", body)]);
    let resolved = crm(r#", "dependencies": {"old": "^1", "gyp": "^1"}"#).ok(index());
    assert!(warned(&resolved, "npm_deprecated", "old@1.0.0"), "{:?}", resolved.warnings);
    assert!(warned(&resolved, "npm_install_script_skipped", "gyp@1.0.0"), "{:?}", resolved.warnings);
    assert_eq!(resolved.warnings.len(), 2, "{:?}", resolved.warnings);

    let mut case = crm(r#", "dependencies": {"musl-only": "^1"}"#);
    assert_eq!(case.refused(index()).code, "npm_platform");
    case.platform = Platform { os: "linux".to_owned(), cpu: "x64".to_owned(), libc: Some("musl".to_owned()) };
    assert_eq!(versions_of(&case.ok(index()), "musl-only"), vec!["1.0.0"]);
}

#[test]
fn aliases_in_a_reused_row_and_in_a_peer() {
    let cliui = r#", "dependencies": {"string-width": "^5.1.2", "string-width-cjs": "npm:string-width@^4.2.0"}"#;
    let index = || {
        map(vec![
            packument("@isaacs/cliui", &[("8.0.2", cliui)]),
            packument("string-width", &[("4.2.3", ""), ("5.1.2", "")]),
            packument("a", &[("1.0.0", r#", "peerDependencies": {"r": "npm:react@^19"}"#)]),
            packument("react", &[("19.1.0", "")]),
        ])
    };
    let locked_cliui = lock_row(
        None,
        "@isaacs/cliui",
        "8.0.2",
        r#"{"string-width":{"range":"^5.1.2","to":"5.1.2"},"string-width-cjs":{"range":"npm:string-width@^4.2.0","name":"string-width","to":"4.2.3"}}"#,
        "{}",
    );
    let mut case = Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"@isaacs/cliui": "^8"}"#)]);
    case.locked = vec![
        locked_cliui.clone(),
        lock_row(None, "string-width", "4.2.3", "{}", "{}"),
        lock_row(None, "string-width", "5.1.2", "{}", "{}"),
    ];
    let resolved = case.ok(index());
    assert_eq!(row(&resolved, "@isaacs/cliui", "8.0.2"), &locked_cliui);
    assert_eq!(versions_of(&resolved, "string-width"), vec!["4.2.3", "5.1.2"]);

    let mut case = Case::new(vec![root("crm", "@acme/crm", "1.0.0", r#", "dependencies": {"a": "^1"}"#)]);
    let resolved = case.ok(index());
    assert_eq!(row(&resolved, "a", "1.0.0").peers, r#"{"r":{"range":"npm:react@^19","name":"react","to":"19.1.0"}}"#);
    case.pins = vec![pin("react", "19.1.0")];
    let resolved = case.ok(index());
    assert_eq!(row(&resolved, "a", "1.0.0").peers, r#"{"r":{"range":"npm:react@^19","name":"react","to":"app"}}"#);
    assert!(versions_of(&resolved, "react").is_empty());
}

const GIT_LIB: &str = "github.com/acme/lib#0123456789abcdef0123456789abcdef01234567";

/// The kept package `crm` with a git edge to `lib 1.0.0`, and the git row of `lib`.
fn git_lock() -> (LockRow, LockRow) {
    let edges = format!(r#"{{"lib":{{"range":"github:acme/lib","to":"1.0.0","git":"{GIT_LIB}"}}}}"#);
    let crm = lock_row(Some("crm"), "@acme/crm", "1.0.0", &edges, "{}");
    let mut lib = lock_row(None, "lib", "1.0.0", r#"{"tiny":{"range":"^1","to":"1.0.0"}}"#, "{}");
    lib.git = Some(GitIdentity::parse(GIT_LIB).expect("identity"));
    lib.resolved = format!("git+https://{GIT_LIB}");
    (crm, lib)
}

/// The `(name, version, from git)` of each row.
fn git_keys(resolved: &Resolved) -> BTreeSet<(String, String, bool)> {
    resolved.rows.iter().map(|row| (row.name.clone(), row.version.clone(), row.git.is_some())).collect()
}

/// A range edge is answered by the registry, never by a locked git row of the same name and version.
#[test]
fn a_range_edge_never_takes_a_locked_git_row() {
    let (crm, lib) = git_lock();
    let tiny = lock_row(None, "tiny", "1.0.0", "{}", "{}");
    let mut case = Case::new(vec![root("cal", "@acme/cal", "1.0.0", r#", "dependencies": {"lib": "^1"}"#)]);
    case.locked = vec![crm, lib, tiny];
    case.kept = vec![PackageName::parse("crm").expect("package")];
    case.packages.insert(name("@acme/crm"));
    let resolved = case.ok(map(vec![packument("lib", &[("1.0.0", "")])]));
    let expected = BTreeSet::from([
        ("@acme/cal".to_owned(), "1.0.0".to_owned(), false),
        ("@acme/crm".to_owned(), "1.0.0".to_owned(), false),
        ("lib".to_owned(), "1.0.0".to_owned(), false),
        ("lib".to_owned(), "1.0.0".to_owned(), true),
        ("tiny".to_owned(), "1.0.0".to_owned(), false),
    ]);
    assert_eq!(git_keys(&resolved), expected);
    let cal = row(&resolved, "@acme/cal", "1.0.0");
    assert_eq!(cal.dependencies, r#"{"lib":{"range":"^1","to":"1.0.0"}}"#);
}

/// A kept package keeps its locked git row, and each row below it, unchanged; the registry row of the same name and
/// version, which nothing reaches, leaves the set.
#[test]
fn a_kept_package_keeps_its_git_row() {
    let (crm, lib) = git_lock();
    let tiny = lock_row(None, "tiny", "1.0.0", "{}", "{}");
    let registry_lib = lock_row(None, "lib", "1.0.0", "{}", "{}");
    let mut case = Case::new(Vec::new());
    case.locked = vec![lib.clone(), registry_lib, crm.clone(), tiny.clone()];
    case.kept = vec![PackageName::parse("crm").expect("package")];
    case.packages.insert(name("@acme/crm"));
    let resolved = case.ok(Map::new());
    let rows: BTreeSet<String> = resolved.rows.iter().map(|row| format!("{row:?}")).collect();
    assert_eq!(rows, [crm, lib.clone(), tiny].iter().map(|row| format!("{row:?}")).collect());
    let git = resolved.rows.iter().find(|row| row.name == "lib").expect("the lib row");
    assert_eq!(git, &lib);
}

/// A kept package whose git edge names another version than the row of its identity is not whole: the edge names no
/// row (`npm_lock_edge` of section 13), so the lock is not reused.
#[test]
fn a_git_edge_must_name_the_version_of_its_row() {
    let (crm, mut lib) = git_lock();
    lib.version = "2.0.0".to_owned();
    let mut case = Case::new(Vec::new());
    case.locked = vec![crm, lib, lock_row(None, "tiny", "1.0.0", "{}", "{}")];
    case.kept = vec![PackageName::parse("crm").expect("package")];
    case.packages.insert(name("@acme/crm"));
    let refusal = case.refused(Map::new());
    assert_eq!(refusal.code, "npm_metadata");
    assert!(detail_has(&refusal, "not whole"), "{refusal:?}");
}

/// Two rows of one name and one git identity (a hand edit) are not sound: neither is kept, so the edge that names one
/// of them is not whole.
#[test]
fn two_rows_of_one_git_identity_are_not_sound() {
    let (crm, lib) = git_lock();
    let mut other = lib.clone();
    other.version = "2.0.0".to_owned();
    let mut case = Case::new(Vec::new());
    case.locked = vec![crm, other, lib, lock_row(None, "tiny", "1.0.0", "{}", "{}")];
    case.kept = vec![PackageName::parse("crm").expect("package")];
    case.packages.insert(name("@acme/crm"));
    let refusal = case.refused(Map::new());
    assert_eq!(refusal.code, "npm_metadata");
    assert!(detail_has(&refusal, "not whole"), "{refusal:?}");
}
