//! The solver of package versions (plan 4g, ruling 3; spec 9.3): one version for each package name, with `pubgrub`.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};

use ferrobase_data::PackageName;
use pubgrub::{
    DefaultStringReporter, Dependencies, DependencyProvider, Derived, External, Map, PackageResolutionStatistics, PubGrubError, Ranges,
    ReportFormatter, Reporter, Term,
};

use crate::manifest::CompiledManifest;
use crate::npm::git::{GitRepo, GitSpec};
use crate::npm::{NpmName, NpmVersion, Request, clip};
use crate::version::{PackageVersion, VersionRange};

/// The most pubgrub steps of one solve (ruling 29).
pub const MAX_STEPS: u64 = 100_000;
/// The most manifests that one solve loads (ruling 29).
pub const MAX_MANIFESTS: usize = 64;

/// A package whose version the solve does not change (spec 9.3): the base set, an installed Rust package, an installed
/// package that the operation does not name (an npm package that the request names is never here: ruling 9).
#[derive(Debug, Clone)]
pub struct Fixed {
    /// The manifest of the installed version.
    pub manifest: CompiledManifest,
}

/// An available Rust package that is not installed (ruling 27): a candidate at the binary's version.
#[derive(Debug, Clone)]
pub struct AvailableRust {
    /// The manifest of its declaration.
    pub manifest: CompiledManifest,
}

/// One asked npm package (ruling 7). `package` is known for an upgrade or a downgrade of an installed package.
#[derive(Debug, Clone)]
pub struct Asked {
    /// The npm name.
    pub npm: NpmName,
    /// The range or the tag that the command asks.
    pub request: Request,
    /// The package name, when the package is installed.
    pub package: Option<PackageName>,
}

/// What the solver gets.
pub struct SolveInput<'a> {
    /// The version of the binary (the peer `ferrobase`).
    pub binary: &'a PackageVersion,
    /// The packages that keep their version.
    pub fixed: &'a [Fixed],
    /// The Rust packages of the binary that are not installed.
    pub available_rust: &'a [AvailableRust],
    /// The asked npm packages.
    pub asked: &'a [Asked],
    /// Names that the operation uninstalls: absent from the new set.
    pub removed: &'a [PackageName],
    /// The dependants whose git `peerSources` are fetched trusted (R6): the local packages, the Rust packages and the
    /// operator git packages of the set and of the command. A registry-fetched manifest is never one of them.
    pub git_trusted: &'a BTreeSet<PackageName>,
}

/// One version of an npm package as the index lists it.
#[derive(Debug, Clone)]
pub struct NpmCandidate {
    /// The version.
    pub version: PackageVersion,
    /// True when the registry marks the version deprecated.
    pub deprecated: bool,
    /// True for the version of the `latest` tag: ruling 10 puts it before the others.
    pub latest: bool,
}

/// What the solver reads (Task 13 fetches; a test gives a fixture index).
pub trait SolveIndex: Send {
    /// The versions of `npm` that are package versions, with the marks that decide ruling 10's order (the solver puts them
    /// in that order itself).
    ///
    /// # Errors
    /// The code of the fetch.
    fn candidates(&mut self, npm: &NpmName) -> Result<Vec<NpmCandidate>, SolveError>;
    /// The version that `request` picks (ruling 10), or `None`.
    ///
    /// # Errors
    /// The code of the fetch.
    fn pick(&mut self, npm: &NpmName, request: &Request) -> Result<Option<PackageVersion>, SolveError>;
    /// The manifest of a version (its tarball fetched into the store and its manifest loaded).
    ///
    /// # Errors
    /// The code of the fetch or of the manifest.
    fn manifest(&mut self, npm: &NpmName, version: &PackageVersion) -> Result<CompiledManifest, SolveError>;
    /// Fetches the tree of the git spec of a `peerSources` value, `trusted` when its dependant is in
    /// [`SolveInput::git_trusted`], and gives the npm name of the tree. From then on, `candidates` and `manifest` of that
    /// name answer from the tree.
    ///
    /// # Errors
    /// The code of the fetch; `git_spec_unsupported` for an index with no git source.
    fn git_source(&mut self, spec: &GitSpec, _trusted: bool) -> Result<NpmName, SolveError> {
        Err(SolveError { code: "git_spec_unsupported", text: format!("this solve reads no git source: {}", clip(spec.text())) })
    }
}

/// Why the solve chose a package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChosenReason {
    /// The command names it.
    Asked,
    /// It is a missing peer of the named package.
    PeerOf(String),
}

/// An npm package that the solve chose.
#[derive(Debug, Clone)]
pub struct Chosen {
    /// The package name (from its manifest).
    pub package: PackageName,
    /// The npm name.
    pub npm: NpmName,
    /// The chosen version.
    pub version: PackageVersion,
    /// The manifest of the chosen version.
    pub manifest: CompiledManifest,
    /// Why it was chosen.
    pub reason: ChosenReason,
}

/// The result of a solve.
#[derive(Debug, Clone)]
pub struct Solution {
    /// The chosen npm packages, in name order.
    pub chosen: Vec<Chosen>,
    /// Available Rust packages that the solve installs as peers (ruling 27), in name order.
    pub rust: Vec<(PackageName, ChosenReason)>,
    /// The warnings, sorted.
    pub warnings: Vec<String>,
}

