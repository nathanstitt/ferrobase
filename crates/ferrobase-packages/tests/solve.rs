//! The solver of package versions (plan 4g, Task 8): Q1 and SV1-SV10.

use std::collections::{BTreeMap, BTreeSet};

use ferrobase_data::PackageName;
use ferrobase_packages::manifest::{Capabilities, ClientParts, CompiledManifest, MANIFEST_FORMAT, ManifestCsp, PackageKind};
use ferrobase_packages::npm::git::GitSpec;
use ferrobase_packages::npm::{NpmName, NpmRange, NpmVersion, Request};
use ferrobase_packages::solve::{
    Asked, AvailableRust, Budget, Chosen, ChosenReason, Fixed, NpmCandidate, Solution, SolveError, SolveIndex, SolveInput, solve,
    solve_with_budget,
};
use ferrobase_packages::version::PackageVersion;
use pubgrub::{
    DefaultStringReporter, Derived, External, Map, OfflineDependencyProvider, PubGrubError, Ranges, ReportFormatter, Reporter, Term,
    resolve,
};

const BINARY: &str = "0.0.1";

fn name(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

fn npm(text: &str) -> NpmName {
    NpmName::parse(text).unwrap()
}

fn version(text: &str) -> PackageVersion {
    PackageVersion::parse(text).unwrap()
}

fn range(text: &str) -> Request {
    Request::Range(NpmRange::parse(text).unwrap())
}

/// A manifest built in the test. `peers` are the `peerVersions`, `optional` the optional peers, `sources` the
/// `peerSources`.
#[derive(Clone, Default)]
struct Spec<'a> {
    peers: &'a [(&'a str, &'a str)],
    optional: &'a [&'a str],
    sources: &'a [(&'a str, &'a str)],
    rust: bool,
}

fn manifest(package: &str, at: &str, spec: &Spec<'_>) -> CompiledManifest {
    let pairs = |items: &[(&str, &str)]| -> BTreeMap<String, String> {
        items.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()
    };
    CompiledManifest {
        format_version: MANIFEST_FORMAT,
        kind: if spec.rust { PackageKind::Rust } else { PackageKind::Js },
        name: package.to_owned(),
        version: at.to_owned(),
        description: format!("The package {package}."),
        peer_versions: pairs(spec.peers),
        optional_peers: spec.optional.iter().map(|peer| (*peer).to_owned()).collect(),
        peer_sources: pairs(spec.sources),
        schema: None,
        migrations: None,
        server: None,
        seed: None,
        config: BTreeMap::new(),
        secrets: BTreeMap::new(),
        capabilities: Capabilities::default(),
        csp: ManifestCsp::default(),
        client: ClientParts::default(),
        native_modules: Vec::new(),
        route_memory_mb: None,
    }
}

/// The fixture index: the versions of each npm name, highest first, with their manifests.
#[derive(Default)]
struct Index {
    packages: BTreeMap<String, Vec<(PackageVersion, bool, CompiledManifest)>>,
    loads: usize,
    /// When true, `candidates` lists the versions from the lowest, not in the order of ruling 10.
    ascending: bool,
    /// The versions that `candidates` leaves out (a pre-release that a dist-tag names).
    hidden: Vec<String>,
    /// The version that `candidates` marks as the `latest` tag, by npm name.
    latest: BTreeMap<String, String>,
    /// The dist-tags that `pick` reads: tag to version. A tag that is not here picks the first version.
    tags: BTreeMap<String, String>,
    /// The git sources: spec text to the npm name of the tree, whose version is in `packages`.
    git: BTreeMap<String, String>,
    /// Each `git_source` call: the spec text and the trust.
    git_asked: Vec<(String, bool)>,
}

impl Index {
    fn add(&mut self, npm_name: &str, at: &str, manifest: CompiledManifest) -> &mut Index {
        let versions = self.packages.entry(npm_name.to_owned()).or_default();
        versions.push((version(at), false, manifest));
        versions.sort_by(|left, right| right.0.cmp(&left.0));
        self
    }

    /// Adds the versions `versions` of `package` (npm name `npm_name`), each with the same `spec`.
    fn add_all(&mut self, npm_name: &str, package: &str, versions: &[&str], spec: &Spec<'_>) -> &mut Index {
        for at in versions {
            self.add(npm_name, at, manifest(package, at, spec));
        }
        self
    }
}

impl SolveIndex for Index {
    fn git_source(&mut self, spec: &GitSpec, trusted: bool) -> Result<NpmName, SolveError> {
        self.git_asked.push((spec.text().to_owned(), trusted));
        let found = self.git.get(spec.text()).ok_or_else(|| SolveError { code: "git_not_found", text: spec.text().to_owned() })?;
        Ok(npm(found))
    }

    fn candidates(&mut self, npm_name: &NpmName) -> Result<Vec<NpmCandidate>, SolveError> {
        let versions = self.packages.get(npm_name.as_str()).map_or_default(Vec::as_slice);
        let latest = self.latest.get(npm_name.as_str());
        let mut listed: Vec<NpmCandidate> = versions
            .iter()
            .filter(|(at, _, _)| !self.hidden.iter().any(|hidden| hidden == at.as_str()))
            .map(|(at, deprecated, _)| NpmCandidate {
                version: at.clone(),
                deprecated: *deprecated,
                latest: latest.is_some_and(|latest| latest == at.as_str()),
            })
            .collect();
        if self.ascending {
            listed.reverse();
        }
        Ok(listed)
    }

    fn pick(&mut self, npm_name: &NpmName, request: &Request) -> Result<Option<PackageVersion>, SolveError> {
        let versions = self.packages.get(npm_name.as_str()).map_or_default(Vec::as_slice);
        let picked = versions.iter().find(|(at, _, _)| match request {
            Request::Tag(tag) => self.tags.get(tag).is_none_or(|tagged| tagged == at.as_str()),
            Request::Range(range) => range.satisfies(&NpmVersion::parse(at.as_str()).unwrap()),
        });
        Ok(picked.map(|(at, _, _)| at.clone()))
    }

