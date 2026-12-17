//! The solver of package versions (plan 4g, Task 8): Q1 and SV1-SV10.

use std::collections::BTreeMap;

use ferrobase_data::PackageName;
use ferrobase_packages::manifest::{Capabilities, ClientParts, CompiledManifest, MANIFEST_FORMAT, PackageKind};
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
        client: ClientParts::default(),
        native_modules: Vec::new(),
    }
}

/// The fixture index: the versions of each npm name, highest first, with their manifests.
#[derive(Default)]
struct Index {
    packages: BTreeMap<String, Vec<(PackageVersion, bool, CompiledManifest)>>,
    loads: usize,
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
    fn candidates(&mut self, npm_name: &NpmName) -> Result<Vec<NpmCandidate>, SolveError> {
        let versions = self.packages.get(npm_name.as_str()).map(Vec::as_slice).unwrap_or_default();
        Ok(versions.iter().map(|(at, deprecated, _)| NpmCandidate { version: at.clone(), deprecated: *deprecated }).collect())
    }

    fn pick(&mut self, npm_name: &NpmName, request: &Request) -> Result<Option<PackageVersion>, SolveError> {
        let versions = self.packages.get(npm_name.as_str()).map(Vec::as_slice).unwrap_or_default();
        let picked = versions.iter().find(|(at, _, _)| match request {
            Request::Tag(_) => true,
            Request::Range(range) => range.satisfies(&NpmVersion::parse(at.as_str()).unwrap()),
        });
        Ok(picked.map(|(at, _, _)| at.clone()))
    }

    fn manifest(&mut self, npm_name: &NpmName, at: &PackageVersion) -> Result<CompiledManifest, SolveError> {
        self.loads += 1;
        let versions = self.packages.get(npm_name.as_str()).map(Vec::as_slice).unwrap_or_default();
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
    let input = SolveInput { binary: &binary, fixed, available_rust: rust, asked, removed };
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
    assert!(error.text.contains("calendar"), "{error}");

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
    let input = SolveInput { binary: &binary, fixed: &[], available_rust: &[], asked: &wanted, removed: &[] };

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