/// A failed solve: `no_solution` (the text is pubgrub's explanation), `peer_missing`, `package_name_taken`,
/// `package_name_reserved_by_binary`, `npm_name_mismatch`, `npm_no_version`, or the code of a fetch or a manifest.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {text}")]
pub struct SolveError {
    /// The public code.
    pub code: &'static str,
    /// The text for the operator.
    pub text: String,
}

/// The budgets of one solve (ruling 29).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// The most pubgrub steps.
    pub steps: u64,
    /// The most manifest loads.
    pub manifests: usize,
}

impl Default for Budget {
    fn default() -> Budget {
        Budget { steps: MAX_STEPS, manifests: MAX_MANIFESTS }
    }
}

/// Solves `input` with the default budgets.
///
/// # Errors
/// A [`SolveError`].
pub fn solve(input: &SolveInput<'_>, index: &mut dyn SolveIndex) -> Result<Solution, SolveError> {
    solve_with_budget(input, index, Budget::default())
}

/// Solves `input` with `budget`.
///
/// # Errors
/// A [`SolveError`].
pub fn solve_with_budget(input: &SolveInput<'_>, index: &mut dyn SolveIndex, budget: Budget) -> Result<Solution, SolveError> {
    let mut state = State::new(input, index, budget)?;
    state.ask()?;
    // The optional peers that apply in the first round: the installed packages and the asked ones.
    let mut present: BTreeSet<PackageName> = state.sources.keys().cloned().collect();
    let provider = Provider { state: Mutex::new(state) };
    // Each round adds at least one name to `present`, so the count of rounds is at most the count of packages.
    loop {
        {
            let mut state = provider.lock();
            state.present.clone_from(&present);
            state.edges.clear();
        }
        let selected = match pubgrub::resolve(&provider, Node::Root, input.binary.clone()) {
            Ok(selected) => selected,
            Err(PubGrubError::NoSolution(mut tree)) => {
                tree.collapse_no_versions();
                let state = provider.lock();
                let text = DefaultStringReporter::report_with_formatter(&tree, &Explain { state: &state });
                return Err(SolveError { code: "no_solution", text });
            }
            Err(PubGrubError::ErrorRetrievingDependencies { source, .. } | PubGrubError::ErrorChoosingVersion { source, .. }) => {
                return Err(source);
            }
            Err(PubGrubError::ErrorInShouldCancel(source)) => return Err(source),
        };
        let selected: BTreeMap<PackageName, PackageVersion> = selected
            .into_iter()
            .filter_map(|(node, version)| match node {
                Node::Package(package) => Some((package, version)),
                Node::Root | Node::Binary => None,
            })
            .collect();
        let state = provider.lock();
        let added: Vec<PackageName> =
            state.optional_peers_of(&selected).into_iter().filter(|peer| selected.contains_key(peer) && !present.contains(peer)).collect();
        if added.is_empty() {
            return state.solution(&selected);
        }
        present.extend(added);
    }
}

/// A package of the solve: the request, the binary (the peer `ferrobase`), or a package name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Node {
    Root,
    Binary,
    Package(PackageName),
}

impl fmt::Display for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Node::Root => f.write_str("the request"),
            Node::Binary => f.write_str("ferrobase"),
            Node::Package(package) => f.write_str(package.as_str()),
        }
    }
}

/// The refusals that belong to one version of a dependant: a peer with no source, and a bad peer name, range or
/// `peerSources` value in that version's manifest.
const VERSION_REFUSALS: [&str; 4] = ["peer_missing", "manifest_range", "manifest_peers", "manifest_peer_sources"];

/// A set of versions: the union of the candidates that satisfy a range.
type Set = Ranges<PackageVersion>;

/// Where the versions of a package name come from (ruling 6).
#[derive(Debug, Clone)]
enum Source {
    /// The package of `fixed` at this index.
    Fixed(usize),
    /// The package of `available_rust` at this index.
    Rust(usize),
    /// An npm package; `by` names what gave the npm name; `asked` is true for a package of the command.
    Npm { npm: NpmName, by: String, asked: bool },
    /// A package that the operation uninstalls: no candidate.
    Removed,
}

/// One value of `peerSources`.
enum PeerSource {
    Npm(NpmName),
    Git(Box<GitSpec>),
}

impl PeerSource {
    fn parse(text: &str, dependant: &PackageName) -> Result<PeerSource, SolveError> {
        let git = GitSpec::parse_top(text).map_err(|error| bad_peer_source(dependant, &error.message))?;
        match git {
            Some(spec) => Ok(PeerSource::Git(Box::new(spec))),
            None => NpmName::parse(text).map(PeerSource::Npm).map_err(|error| bad_peer_source(dependant, &error.message)),
        }
    }
}

/// The host, repo path and directory of a git spec, in any spelling.
type GitLocation = (String, String, Option<String>);

/// True when both specs name one repo and directory: two commits of them are one source. A spec of a host that no identity
/// can hold is no source of another spec.
fn same_location(left: Option<&GitLocation>, spec: &GitSpec) -> bool {
    left.is_some_and(|left| GitRepo::spec_location(spec).as_ref() == Some(left))
}