    fn manifest(&mut self, npm_name: &NpmName, at: &PackageVersion) -> Result<CompiledManifest, SolveError> {
        self.loads += 1;
        let versions = self.packages.get(npm_name.as_str()).map_or_default(Vec::as_slice);
        versions
            .iter()
            .find(|(candidate, _, _)| candidate == at)
            .map(|(_, _, manifest)| manifest.clone())
            .ok_or_else(|| SolveError { code: "npm_not_found", text: format!("{} {at}", npm_name.as_str()) })
    }
}

fn asked(npm_name: &str, request: &str) -> Asked {
    Asked { npm: npm(npm_name), request: range(request), package: None }
}

fn fixed(package: &str, at: &str, spec: &Spec<'_>) -> Fixed {
    Fixed { manifest: manifest(package, at, spec) }
}

/// Runs a solve with the default budgets.
fn run(
    index: &mut Index,
    fixed: &[Fixed],
    rust: &[AvailableRust],
    asked: &[Asked],
    removed: &[PackageName],
) -> Result<Solution, SolveError> {
    let binary = version(BINARY);
    let input = SolveInput { binary: &binary, fixed, available_rust: rust, asked, removed, git_trusted: &BTreeSet::new() };
    solve(&input, index)
}

/// The chosen packages as `(package, npm name, version, reason)`.
fn chosen(solution: &Solution) -> Vec<(String, String, String, ChosenReason)> {
    solution
        .chosen
        .iter()
        .map(|Chosen { package, npm, version, reason, .. }| {
            (package.as_str().to_owned(), npm.as_str().to_owned(), version.as_str().to_owned(), reason.clone())
        })
        .collect()
}

fn peer_of(dependant: &str) -> ChosenReason {
    ChosenReason::PeerOf(dependant.to_owned())
}

const CRM: [&str; 4] = ["1.0.0", "1.1.0", "1.2.0", "1.3.0"];
const CALENDAR: [&str; 3] = ["1.9.0", "2.0.0", "2.1.0"];

/// The formatter of Q1: a fixed text for each edge, the default words for the rest.
struct EdgeText;

impl ReportFormatter<&'static str, Ranges<u32>, String> for EdgeText {
    type Output = String;

    fn format_external(&self, external: &External<&'static str, Ranges<u32>, String>) -> String {
        match external {
            External::FromDependencyOf(..) => "AN EDGE".to_owned(),
            other => other.to_string(),
        }
    }

    fn format_terms(&self, terms: &Map<&'static str, Term<Ranges<u32>>>) -> String {
        format!("{} terms", terms.len())
    }

    fn explain_both_external(
        &self,
        first: &External<&'static str, Ranges<u32>, String>,
        second: &External<&'static str, Ranges<u32>, String>,
        terms: &Map<&'static str, Term<Ranges<u32>>>,
    ) -> String {
        format!("{} + {} => {}", self.format_external(first), self.format_external(second), self.format_terms(terms))
    }

    fn explain_both_ref(
        &self,
        first: usize,
        _: &Derived<&'static str, Ranges<u32>, String>,
        second: usize,
        _: &Derived<&'static str, Ranges<u32>, String>,
        terms: &Map<&'static str, Term<Ranges<u32>>>,
    ) -> String {
        format!("({first}) + ({second}) => {}", self.format_terms(terms))
    }

    fn explain_ref_and_external(
        &self,
        reference: usize,
        _: &Derived<&'static str, Ranges<u32>, String>,
        external: &External<&'static str, Ranges<u32>, String>,
        terms: &Map<&'static str, Term<Ranges<u32>>>,
    ) -> String {
        format!("({reference}) + {} => {}", self.format_external(external), self.format_terms(terms))
    }

    fn and_explain_external(
        &self,
        external: &External<&'static str, Ranges<u32>, String>,
        terms: &Map<&'static str, Term<Ranges<u32>>>,
    ) -> String {
        format!("and {} => {}", self.format_external(external), self.format_terms(terms))
    }

    fn and_explain_ref(
        &self,
        reference: usize,
        _: &Derived<&'static str, Ranges<u32>, String>,
        terms: &Map<&'static str, Term<Ranges<u32>>>,
    ) -> String {
        format!("and ({reference}) => {}", self.format_terms(terms))
    }

    fn and_explain_prior_and_external(
        &self,
        prior: &External<&'static str, Ranges<u32>, String>,
        external: &External<&'static str, Ranges<u32>, String>,
        terms: &Map<&'static str, Term<Ranges<u32>>>,
    ) -> String {
        format!("and {} + {} => {}", self.format_external(prior), self.format_external(external), self.format_terms(terms))
    }
}

/// B1: pubgrub 0.4.0 gives `NoSolution` for a conflict, and `report_with_formatter` writes each edge with the text of the
/// formatter.
#[test]
fn pubgrub_explains_a_conflict() {
    let mut provider = OfflineDependencyProvider::<&'static str, Ranges<u32>>::new();
    provider.add_dependencies("root", 1u32, [("a", Ranges::singleton(1u32)), ("b", Ranges::singleton(1u32))]);
    provider.add_dependencies("a", 1u32, [("b", Ranges::singleton(2u32))]);
    provider.add_dependencies("b", 1u32, []);
    provider.add_dependencies("b", 2u32, []);
    let Err(PubGrubError::NoSolution(mut tree)) = resolve(&provider, "root", 1u32) else {
        panic!("the conflict was solved");
    };
    tree.collapse_no_versions();
    let report = DefaultStringReporter::report_with_formatter(&tree, &EdgeText);
    assert!(report.contains("AN EDGE"), "{report}");
    assert!(!report.contains("depends on"), "{report}");
}

/// SV1: an asked package and its missing peer from `peerSources`.
#[test]
fn an_asked_package_and_its_missing_peer() {
    let crm = Spec { peers: &[("calendar", "^2")], sources: &[("calendar", "@acme/calendar")], ..Spec::default() };
    let mut index = Index::default();
    index.add_all("@acme/crm", "crm", &CRM, &crm).add_all("@acme/calendar", "calendar", &CALENDAR, &Spec::default());
    let solution = run(&mut index, &[], &[], &[asked("@acme/crm", "^1")], &[]).unwrap();
    assert_eq!(
        chosen(&solution),
        [
            ("calendar".to_owned(), "@acme/calendar".to_owned(), "2.1.0".to_owned(), peer_of("crm")),
            ("crm".to_owned(), "@acme/crm".to_owned(), "1.3.0".to_owned(), ChosenReason::Asked),
        ]
    );
    assert_eq!(solution.chosen[1].manifest.name, "crm");
    assert!(solution.rust.is_empty());
}