/// The location and the committish of a `peerSources` value that is a git spec, both in one form for each spelling; `None`
/// for any other text, so it names the source of no spec.
fn git_target(source: &str) -> Option<(GitLocation, Option<String>)> {
    let spec = GitSpec::parse_top(source).ok().flatten()?;
    Some((GitRepo::spec_location(&spec)?, spec.committish.text()))
}

/// The state of one solve. pubgrub's methods take `&self`, so the provider keeps it in a `Mutex` (ruling 25).
struct State<'a, 'b> {
    input: &'a SolveInput<'b>,
    index: &'a mut dyn SolveIndex,
    budget: Budget,
    steps: u64,
    loads: usize,
    /// The source of each package name that the solve knows.
    sources: BTreeMap<PackageName, Source>,
    /// The location of each source that a git `peerSources` gave.
    git_peers: BTreeMap<PackageName, Option<GitLocation>>,
    /// The edge of the request to each asked package: its set and the text of the request.
    asked: BTreeMap<PackageName, (Set, String)>,
    /// The candidates of each node, in the order of ruling 10.
    candidates: BTreeMap<Node, Vec<PackageVersion>>,
    /// The npm versions that the registry marks deprecated.
    deprecated: BTreeSet<(PackageName, PackageVersion)>,
    /// The manifests of the npm versions that the solve loaded.
    manifests: BTreeMap<(PackageName, PackageVersion), CompiledManifest>,
    /// The names whose optional peers apply in this round.
    present: BTreeSet<PackageName>,
    /// The range text that each dependant wrote for each dependency, in this round (pre-flight F21).
    edges: BTreeMap<(Node, PackageVersion, Node), String>,
    /// The versions that the solve skipped because their manifest gives another package name: package, version and the
    /// clipped other name. `solution` warns for those above the chosen version only.
    renamed: BTreeSet<(PackageName, PackageVersion, String)>,
}

impl<'a, 'b> State<'a, 'b> {
    /// The state with the binary and the fixed packages.
    fn new(input: &'a SolveInput<'b>, index: &'a mut dyn SolveIndex, budget: Budget) -> Result<State<'a, 'b>, SolveError> {
        let mut state = State {
            input,
            index,
            budget,
            steps: 0,
            loads: 0,
            sources: BTreeMap::new(),
            git_peers: BTreeMap::new(),
            asked: BTreeMap::new(),
            candidates: BTreeMap::new(),
            deprecated: BTreeSet::new(),
            manifests: BTreeMap::new(),
            present: BTreeSet::new(),
            edges: BTreeMap::new(),
            renamed: BTreeSet::new(),
        };
        state.candidates.insert(Node::Root, vec![input.binary.clone()]);
        state.candidates.insert(Node::Binary, vec![input.binary.clone()]);
        for (position, fixed) in input.fixed.iter().enumerate() {
            let package = package_name(&fixed.manifest.name)?;
            let version = manifest_version(&fixed.manifest)?;
            state.candidates.insert(Node::Package(package.clone()), vec![version]);
            state.sources.insert(package, Source::Fixed(position));
        }
        Ok(state)
    }

    /// Reads the asked packages: the pick of each request, the package name, and the checks of identity (ruling 9).
    fn ask(&mut self) -> Result<(), SolveError> {
        let input = self.input;
        for asked in input.asked {
            let npm = &asked.npm;
            let Some(picked) = self.index.pick(npm, &asked.request)? else {
                return Err(SolveError {
                    code: "npm_no_version",
                    text: format!("no version of {} fits {}", npm.as_str(), request_text(&asked.request)),
                });
            };
            let package = match &asked.package {
                Some(package) => package.clone(),
                None => {
                    let manifest = self.load(npm, &picked)?;
                    let package = package_name(&manifest.name)?;
                    self.manifests.insert((package.clone(), picked.clone()), manifest);
                    package
                }
            };
            if let Some(source) = self.sources.get(&package) {
                return Err(match source {
                    Source::Npm { npm: other, by, .. } => name_taken(&package, (by, other), ("the command", npm)),
                    Source::Fixed(_) | Source::Rust(_) | Source::Removed => SolveError {
                        code: "package_name_taken",
                        text: format!("the npm package {} is the package {package}, and an installed package has that name", npm.as_str()),
                    },
                });
            }
            if input.available_rust.iter().any(|rust| rust.manifest.name == package.as_str()) {
                return Err(SolveError {
                    code: "package_name_reserved_by_binary",
                    text: format!("the npm package {} is the package {package}, which is a Rust package of the binary", npm.as_str()),
                });
            }
            self.sources.insert(package.clone(), Source::Npm { npm: npm.clone(), by: "the command".to_owned(), asked: true });
            self.npm_candidates(&package, npm)?;
            self.list_picked(&package, &picked);
            let candidates = self.candidates.get(&Node::Package(package.clone())).map_or_default(Vec::as_slice);
            let (set, text) = match &asked.request {
                Request::Range(range) => {
                    let fits = candidates
                        .iter()
                        .filter(|version| NpmVersion::parse(version.as_str()).is_ok_and(|version| range.satisfies(&version)));
                    (union_of(fits.cloned().collect()), range.as_str().to_owned())
                }
                Request::Tag(_) => (Ranges::singleton(picked.clone()), format!("={picked}")),
            };
            self.asked.insert(package, (set, text));
        }
        Ok(())
    }

    /// The manifest of an npm version, counted against the budget (ruling 29).
    fn load(&mut self, npm: &NpmName, version: &PackageVersion) -> Result<CompiledManifest, SolveError> {
        if self.loads >= self.budget.manifests {
            return Err(stopped(format!("the solve stopped after {} manifests", self.budget.manifests)));
        }
        self.loads += 1;
        self.index.manifest(npm, version)
    }

    /// Reads the candidates of an npm package once.
    fn npm_candidates(&mut self, package: &PackageName, npm: &NpmName) -> Result<(), SolveError> {
        let node = Node::Package(package.clone());
        if self.candidates.contains_key(&node) {
            return Ok(());
        }
        let listed = self.index.candidates(npm)?;
        for candidate in listed.iter().filter(|candidate| candidate.deprecated) {
            self.deprecated.insert((package.clone(), candidate.version.clone()));
        }
        self.candidates.insert(node, in_pick_order(listed));
        Ok(())
    }

    /// A dist-tag can name a version that the index leaves out of its candidates (a pre-release): the version that the
    /// command asked for is a candidate, first.
    fn list_picked(&mut self, package: &PackageName, picked: &PackageVersion) {
        if let Some(candidates) = self.candidates.get_mut(&Node::Package(package.clone()))
            && !candidates.contains(picked)
        {
            candidates.insert(0, picked.clone());
        }
    }

    /// True when `dependant` is trusted, or when a trusted package that the solve has read so far (a fixed manifest, or a
    /// manifest that the solve loaded before this one) names the same repo, directory and commit of `peer`, in any spelling:
    /// trust for one commit is not trust for another one. A trusted package of the command
    /// whose manifest loads later does not count, so the order of the reads can make the fetch untrusted. That fails
    /// closed (a private origin is not reached), and the order is fixed, so the result is the same at each run.
    fn names_trusted(&self, peer: &PackageName, dependant: &PackageName, manifest: &CompiledManifest) -> bool {
        let target = |manifest: &CompiledManifest| manifest.peer_sources.get(peer.as_str()).and_then(|source| git_target(source));
        let source = target(manifest);
        let fixed = self.input.fixed.iter().map(|fixed| &fixed.manifest);
        let asked = self.manifests.values();
        self.input.git_trusted.contains(dependant)
            || fixed.chain(asked).any(|other| {
                source.is_some()
                    && target(other) == source
                    && PackageName::parse(&other.name).is_ok_and(|name| self.input.git_trusted.contains(&name))
            })
    }

    /// The source of the peer `peer` of `dependant` (ruling 6): an installed package, an asked package or a known npm
    /// package, a package that the operation uninstalls, an available Rust package, else `peerSources` of the dependant.
    fn source_of(&mut self, peer: &PackageName, dependant: &PackageName, manifest: &CompiledManifest) -> Result<(), SolveError> {
        let named = manifest.peer_sources.get(peer.as_str()).map(|text| PeerSource::parse(text, dependant)).transpose()?;
        if let Some(source) = self.sources.get(peer) {
            // A git value is compared with no fetch. A package of the command and an installed package are the operator's
            // choice: any value agrees with them.
            if let (Source::Npm { npm, by, asked }, Some(named)) = (source, &named) {
                let location = self.git_peers.get(peer);
                let differs = match named {
                    PeerSource::Npm(other) if npm != other => {
                        return Err(name_taken(peer, (by, npm), (&format!("peerSources of {dependant}"), other)));
                    }
                    PeerSource::Npm(_) => location.is_some(),
                    PeerSource::Git(spec) => !asked && !same_location(location.and_then(Option::as_ref), spec),
                };
                if differs {
                    return Err(SolveError {
                        code: "package_name_taken",
                        text: format!("the package {peer} has two sources: {by} and peerSources of {dependant} name different places"),
                    });
                }
            }
            return Ok(());
        }
        let input = self.input;
        let node = Node::Package(peer.clone());
        let source = if input.removed.contains(peer) {
            self.candidates.insert(node, Vec::new());
            Source::Removed
        } else if let Some(position) = input.available_rust.iter().position(|rust| rust.manifest.name == peer.as_str()) {
            self.candidates.insert(node, vec![input.binary.clone()]);
            Source::Rust(position)
        } else if let Some(named) = named {
            let by = format!("peerSources of {dependant}");
            let npm = match named {
                PeerSource::Npm(npm) => npm,
                PeerSource::Git(spec) => {
                    // R6: the fetch is trusted only for a dependant that the operator gave.
                    let npm = self.index.git_source(&spec, self.names_trusted(peer, dependant, manifest))?;
                    // The index now answers this npm name from the tree: no other source may have it.
                    let taken = self.sources.iter().find(|(_, source)| matches!(source, Source::Npm { npm: other, .. } if *other == npm));
                    if let Some((other, _)) = taken {
                        return Err(SolveError {
                            code: "package_name_taken",
                            text: format!("{by} gives {} as the package {peer}, and it is the package {other}", npm.as_str()),
                        });
                    }
                    self.git_peers.insert(peer.clone(), GitRepo::spec_location(&spec));
                    npm
                }
            };
            self.npm_candidates(peer, &npm)?;
            Source::Npm { npm, by, asked: false }
        } else {
            return Err(SolveError {
                code: "peer_missing",
                text: format!(
                    "{dependant} needs the package {peer}, which is not installed and not in the command: add it to peerSources \
                     of {dependant}, or name its npm package in the command"
                ),
            });
        };
        self.sources.insert(peer.clone(), source);
        Ok(())
    }