/// SV2: a fixed package keeps its version, so the solve takes an older version of the asked package.
#[test]
fn fixed_packages_keep_their_version() {
    let mut index = Index::default();
    let sources = [("calendar", "@acme/calendar")];
    index
        .add("@acme/crm", "1.3.0", manifest("crm", "1.3.0", &Spec { peers: &[("calendar", "^2.1")], sources: &sources, ..Spec::default() }))
        .add("@acme/crm", "1.2.0", manifest("crm", "1.2.0", &Spec { peers: &[("calendar", "^2")], sources: &sources, ..Spec::default() }))
        .add_all("@acme/calendar", "calendar", &CALENDAR, &Spec::default());
    let installed = [fixed("calendar", "2.0.0", &Spec::default())];
    let solution = run(&mut index, &installed, &[], &[asked("@acme/crm", "^1")], &[]).unwrap();
    assert_eq!(chosen(&solution), [("crm".to_owned(), "@acme/crm".to_owned(), "1.2.0".to_owned(), ChosenReason::Asked)]);

    // The twin: with no installed calendar, the newest crm and calendar are chosen.
    let solution = run(&mut index, &[], &[], &[asked("@acme/crm", "^1")], &[]).unwrap();
    assert_eq!(
        chosen(&solution),
        [
            ("calendar".to_owned(), "@acme/calendar".to_owned(), "2.1.0".to_owned(), peer_of("crm")),
            ("crm".to_owned(), "@acme/crm".to_owned(), "1.3.0".to_owned(), ChosenReason::Asked),
        ]
    );
}

/// SV3: an install that needs a newer version of an installed package that the command does not name (Review Focus 3).
#[test]
fn no_solution_names_both_sides() {
    let crm = Spec { peers: &[("calendar", "^3")], sources: &[("calendar", "@acme/calendar")], ..Spec::default() };
    let mut index = Index::default();
    index.add_all("@acme/crm", "crm", &CRM, &crm).add_all("@acme/calendar", "calendar", &["2.0.0", "3.0.0"], &Spec::default());
    let installed = [fixed("calendar", "2.0.0", &Spec::default())];
    let error = run(&mut index, &installed, &[], &[asked("@acme/crm", "^1")], &[]).unwrap_err();
    assert_eq!(error.code, "no_solution", "{error}");
    for part in ["crm", "calendar", "^3", "=2.0.0"] {
        assert!(error.text.contains(part), "{part} is not in: {}", error.text);
    }

    // The twin: the command also asks the newer calendar.
    let solution = run(&mut index, &[], &[], &[asked("@acme/crm", "^1"), asked("@acme/calendar", "^3")], &[]).unwrap();
    assert_eq!(
        chosen(&solution),
        [
            ("calendar".to_owned(), "@acme/calendar".to_owned(), "3.0.0".to_owned(), ChosenReason::Asked),
            ("crm".to_owned(), "@acme/crm".to_owned(), "1.3.0".to_owned(), ChosenReason::Asked),
        ]
    );
}

/// SV4: the range of the peer `ferrobase` counts.
#[test]
fn the_binary_range_counts() {
    let mut index = Index::default();
    index.add("@acme/crm", "1.3.0", manifest("crm", "1.3.0", &Spec { peers: &[("ferrobase", ">=0.1")], ..Spec::default() })).add(
        "@acme/crm",
        "1.2.0",
        manifest("crm", "1.2.0", &Spec { peers: &[("ferrobase", "*")], ..Spec::default() }),
    );
    let solution = run(&mut index, &[], &[], &[asked("@acme/crm", "^1")], &[]).unwrap();
    assert_eq!(chosen(&solution), [("crm".to_owned(), "@acme/crm".to_owned(), "1.2.0".to_owned(), ChosenReason::Asked)]);
}

/// SV5: an optional peer applies only when the peer is present.
#[test]
fn an_optional_peer_applies_when_present() {
    let mut index = Index::default();
    index.add_all("@acme/calendar", "calendar", &CALENDAR, &Spec::default());
    let opt = [fixed("opt", "1.0.0", &Spec { peers: &[("calendar", "^1")], optional: &["calendar"], ..Spec::default() })];
    let solution = run(&mut index, &opt, &[], &[asked("@acme/calendar", "*")], &[]).unwrap();
    assert_eq!(chosen(&solution), [("calendar".to_owned(), "@acme/calendar".to_owned(), "1.9.0".to_owned(), ChosenReason::Asked)]);
    let solution = run(&mut index, &[], &[], &[asked("@acme/calendar", "*")], &[]).unwrap();
    assert_eq!(chosen(&solution), [("calendar".to_owned(), "@acme/calendar".to_owned(), "2.1.0".to_owned(), ChosenReason::Asked)]);

    // An optional peer that no package gives is not installed.
    let crm = Spec { peers: &[("calendar", "^2")], optional: &["calendar"], sources: &[("calendar", "@acme/calendar")], ..Spec::default() };
    index.add_all("@acme/crm", "crm", &CRM, &crm);
    let solution = run(&mut index, &[], &[], &[asked("@acme/crm", "^1")], &[]).unwrap();
    assert_eq!(chosen(&solution), [("crm".to_owned(), "@acme/crm".to_owned(), "1.3.0".to_owned(), ChosenReason::Asked)]);

    // A second round: `todo` has the optional peer `calendar ~2.0.0`, which applies after the first round chose
    // calendar as the peer of crm.
    let mut index = Index::default();
    let crm = Spec { peers: &[("calendar", "^2")], sources: &[("calendar", "@acme/calendar")], ..Spec::default() };
    let todo = Spec { peers: &[("calendar", "~2.0.0")], optional: &["calendar"], ..Spec::default() };
    index.add_all("@acme/crm", "crm", &CRM, &crm).add_all("@acme/todo", "todo", &["1.0.0"], &todo).add_all(
        "@acme/calendar",
        "calendar",
        &CALENDAR,
        &Spec::default(),
    );
    let solution = run(&mut index, &[], &[], &[asked("@acme/crm", "^1"), asked("@acme/todo", "^1")], &[]).unwrap();
    assert_eq!(
        chosen(&solution),
        [
            ("calendar".to_owned(), "@acme/calendar".to_owned(), "2.0.0".to_owned(), peer_of("crm")),
            ("crm".to_owned(), "@acme/crm".to_owned(), "1.3.0".to_owned(), ChosenReason::Asked),
            ("todo".to_owned(), "@acme/todo".to_owned(), "1.0.0".to_owned(), ChosenReason::Asked),
        ]
    );
}