    /// The dependencies of `dependant` at `version` with `manifest`: its `peerVersions` (`ferrobase` is the binary),
    /// each required peer and each optional peer that is present.
    fn peers(
        &mut self,
        dependant: &PackageName,
        version: &PackageVersion,
        manifest: &CompiledManifest,
    ) -> Result<Vec<(Node, Set)>, SolveError> {
        let mut dependencies = Vec::new();
        for (peer, text) in &manifest.peer_versions {
            let range = VersionRange::parse(text).map_err(|error| SolveError {
                code: error.code(),
                text: format!("{dependant}: peerVersions.{}: {}", clip(peer), clip(&error.to_string())),
            })?;
            let node = if peer == "ferrobase" {
                Node::Binary
            } else {
                let peer = PackageName::parse(peer).map_err(|error| SolveError {
                    code: "manifest_peers",
                    text: format!("{dependant}: peerVersions: {}", clip(&error.to_string())),
                })?;
                let optional = manifest.optional_peers.iter().any(|optional| optional == peer.as_str());
                if optional && !self.present.contains(&peer) {
                    continue;
                }
                self.source_of(&peer, dependant, manifest)?;
                Node::Package(peer)
            };
            let candidates = self.candidates.get(&node).map_or_default(Vec::as_slice);
            let set = union_of(candidates.iter().filter(|candidate| range.satisfies(candidate)).cloned().collect());
            self.edges.insert((Node::Package(dependant.clone()), version.clone(), node.clone()), text.clone());
            dependencies.push((node, set));
        }
        Ok(dependencies)
    }

    /// The edges of the request: the binary, each fixed package at its version, each asked package.
    fn root_dependencies(&mut self) -> Vec<(Node, Set)> {
        let binary = self.input.binary.clone();
        let mut dependencies = vec![(Node::Binary, Ranges::singleton(binary.clone()))];
        let mut texts = vec![(Node::Binary, format!("={binary}"))];
        for (package, source) in &self.sources {
            let node = Node::Package(package.clone());
            if let Source::Fixed(_) = source
                && let Some(version) = self.candidates.get(&node).and_then(|candidates| candidates.first())
            {
                texts.push((node.clone(), format!("={version}")));
                dependencies.push((node, Ranges::singleton(version.clone())));
            }
        }
        for (package, (set, text)) in &self.asked {
            let node = Node::Package(package.clone());
            texts.push((node.clone(), text.clone()));
            dependencies.push((node, set.clone()));
        }
        for (node, text) in texts {
            self.edges.insert((Node::Root, binary.clone(), node), text);
        }
        dependencies
    }

    /// The dependencies of a package at a version.
    fn dependencies(&mut self, package: &PackageName, version: &PackageVersion) -> Result<Dependencies<Node, Set, String>, SolveError> {
        let input = self.input;
        let manifest = match self.sources.get(package).cloned() {
            Some(Source::Fixed(position)) => input.fixed.get(position).map(|fixed| fixed.manifest.clone()),
            Some(Source::Rust(position)) => input.available_rust.get(position).map(|rust| rust.manifest.clone()),
            Some(Source::Npm { npm, by, asked }) => {
                let key = (package.clone(), version.clone());
                let manifest = match self.manifests.get(&key) {
                    Some(manifest) => manifest.clone(),
                    None => {
                        let manifest = self.load(&npm, version)?;
                        self.manifests.insert(key, manifest.clone());
                        manifest
                    }
                };
                if manifest.name != package.as_str() {
                    let other = clip(&manifest.name);
                    if asked {
                        self.renamed.insert((package.clone(), version.clone(), other.clone()));
                        return Ok(Dependencies::Unavailable(format!("is the package {other}")));
                    }
                    return Err(SolveError {
                        code: "npm_name_mismatch",
                        text: format!("{}@{version} is the package {other}, but {by} gives it as the package {package}", npm.as_str()),
                    });
                }
                Some(manifest)
            }
            Some(Source::Removed) => return Ok(Dependencies::Available(Vec::new().into_iter().collect())),
            None => None,
        };
        let Some(manifest) = manifest else {
            return Err(SolveError { code: "no_solution", text: format!("the solve has no source for the package {package}") });
        };
        match self.peers(package, version, &manifest) {
            Ok(dependencies) => Ok(Dependencies::Available(dependencies.into_iter().collect())),
            // A refusal that belongs to this version makes only this version unavailable, so the solve can take another
            // one; with no version left, the `no_solution` text holds the reason.
            Err(error) if VERSION_REFUSALS.contains(&error.code) => Ok(Dependencies::Unavailable(error.to_string())),
            Err(error) => Err(error),
        }
    }