/// Fix round 1: a version whose peer has no source is unavailable, and the solve takes an older version.
#[test]
fn a_version_with_a_missing_peer_is_skipped() {
    let mut index = Index::default();
    index.add("@acme/crm", "1.3.0", manifest("crm", "1.3.0", &Spec { peers: &[("ledger", "^1")], ..Spec::default() })).add(
        "@acme/crm",
        "1.2.0",
        manifest("crm", "1.2.0", &Spec::default()),
    );
    let solution = run(&mut index, &[], &[], &[asked("@acme/crm", "^1")], &[]).unwrap();
    assert_eq!(chosen(&solution), [("crm".to_owned(), "@acme/crm".to_owned(), "1.2.0".to_owned(), ChosenReason::Asked)]);

    // A bad range in one version's manifest also makes only that version unavailable.
    let mut index = Index::default();
    index.add("@acme/crm", "1.3.0", manifest("crm", "1.3.0", &Spec { peers: &[("ferrobase", "not a range")], ..Spec::default() })).add(
        "@acme/crm",
        "1.2.0",
        manifest("crm", "1.2.0", &Spec::default()),
    );
    let solution = run(&mut index, &[], &[], &[asked("@acme/crm", "^1")], &[]).unwrap();
    assert_eq!(chosen(&solution), [("crm".to_owned(), "@acme/crm".to_owned(), "1.2.0".to_owned(), ChosenReason::Asked)]);
}

/// SV6: a peer with no source is `peer_missing`; an available Rust peer is installed (pre-flight F22).
#[test]
fn a_peer_with_no_source_and_a_rust_peer() {
    let mut index = Index::default();
    index.add_all("@acme/crm", "crm", &CRM, &Spec { peers: &[("ledger", "^1")], ..Spec::default() });
    let error = run(&mut index, &[], &[], &[asked("@acme/crm", "^1")], &[]).unwrap_err();
    assert_eq!(error.code, "no_solution", "{error}");
    assert!(error.text.contains("peer_missing"), "{error}");
    assert!(error.text.contains("ledger"), "{error}");
    assert!(error.text.contains("add it to peerSources of crm, or name its npm package in the command"), "{error}");

    let mut index = Index::default();
    index.add_all("@acme/crm", "crm", &CRM, &Spec { peers: &[("mail", "*")], ..Spec::default() });
    let mail = Spec { rust: true, ..Spec::default() };
    let available = [AvailableRust { manifest: manifest("mail", BINARY, &mail) }];
    let solution = run(&mut index, &[], &available, &[asked("@acme/crm", "^1")], &[]).unwrap();
    assert_eq!(solution.rust, [(name("mail"), peer_of("crm"))]);
    assert_eq!(chosen(&solution), [("crm".to_owned(), "@acme/crm".to_owned(), "1.3.0".to_owned(), ChosenReason::Asked)]);

    let installed = [fixed("mail", BINARY, &mail)];
    let solution = run(&mut index, &installed, &[], &[asked("@acme/crm", "^1")], &[]).unwrap();
    assert!(solution.rust.is_empty());
    assert_eq!(chosen(&solution), [("crm".to_owned(), "@acme/crm".to_owned(), "1.3.0".to_owned(), ChosenReason::Asked)]);
}

/// SV7: two npm names for one package name, and a manifest name that differs from what the dependant expected.
#[test]
fn two_npm_names_for_one_package() {
    let mut index = Index::default();
    index
        .add_all(
            "@acme/crm",
            "crm",
            &["1.0.0"],
            &Spec { peers: &[("calendar", "^2")], sources: &[("calendar", "@acme/calendar")], ..Spec::default() },
        )
        .add_all(
            "@acme/todo",
            "todo",
            &["1.0.0"],
            &Spec { peers: &[("calendar", "^2")], sources: &[("calendar", "@other/calendar")], ..Spec::default() },
        )
        .add_all("@acme/calendar", "calendar", &["2.0.0"], &Spec::default())
        .add_all("@other/calendar", "calendar", &["2.0.0"], &Spec::default());
    let error = run(&mut index, &[], &[], &[asked("@acme/crm", "^1"), asked("@acme/todo", "^1")], &[]).unwrap_err();
    assert_eq!(error.code, "package_name_taken", "{error}");
    assert!(error.text.contains("@acme/calendar") && error.text.contains("@other/calendar"), "{error}");

    let mut index = Index::default();
    index
        .add_all(
            "@acme/crm",
            "crm",
            &["1.0.0"],
            &Spec { peers: &[("calendar", "^2")], sources: &[("calendar", "@acme/calendar")], ..Spec::default() },
        )
        .add_all("@acme/calendar", "cal", &["2.0.0"], &Spec::default());
    let error = run(&mut index, &[], &[], &[asked("@acme/crm", "^1")], &[]).unwrap_err();
    assert_eq!(error.code, "npm_name_mismatch", "{error}");
    assert!(error.text.contains("cal"), "{error}");

    let mut index = Index::default();
    index.add_all("@acme/demo", "demo", &["1.0.0"], &Spec::default()).add_all("@acme/mailx", "mail", &["1.0.0"], &Spec::default());
    let installed = [fixed("demo", "1.0.0", &Spec::default())];
    let error = run(&mut index, &installed, &[], &[asked("@acme/demo", "^1")], &[]).unwrap_err();
    assert_eq!(error.code, "package_name_taken", "{error}");
    let available = [AvailableRust { manifest: manifest("mail", BINARY, &Spec { rust: true, ..Spec::default() }) }];
    let error = run(&mut index, &[], &available, &[asked("@acme/mailx", "^1")], &[]).unwrap_err();
    assert_eq!(error.code, "package_name_reserved_by_binary", "{error}");

    // The twins: with no installed demo and no Rust mail, both installs pass.
    let solution = run(&mut index, &[], &[], &[asked("@acme/demo", "^1"), asked("@acme/mailx", "^1")], &[]).unwrap();
    assert_eq!(
        chosen(&solution),
        [
            ("demo".to_owned(), "@acme/demo".to_owned(), "1.0.0".to_owned(), ChosenReason::Asked),
            ("mail".to_owned(), "@acme/mailx".to_owned(), "1.0.0".to_owned(), ChosenReason::Asked),
        ]
    );
}