    /// The manifest of a selected package.
    fn manifest_of(&self, package: &PackageName, version: &PackageVersion) -> Option<&CompiledManifest> {
        let input = self.input;
        match self.sources.get(package)? {
            Source::Fixed(position) => input.fixed.get(*position).map(|fixed| &fixed.manifest),
            Source::Rust(position) => input.available_rust.get(*position).map(|rust| &rust.manifest),
            Source::Npm { .. } => self.manifests.get(&(package.clone(), version.clone())),
            Source::Removed => None,
        }
    }

    /// The optional peers of the selected packages.
    fn optional_peers_of(&self, selected: &BTreeMap<PackageName, PackageVersion>) -> BTreeSet<PackageName> {
        selected
            .iter()
            .filter_map(|(package, version)| self.manifest_of(package, version))
            .flat_map(|manifest| manifest.optional_peers.iter())
            .filter_map(|peer| PackageName::parse(peer).ok())
            .collect()
    }

    /// The first dependant (by name) of `package` among the selected packages.
    fn dependant_of(&self, package: &PackageName, selected: &BTreeMap<PackageName, PackageVersion>) -> Option<String> {
        let target = Node::Package(package.clone());
        self.edges
            .keys()
            .filter(|(_, _, dependency)| *dependency == target)
            .filter_map(|(dependant, version, _)| match dependant {
                Node::Package(dependant) if selected.get(dependant) == Some(version) => Some(dependant.as_str().to_owned()),
                Node::Root | Node::Binary | Node::Package(_) => None,
            })
            .min()
    }

    /// The solution of the selected packages.
    fn solution(&self, selected: &BTreeMap<PackageName, PackageVersion>) -> Result<Solution, SolveError> {
        let mut chosen = Vec::new();
        let mut rust = Vec::new();
        let mut warnings = BTreeSet::new();
        for (package, other_version, other) in &self.renamed {
            // Only a version above the chosen one was passed over for its name: a lower one is not a fact of this answer.
            if let (Some(chosen), Some(Source::Npm { npm, .. })) = (selected.get(package), self.sources.get(package))
                && other_version > chosen
            {
                warnings.insert(format!("npm_name_changed: {}@{other_version} is the package {other}, not {package}", npm.as_str()));
            }
        }
        for (package, version) in selected {
            let reason = || match self.dependant_of(package, selected) {
                Some(dependant) => Ok(ChosenReason::PeerOf(dependant)),
                None => Err(SolveError { code: "no_solution", text: format!("the solve chose the package {package} with no dependant") }),
            };
            match self.sources.get(package) {
                Some(Source::Npm { npm, asked, .. }) => {
                    let Some(manifest) = self.manifests.get(&(package.clone(), version.clone())) else {
                        return Err(SolveError {
                            code: "no_solution",
                            text: format!("the solve chose {package}@{version} with no manifest"),
                        });
                    };
                    if self.deprecated.contains(&(package.clone(), version.clone())) {
                        warnings.insert(format!("npm_deprecated: {}@{version} is deprecated", npm.as_str()));
                    }
                    let reason = if *asked { ChosenReason::Asked } else { reason()? };
                    chosen.push(Chosen {
                        package: package.clone(),
                        npm: npm.clone(),
                        version: version.clone(),
                        manifest: manifest.clone(),
                        reason,
                    });
                }
                Some(Source::Rust(_)) => rust.push((package.clone(), reason()?)),
                Some(Source::Fixed(_) | Source::Removed) | None => {}
            }
        }
        Ok(Solution { chosen, rust, warnings: warnings.into_iter().collect() })
    }
}

/// The `DependencyProvider` of pubgrub over a [`State`].
struct Provider<'a, 'b> {
    state: Mutex<State<'a, 'b>>,
}

impl<'a, 'b> Provider<'a, 'b> {
    fn lock(&self) -> MutexGuard<'_, State<'a, 'b>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl DependencyProvider for Provider<'_, '_> {
    type P = Node;
    type V = PackageVersion;
    type VS = Set;
    type M = String;
    type Priority = (Reverse<usize>, Reverse<Node>);
    type Err = SolveError;

    /// The package with the fewest candidates in range first, then the name.
    fn prioritize(&self, package: &Node, range: &Set, _: &PackageResolutionStatistics) -> Self::Priority {
        let state = self.lock();
        let count =
            state.candidates.get(package).map_or(0, |candidates| candidates.iter().filter(|version| range.contains(*version)).count());
        (Reverse(count), Reverse(package.clone()))
    }

    /// The first candidate in the order of ruling 10 that is in `range`.
    fn choose_version(&self, package: &Node, range: &Set) -> Result<Option<PackageVersion>, SolveError> {
        let state = self.lock();
        Ok(state.candidates.get(package).and_then(|candidates| candidates.iter().find(|version| range.contains(*version)).cloned()))
    }