/// SV8: a removed package is not a candidate.
#[test]
fn a_removed_package_is_not_a_candidate() {
    let mut index = Index::default();
    index.add_all("@acme/todo", "todo", &["1.0.0"], &Spec::default()).add_all("@acme/calendar", "calendar", &CALENDAR, &Spec::default());
    let crm = fixed("crm", "1.0.0", &Spec { peers: &[("calendar", "^2")], sources: &[("calendar", "@acme/calendar")], ..Spec::default() });
    let error = run(&mut index, std::slice::from_ref(&crm), &[], &[asked("@acme/todo", "^1")], &[name("calendar")]).unwrap_err();
    assert_eq!(error.code, "no_solution", "{error}");
    assert!(error.text.contains("the operation uninstalls calendar"), "{error}");
    assert!(error.text.contains("crm") && error.text.contains("^2"), "{error}");

    // The twin: calendar stays installed.
    let installed = [crm, fixed("calendar", "2.0.0", &Spec::default())];
    let solution = run(&mut index, &installed, &[], &[asked("@acme/todo", "^1")], &[]).unwrap();
    assert_eq!(chosen(&solution), [("todo".to_owned(), "@acme/todo".to_owned(), "1.0.0".to_owned(), ChosenReason::Asked)]);
}

/// SV9: pre-releases follow npm (pre-flight F20).
#[test]
fn pre_releases_follow_npm() {
    let mut index = Index::default();
    index.add_all("@acme/crm", "crm", &["2.0.0-beta.1"], &Spec::default());
    let error = run(&mut index, &[], &[], &[asked("@acme/crm", "^2")], &[]).unwrap_err();
    assert_eq!(error.code, "npm_no_version", "{error}");
    let solution = run(&mut index, &[], &[], &[asked("@acme/crm", "^2.0.0-beta.0")], &[]).unwrap();
    assert_eq!(chosen(&solution), [("crm".to_owned(), "@acme/crm".to_owned(), "2.0.0-beta.1".to_owned(), ChosenReason::Asked)]);
}

/// The index of SV10: 20 packages `p00`..`p19` with the versions `1.0.0`..`1.0.19`; `p<i>@1.0.<j>` needs
/// `p<i+1> >1.0.<j>`, so only `p<i> = 1.0.<i>` solves, and the solve goes back from the highest versions first.
fn wide_index() -> Index {
    let versions: Vec<String> = (0..20).map(|patch| format!("1.0.{patch}")).collect();
    let mut index = Index::default();
    for package in 0..20 {
        let package_name = format!("p{package:02}");
        let next = format!("p{:02}", package + 1);
        let next_npm = format!("@acme/{next}");
        for at in &versions {
            let bound = format!(">{at}");
            let peers = [(next.as_str(), bound.as_str())];
            let sources = [(next.as_str(), next_npm.as_str())];
            let spec = if package < 19 { Spec { peers: &peers, sources: &sources, ..Spec::default() } } else { Spec::default() };
            index.add(&format!("@acme/{package_name}"), at, manifest(&package_name, at, &spec));
        }
    }
    index
}

/// SV10: the step budget and the manifest budget stop the solve (pre-flight F4).
#[test]
fn the_step_budget_stops_the_solve() {
    let binary = version(BINARY);
    let wanted = [asked("@acme/p00", "*")];
    let input =
        SolveInput { binary: &binary, fixed: &[], available_rust: &[], asked: &wanted, removed: &[], git_trusted: &BTreeSet::new() };

    let error = solve_with_budget(&input, &mut wide_index(), Budget { steps: 50, manifests: 64 }).unwrap_err();
    assert_eq!(error.code, "no_solution", "{error}");
    assert!(error.text.contains("the solve stopped after 50 steps"), "{error}");

    let mut index = wide_index();
    let error = solve_with_budget(&input, &mut index, Budget { steps: 100_000, manifests: 64 }).unwrap_err();
    assert_eq!(error.code, "no_solution", "{error}");
    assert!(error.text.contains("64 manifests"), "{error}");
    assert_eq!(index.loads, 64);

    // The twin: with larger budgets the same index solves.
    let mut index = wide_index();
    let solution = solve_with_budget(&input, &mut index, Budget { steps: 100_000, manifests: 10_000 }).unwrap();
    let versions: Vec<String> = solution.chosen.iter().map(|chosen| format!("{}@{}", chosen.package, chosen.version)).collect();
    let expected: Vec<String> = (0..20).map(|package| format!("p{package:02}@1.0.{package}")).collect();
    assert_eq!(versions, expected);
    assert!(index.loads > 64, "{} loads", index.loads);
}

/// Final pass (Task 8 minors): the solver puts the candidates in the order of ruling 10 itself, so an index that lists them
/// from the lowest still gives the newest peer; the `latest` version goes first, a deprecated one last.
#[test]
fn the_solver_orders_the_candidates() {
    let crm = Spec { peers: &[("calendar", "^2")], sources: &[("calendar", "@acme/calendar")], ..Spec::default() };
    let mut index = Index { ascending: true, ..Index::default() };
    index.add_all("@acme/crm", "crm", &["1.0.0"], &crm).add_all("@acme/calendar", "calendar", &CALENDAR, &Spec::default());
    let solution = run(&mut index, &[], &[], &[asked("@acme/crm", "^1")], &[]).unwrap();
    assert_eq!(chosen(&solution)[0].2, "2.1.0");

    // The `latest` tag wins over a higher version.
    index.latest.insert("@acme/calendar".to_owned(), "2.0.0".to_owned());
    let solution = run(&mut index, &[], &[], &[asked("@acme/crm", "^1")], &[]).unwrap();
    assert_eq!(chosen(&solution)[0].2, "2.0.0");

    // A deprecated version is the last choice, also when it is the highest.
    index.latest.clear();
    for entry in index.packages.get_mut("@acme/calendar").unwrap().iter_mut().filter(|entry| entry.0.as_str() == "2.1.0") {
        entry.1 = true;
    }
    let solution = run(&mut index, &[], &[], &[asked("@acme/crm", "^1")], &[]).unwrap();
    assert_eq!(chosen(&solution)[0].2, "2.0.0");
}