    fn get_dependencies(&self, package: &Node, version: &PackageVersion) -> Result<Dependencies<Node, Set, String>, SolveError> {
        let mut state = self.lock();
        match package {
            Node::Root => Ok(Dependencies::Available(state.root_dependencies().into_iter().collect())),
            Node::Binary => Ok(Dependencies::Available(Vec::new().into_iter().collect())),
            Node::Package(package) => state.dependencies(package, version),
        }
    }

    /// Counts the steps (ruling 29: a counter, no clock).
    fn should_cancel(&self) -> Result<(), SolveError> {
        let mut state = self.lock();
        state.steps += 1;
        if state.steps > state.budget.steps {
            return Err(stopped(format!("the solve stopped after {} steps", state.budget.steps)));
        }
        Ok(())
    }
}

/// The formatter of the `no_solution` text (pre-flight F21): each edge with the range text that the dependant wrote.
struct Explain<'s, 'a, 'b> {
    state: &'s State<'a, 'b>,
}

/// The most versions that a set text lists.
const LISTED_VERSIONS: usize = 8;

impl Explain<'_, '_, '_> {
    /// The candidates of `node` in `set`, from the lowest.
    fn versions(&self, node: &Node, set: &Set) -> Vec<&PackageVersion> {
        let mut versions: Vec<&PackageVersion> =
            self.state.candidates.get(node).map_or_default(Vec::as_slice).iter().filter(|version| set.contains(*version)).collect();
        versions.sort();
        versions.dedup();
        versions
    }

    /// The versions of `set` as text: `=1.0.0`, or a list.
    fn set_text(&self, node: &Node, set: &Set) -> String {
        let versions = self.versions(node, set);
        match versions.as_slice() {
            [] => "with no version".to_owned(),
            [one] => format!("={one}"),
            many => {
                let listed: Vec<String> = many.iter().take(LISTED_VERSIONS).map(ToString::to_string).collect();
                let more = many.len().saturating_sub(LISTED_VERSIONS);
                if more > 0 { format!("{} and {more} more", listed.join(", ")) } else { listed.join(", ") }
            }
        }
    }

    /// A node with its versions; the request has no version.
    fn node_text(&self, node: &Node, set: &Set) -> String {
        match node {
            Node::Root => node.to_string(),
            Node::Binary | Node::Package(_) => format!("{node} {}", self.set_text(node, set)),
        }
    }

    /// Why no version of `node` fits: the version that stays, or the uninstall.
    fn none_fits(&self, node: &Node) -> String {
        match node {
            Node::Binary => format!(": the binary is ={}", self.state.input.binary),
            Node::Package(package) => match self.state.sources.get(package) {
                Some(Source::Fixed(_)) => {
                    let version = self.state.candidates.get(node).and_then(|candidates| candidates.first());
                    version.map_or_default(|version| format!(": {package} is installed and stays at ={version}"))
                }
                Some(Source::Removed) => format!(": the operation uninstalls {package}"),
                Some(Source::Rust(_) | Source::Npm { .. }) | None => String::new(),
            },
            Node::Root => String::new(),
        }
    }

    fn edge(&self, dependant: &Node, dependant_set: &Set, dependency: &Node, dependency_set: &Set) -> String {
        let written: BTreeSet<Option<&String>> = self
            .versions(dependant, dependant_set)
            .into_iter()
            .map(|version| self.state.edges.get(&(dependant.clone(), version.clone(), dependency.clone())))
            .collect();
        let wanted = match written.iter().next() {
            Some(Some(text)) if written.len() == 1 => (*text).clone(),
            _ => self.set_text(dependency, dependency_set),
        };
        let mut line = format!("{} needs {dependency} {wanted}", self.node_text(dependant, dependant_set));
        if self.versions(dependency, dependency_set).is_empty() {
            line.push_str(&format!(" (no version of {dependency} fits{})", self.none_fits(dependency)));
        }
        line
    }
}