/// Final pass: the same input gives the same answer, whatever the order that the index lists its versions in, and whatever
/// the order of the asked packages (the answer is a sorted list; the error text has no order of work).
#[test]
fn the_answer_does_not_depend_on_the_order_of_work() {
    let crm = Spec { peers: &[("calendar", "^2")], sources: &[("calendar", "@acme/calendar")], ..Spec::default() };
    let build = |ascending: bool| {
        let mut index = Index { ascending, ..Index::default() };
        index.add_all("@acme/crm", "crm", &CRM, &crm).add_all("@acme/todo", "todo", &["1.0.0", "1.1.0"], &Spec::default()).add_all(
            "@acme/calendar",
            "calendar",
            &CALENDAR,
            &Spec::default(),
        );
        index
    };
    let forward = [asked("@acme/crm", "^1"), asked("@acme/todo", "^1")];
    let backward = [asked("@acme/todo", "^1"), asked("@acme/crm", "^1")];
    let first = run(&mut build(false), &[], &[], &forward, &[]).unwrap();
    assert_eq!(chosen(&first).len(), 3);
    for (ascending, wanted) in [(true, &forward), (false, &backward), (true, &backward)] {
        let other = run(&mut build(ascending), &[], &[], wanted, &[]).unwrap();
        assert_eq!(chosen(&other), chosen(&first));
        assert_eq!(other.warnings, first.warnings);
    }

    // The same conflict gives the same text each time.
    let tight = Spec { peers: &[("calendar", "^3")], sources: &[("calendar", "@acme/calendar")], ..Spec::default() };
    let conflict = |ascending: bool| {
        let mut index = Index { ascending, ..Index::default() };
        index.add_all("@acme/crm", "crm", &CRM, &tight).add_all("@acme/calendar", "calendar", &["2.0.0", "3.0.0"], &Spec::default());
        let installed = [fixed("calendar", "2.0.0", &Spec::default())];
        run(&mut index, &installed, &[], &[asked("@acme/crm", "^1")], &[]).unwrap_err()
    };
    let one = conflict(false);
    assert_eq!(one.code, "no_solution");
    assert_eq!(conflict(true), one);
}

/// Final pass: two dependants that give two npm names for one peer give one text, whichever the solve reads first; the text
/// names the two dependants in name order.
#[test]
fn package_name_taken_does_not_depend_on_the_order_of_work() {
    let build = |crm_calendar: &'static str, todo_calendar: &'static str| {
        let mut index = Index::default();
        index
            .add_all(
                "@acme/crm",
                "crm",
                &["1.0.0"],
                &Spec { peers: &[("calendar", "^2")], sources: &[("calendar", crm_calendar)], ..Spec::default() },
            )
            .add_all(
                "@acme/todo",
                "todo",
                &["1.0.0"],
                &Spec { peers: &[("calendar", "^2")], sources: &[("calendar", todo_calendar)], ..Spec::default() },
            )
            .add_all("@acme/calendar", "calendar", &["2.0.0"], &Spec::default())
            .add_all("@other/calendar", "calendar", &["2.0.0"], &Spec::default());
        index
    };
    let forward = [asked("@acme/crm", "^1"), asked("@acme/todo", "^1")];
    let backward = [asked("@acme/todo", "^1"), asked("@acme/crm", "^1")];
    for (crm, todo) in [("@acme/calendar", "@other/calendar"), ("@other/calendar", "@acme/calendar")] {
        let one = run(&mut build(crm, todo), &[], &[], &forward, &[]).unwrap_err();
        let two = run(&mut build(crm, todo), &[], &[], &backward, &[]).unwrap_err();
        assert_eq!(one.code, "package_name_taken", "{one}");
        assert_eq!(one, two);
        let crm_at = one.text.find(&format!("peerSources of crm gives the npm package {crm}"));
        let todo_at = one.text.find(&format!("peerSources of todo gives {todo}"));
        assert!(crm_at.is_some() && crm_at < todo_at, "{one}");
    }

    // Two asked packages with one package name: the same text in both orders.
    let mut index = Index::default();
    index.add_all("@acme/calendar", "calendar", &["2.0.0"], &Spec::default()).add_all(
        "@other/calendar",
        "calendar",
        &["2.0.0"],
        &Spec::default(),
    );
    let one = run(&mut index, &[], &[], &[asked("@acme/calendar", "^2"), asked("@other/calendar", "^2")], &[]).unwrap_err();
    let two = run(&mut index, &[], &[], &[asked("@other/calendar", "^2"), asked("@acme/calendar", "^2")], &[]).unwrap_err();
    assert_eq!(one.code, "package_name_taken", "{one}");
    assert_eq!(one, two);
}

/// Final pass: a dist-tag that names a version that the index does not list as a candidate (a pre-release) installs it.
#[test]
fn a_dist_tag_pick_outside_the_candidates_installs() {
    let mut index = Index::default();
    index.add_all("@acme/crm", "crm", &["1.0.0", "2.0.0-beta.1"], &Spec::default());
    index.hidden.push("2.0.0-beta.1".to_owned());
    index.tags.insert("beta".to_owned(), "2.0.0-beta.1".to_owned());
    let tagged = Asked { npm: npm("@acme/crm"), request: Request::Tag("beta".to_owned()), package: None };
    let solution = run(&mut index, &[], &[], &[tagged], &[]).unwrap();
    assert_eq!(chosen(&solution), [("crm".to_owned(), "@acme/crm".to_owned(), "2.0.0-beta.1".to_owned(), ChosenReason::Asked)]);

    // The twin: a tag that names a listed version works as before.
    index.hidden.clear();
    let tagged = Asked { npm: npm("@acme/crm"), request: Request::Tag("beta".to_owned()), package: None };
    let solution = run(&mut index, &[], &[], &[tagged], &[]).unwrap();
    assert_eq!(chosen(&solution)[0].2, "2.0.0-beta.1");
}