impl ReportFormatter<Node, Set, String> for Explain<'_, '_, '_> {
    type Output = String;

    fn format_external(&self, external: &External<Node, Set, String>) -> String {
        match external {
            External::FromDependencyOf(dependant, dependant_set, dependency, dependency_set) => {
                self.edge(dependant, dependant_set, dependency, dependency_set)
            }
            External::NotRoot(..) | External::NoVersions(..) | External::Custom(..) => external.to_string(),
        }
    }

    fn format_terms(&self, terms: &Map<Node, Term<Set>>) -> String {
        let terms: Vec<(&Node, &Term<Set>)> = terms.iter().collect();
        match terms.as_slice() {
            [] => "version solving failed".to_owned(),
            [(Node::Root, Term::Positive(_))] => "no set of versions meets the request".to_owned(),
            [(node, Term::Positive(set))] => format!("{} is forbidden", self.node_text(node, set)),
            [(node, Term::Negative(set))] => format!("{} is mandatory", self.node_text(node, set)),
            [(dependant, Term::Positive(dependant_set)), (dependency, Term::Negative(dependency_set))]
            | [(dependency, Term::Negative(dependency_set)), (dependant, Term::Positive(dependant_set))] => {
                self.edge(dependant, dependant_set, dependency, dependency_set)
            }
            many => {
                let parts: Vec<String> = many
                    .iter()
                    .map(|(node, term)| match term {
                        Term::Positive(set) => self.node_text(node, set),
                        Term::Negative(set) => format!("{node} not {}", self.set_text(node, set)),
                    })
                    .collect();
                format!("{} are incompatible", parts.join(", "))
            }
        }
    }

    fn explain_both_external(
        &self,
        first: &External<Node, Set, String>,
        second: &External<Node, Set, String>,
        terms: &Map<Node, Term<Set>>,
    ) -> String {
        format!("Because {} and {}, {}.", self.format_external(first), self.format_external(second), self.format_terms(terms))
    }

    fn explain_both_ref(
        &self,
        first_id: usize,
        first: &Derived<Node, Set, String>,
        second_id: usize,
        second: &Derived<Node, Set, String>,
        terms: &Map<Node, Term<Set>>,
    ) -> String {
        format!(
            "Because {} ({first_id}) and {} ({second_id}), {}.",
            self.format_terms(&first.terms),
            self.format_terms(&second.terms),
            self.format_terms(terms)
        )
    }

    fn explain_ref_and_external(
        &self,
        id: usize,
        derived: &Derived<Node, Set, String>,
        external: &External<Node, Set, String>,
        terms: &Map<Node, Term<Set>>,
    ) -> String {
        format!(
            "Because {} ({id}) and {}, {}.",
            self.format_terms(&derived.terms),
            self.format_external(external),
            self.format_terms(terms)
        )
    }

    fn and_explain_external(&self, external: &External<Node, Set, String>, terms: &Map<Node, Term<Set>>) -> String {
        format!("And because {}, {}.", self.format_external(external), self.format_terms(terms))
    }

    fn and_explain_ref(&self, id: usize, derived: &Derived<Node, Set, String>, terms: &Map<Node, Term<Set>>) -> String {
        format!("And because {} ({id}), {}.", self.format_terms(&derived.terms), self.format_terms(terms))
    }

    fn and_explain_prior_and_external(
        &self,
        prior: &External<Node, Set, String>,
        external: &External<Node, Set, String>,
        terms: &Map<Node, Term<Set>>,
    ) -> String {
        format!("And because {} and {}, {}.", self.format_external(prior), self.format_external(external), self.format_terms(terms))
    }
}

/// The union of `versions`, built in halves so that a long list costs `n log n`.
fn union_of(mut versions: Vec<PackageVersion>) -> Set {
    fn build(versions: &[PackageVersion]) -> Set {
        match versions {
            [] => Ranges::empty(),
            [one] => Ranges::singleton(one.clone()),
            many => {
                let (low, high) = many.split_at(many.len() / 2);
                build(low).union(&build(high))
            }
        }
    }
    versions.sort();
    versions.dedup();
    build(&versions)
}

/// The candidates in the order of ruling 10: the `latest` version, then the others that are not deprecated from the
/// highest, then the deprecated ones from the highest. The solver sorts them itself, so a list of another order, or with a
/// version twice, gives the same answer.
fn in_pick_order(mut listed: Vec<NpmCandidate>) -> Vec<PackageVersion> {
    listed.sort_by(|left, right| {
        (Reverse(left.latest), left.deprecated, Reverse(&left.version)).cmp(&(
            Reverse(right.latest),
            right.deprecated,
            Reverse(&right.version),
        ))
    });
    let mut versions: Vec<PackageVersion> = listed.into_iter().map(|candidate| candidate.version).collect();
    // The text is the key: a `PackageVersion` has interior mutability, so it is no key of a set.
    let mut seen = BTreeSet::new();
    versions.retain(|version| seen.insert(version.to_string()));
    versions
}

/// `package_name_taken` for two sources that give two npm names for one package name. The two parties come in the order of
/// their labels, so the text is the same whichever the solve read first.
fn name_taken(package: &PackageName, first: (&str, &NpmName), second: (&str, &NpmName)) -> SolveError {
    let mut parties = [(first.0, first.1.as_str()), (second.0, second.1.as_str())];
    parties.sort_unstable();
    let [(by_low, npm_low), (by_high, npm_high)] = parties;
    SolveError {
        code: "package_name_taken",
        text: format!("{package}: {by_low} gives the npm package {npm_low}, and {by_high} gives {npm_high}"),
    }
}

/// The `no_solution` error of a budget.
fn stopped(text: String) -> SolveError {
    SolveError { code: "no_solution", text }
}

fn package_name(text: &str) -> Result<PackageName, SolveError> {
    PackageName::parse(text).map_err(|error| SolveError { code: "manifest_name", text: clip(&error.to_string()) })
}

fn bad_peer_source(dependant: &PackageName, message: &str) -> SolveError {
    SolveError { code: "manifest_peer_sources", text: format!("{dependant}: peerSources: {message}") }
}

fn manifest_version(manifest: &CompiledManifest) -> Result<PackageVersion, SolveError> {
    PackageVersion::parse(&manifest.version)
        .map_err(|error| SolveError { code: error.code(), text: format!("{}: {}", clip(&manifest.name), clip(&error.to_string())) })
}

fn request_text(request: &Request) -> String {
    match request {
        Request::Range(range) => clip(range.as_str()),
        Request::Tag(tag) => clip(tag),
    }
}