/// Final pass: a version whose manifest gives another package name is skipped with one warning, and the warning names only
/// versions above the chosen one (a lower version is never read in an ordinary solve, and a warning for it would depend on
/// the order of work).
#[test]
fn a_changed_name_warns_for_the_versions_above_the_chosen_one() {
    // 1.3.0 needs a calendar that does not exist, so the solve goes down to 1.2.0 (another name) and then to 1.1.0.
    let needs_calendar = Spec { peers: &[("calendar", "^3")], sources: &[("calendar", "@acme/calendar")], ..Spec::default() };
    let mut index = Index::default();
    index
        .add("@acme/crm", "1.3.0", manifest("crm", "1.3.0", &needs_calendar))
        .add("@acme/crm", "1.2.0", manifest("other", "1.2.0", &Spec::default()))
        .add("@acme/crm", "1.1.0", manifest("crm", "1.1.0", &Spec::default()))
        .add("@acme/crm", "1.0.0", manifest("legacy", "1.0.0", &Spec::default()))
        .add_all("@acme/calendar", "calendar", &["2.0.0"], &Spec::default());
    let solution = run(&mut index, &[], &[], &[asked("@acme/crm", "^1")], &[]).unwrap();
    assert_eq!(chosen(&solution)[0].2, "1.1.0");
    assert_eq!(solution.warnings.len(), 1, "{:?}", solution.warnings);
    assert!(solution.warnings[0].starts_with("npm_name_changed: ") && solution.warnings[0].contains("1.2.0"), "{:?}", solution.warnings);
}

/// Final pass: the text of a refusal clips what the manifest gave.
#[test]
fn a_refusal_text_is_clipped() {
    let long = "y".repeat(240);
    let mut index = Index::default();
    index.add_all("@acme/crm", "crm", &["1.0.0"], &Spec { peers: &[("ferrobase", long.as_str())], ..Spec::default() });
    let error = run(&mut index, &[], &[], &[asked("@acme/crm", "^1")], &[]).unwrap_err();
    assert_eq!(error.code, "no_solution", "{error}");
    assert!(error.text.contains("manifest_range"), "{error}");
    assert!(!error.text.contains(&"y".repeat(130)), "{error}");

    // The twin: a short bad range is in the text whole.
    let mut index = Index::default();
    index.add_all("@acme/crm", "crm", &["1.0.0"], &Spec { peers: &[("ferrobase", "not a range")], ..Spec::default() });
    let error = run(&mut index, &[], &[], &[asked("@acme/crm", "^1")], &[]).unwrap_err();
    assert!(error.text.contains("not a range"), "{error}");
}

/// Final pass: a bad peer name and a bad `peerSources` value in one version's manifest make only that version unavailable
/// (`manifest_peers`, `manifest_peer_sources`); the solve takes an older version, and the text names the code when none is left.
#[test]
fn a_bad_peer_name_or_source_skips_the_version() {
    let bad_name = Spec { peers: &[("Not A Name", "^1")], ..Spec::default() };
    let bad_source = Spec { peers: &[("calendar", "^2")], sources: &[("calendar", "not an npm name!")], ..Spec::default() };
    let good = || manifest("crm", "1.2.0", &Spec::default());
    for bad in [&bad_name, &bad_source] {
        let mut index = Index::default();
        index.add("@acme/crm", "1.3.0", manifest("crm", "1.3.0", bad)).add("@acme/crm", "1.2.0", good()).add_all(
            "@acme/calendar",
            "calendar",
            &CALENDAR,
            &Spec::default(),
        );
        let solution = run(&mut index, &[], &[], &[asked("@acme/crm", "^1")], &[]).unwrap();
        assert_eq!(chosen(&solution)[0].2, "1.2.0");
    }

    // With no good version, the explanation holds each code.
    for (bad, code) in [(&bad_name, "manifest_peers"), (&bad_source, "manifest_peer_sources")] {
        let mut index = Index::default();
        index.add("@acme/crm", "1.3.0", manifest("crm", "1.3.0", bad));
        let error = run(&mut index, &[], &[], &[asked("@acme/crm", "^1")], &[]).unwrap_err();
        assert_eq!(error.code, "no_solution", "{error}");
        assert!(error.text.contains(code), "{error}");
    }
}

/// A registry `crm` whose peer `calendar` has the git source `github:acme/calendar`, and the tree of that spec.
fn git_peer_index() -> Index {
    let mut index = Index::default();
    let spec = Spec { peers: &[("calendar", "^2")], sources: &[("calendar", "github:acme/calendar")], ..Spec::default() };
    index.add_all("@acme/crm", "crm", &["1.0.0"], &spec).add_all("@acme/calendar", "calendar", &["2.1.0"], &Spec::default());
    index.git.insert("github:acme/calendar".to_owned(), "@acme/calendar".to_owned());
    index
}

/// D6: a `peerSources` value can be a git spec. The chosen peer has the version of the tree. The fetch is trusted only for a
/// dependant of `git_trusted` (R6), and an installed peer reads no repo.
#[test]
fn a_git_peer_source_is_solved() {
    let mut index = git_peer_index();
    let solution = run(&mut index, &[], &[], &[asked("@acme/crm", "^1")], &[]).unwrap();
    assert_eq!(
        chosen(&solution),
        [
            ("calendar".to_owned(), "@acme/calendar".to_owned(), "2.1.0".to_owned(), peer_of("crm")),
            ("crm".to_owned(), "@acme/crm".to_owned(), "1.0.0".to_owned(), ChosenReason::Asked),
        ]
    );
    assert_eq!(index.git_asked, [("github:acme/calendar".to_owned(), false)], "a registry dependant is not trusted");

    let mut index = git_peer_index();
    let local = Spec { peers: &[("calendar", "^2")], sources: &[("calendar", "github:acme/calendar")], ..Spec::default() };
    let installed = [fixed("extra", "1.0.0", &local)];
    let (binary, trusted) = (version(BINARY), BTreeSet::from([name("extra")]));
    let input = SolveInput { binary: &binary, fixed: &installed, available_rust: &[], asked: &[], removed: &[], git_trusted: &trusted };
    let solution = solve(&input, &mut index).unwrap();
    assert_eq!(chosen(&solution), [("calendar".to_owned(), "@acme/calendar".to_owned(), "2.1.0".to_owned(), peer_of("extra"))]);
    assert_eq!(index.git_asked, [("github:acme/calendar".to_owned(), true)]);

    let mut index = git_peer_index();
    let installed = [fixed("calendar", "2.0.0", &Spec::default())];
    run(&mut index, &installed, &[], &[asked("@acme/crm", "^1")], &[]).unwrap();
    assert!(index.git_asked.is_empty(), "{:?}", index.git_asked);
}

/// The trust of a git source does not depend on which dependant the solve reads first: a trusted installed package that
/// names the same spec makes the fetch trusted.
#[test]
fn a_git_source_that_a_trusted_package_names_is_trusted_in_any_order() {
    for (registry, installed) in [("aaa", "zzz"), ("zzz", "aaa")] {
        let mut index = git_peer_index();
        let spec = Spec { peers: &[("calendar", "^2")], sources: &[("calendar", "github:acme/calendar")], ..Spec::default() };
        index.add("@acme/other", "1.0.0", manifest(registry, "1.0.0", &spec));
        let fixed = [fixed(installed, "1.0.0", &spec)];
        let (binary, trusted) = (version(BINARY), BTreeSet::from([name(installed)]));
        let asked = [asked("@acme/other", "^1")];
        let input = SolveInput { binary: &binary, fixed: &fixed, available_rust: &[], asked: &asked, removed: &[], git_trusted: &trusted };
        solve(&input, &mut index).unwrap();
        assert_eq!(index.git_asked, [("github:acme/calendar".to_owned(), true)], "{registry} and {installed}");
    }
}

/// One repo in two spellings is the same source for the trust of a fetch; another commit of the repo is not, so a registry
/// dependant cannot get the token for a commit that no trusted package names.
#[test]
fn a_trusted_git_source_is_the_same_in_any_spelling_but_not_at_another_commit() {
    let trust = |named: &str, by_trusted: &str| {
        let mut index = Index::default();
        index.add_all("@acme/calendar", "calendar", &["2.1.0"], &Spec::default());
        index.git.insert(named.to_owned(), "@acme/calendar".to_owned());
        index.git.insert(by_trusted.to_owned(), "@acme/calendar".to_owned());
        let dependant = |package: &str, source: &str| {
            let sources = [("calendar", source)];
            manifest(package, "1.0.0", &Spec { peers: &[("calendar", "^2")], sources: &sources, ..Spec::default() })
        };
        // The solve reads the registry dependant `aaa` before the trusted installed `zzz` gives its source.
        index.add("@acme/other", "1.0.0", dependant("aaa", named));
        let fixed = [Fixed { manifest: dependant("zzz", by_trusted) }];
        let (binary, trusted) = (version(BINARY), BTreeSet::from([name("zzz")]));
        let asked = [asked("@acme/other", "^1")];
        let input = SolveInput { binary: &binary, fixed: &fixed, available_rust: &[], asked: &asked, removed: &[], git_trusted: &trusted };
        let solved = solve(&input, &mut index).is_ok();
        (solved, index.git_asked.iter().map(|(_, trusted)| *trusted).collect::<Vec<_>>())
    };
    for (named, by_trusted) in [
        ("github:acme/calendar", "GITHUB:Acme/Calendar"),
        ("github:acme/calendar", "git+https://github.com/acme/calendar.git"),
        ("github:acme/calendar#v2::path:pkg", "git+https://github.com/acme/calendar#path:pkg::v2"),
        ("github:acme/calendar#", "github:acme/calendar"),
    ] {
        assert_eq!(trust(named, by_trusted), (true, vec![true]), "{named} and {by_trusted}");
    }
    // Another commit of one repo is the same source of the package, with no trust; another directory or repo is refused.
    for (named, by_trusted, one_source) in [
        ("github:acme/calendar#v2", "github:acme/calendar", true),
        ("github:acme/calendar", "GITHUB:acme/calendar#v2", true),
        ("github:acme/calendar#path:pkg", "github:acme/calendar", false),
        ("github:acme/calendar", "gitlab:acme/calendar", false),
    ] {
        assert_eq!(trust(named, by_trusted), (one_source, vec![false]), "{named} and {by_trusted}");
    }
}

/// A git repo is another source than the registry and than another repo: two `peerSources` that differ so are
/// `package_name_taken` in both orders, and so is a tree with the npm name of another package of the solve. Two commits of
/// one repo, in any spelling, are one source.
#[test]
fn a_git_peer_source_does_not_hide_another_source() {
    let dependant = |package: &str, source: &str| {
        let sources = [("calendar", source)];
        manifest(package, "1.0.0", &Spec { peers: &[("calendar", "^2")], sources: &sources, ..Spec::default() })
    };
    let solve_two = |first: &str, second: &str| {
        let mut index = Index::default();
        index.add_all("@acme/calendar", "calendar", &["2.1.0"], &Spec::default());
        for spec in [
            "github:acme/calendar",
            "github:acme/calendar#v2",
            "GITHUB:Acme/Calendar",
            "git+https://github.com/acme/calendar.git#v2",
            "github:acme/calendar#path:pkg",
            "github:a/b",
        ] {
            index.git.insert(spec.to_owned(), "@acme/calendar".to_owned());
        }
        index.add("@acme/crm", "1.0.0", dependant("crm", first)).add("@acme/todo", "1.0.0", dependant("todo", second));
        run(&mut index, &[], &[], &[asked("@acme/crm", "^1"), asked("@acme/todo", "^1")], &[])
    };
    for (first, second) in [
        ("github:acme/calendar", "@acme/calendar"),
        ("@acme/calendar", "github:acme/calendar"),
        ("github:acme/calendar", "github:a/b"),
        ("github:acme/calendar", "github:acme/calendar#path:pkg"),
    ] {
        let error = solve_two(first, second).unwrap_err();
        assert_eq!(error.code, "package_name_taken", "{first} and {second}: {error}");
    }
    for second in ["github:acme/calendar#v2", "GITHUB:Acme/Calendar", "git+https://github.com/acme/calendar.git#v2"] {
        solve_two("github:acme/calendar", second).unwrap_or_else(|error| panic!("{second}: {error}"));
    }

    // The tree of the git source of `calendar` names the npm package of the command.
    let mut index = git_peer_index();
    index.git.insert("github:acme/calendar".to_owned(), "@acme/crm".to_owned());
    let error = run(&mut index, &[], &[], &[asked("@acme/crm", "^1")], &[]).unwrap_err();
    assert_eq!(error.code, "package_name_taken", "{error}");
}
