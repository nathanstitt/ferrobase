//! The npm dependency resolver (rulings 4, 5, 15, 29).
//!
//! The walk goes breadth by breadth from the roots, each breadth in name order. An edge goes, in order: nowhere for a
//! bundled name; to a refusal (or no peer edge) for a Ferrobase package; to the app for a pin; to a locked row that
//! satisfies it (with its locked edges, not walked again); to a row already chosen in this resolve; else to the version
//! that the packument picks. Peers are decided after the regular edges, one version of each name for the whole set.
//!
//! A git edge (lane git) goes nowhere else: never to a pin or a registry row, and no range or peer goes to a git row
//! (R3). It goes to the locked commit of a locked edge with the same spec text (P4), else to the tree that the spec
//! picks now; each commit is its own row (R2). Its fetch is trusted only below a trusted git row (R6).

use std::collections::{BTreeMap, BTreeSet};
use std::mem;
use std::sync::Arc;

use ferrobase_data::{GitIdentity, LockRow, PackageName};

use super::git::{GitRepo, GitSpec, GitTree, Trust, git_trust};
use super::row_key::{RowId, RowKey, edge_id, row_id, row_label};
use super::{
    DepSpec, Edge, EdgeTarget, FetchError, NpmError, NpmName, NpmRange, NpmVersion, Packument, Platform, Request, VersionMeta, clip,
    edges_json, parse_edges,
};

/// The most npm names (packuments) that one resolve reads (ruling 29).
const MAX_NAMES: usize = 2_000;
/// The most rows of one resolve (ruling 29).
const MAX_ROWS: usize = 10_000;
/// The most passes of one resolve (ruling 29): each pass after the first drops an optional branch or picks a peer again.
const MAX_PASSES: usize = 64;

/// A framework pin (ruling 5): a name of the app's root `dependencies` and the version in `<app>/node_modules`.
#[derive(Debug, Clone)]
pub struct AppPin {
    /// The npm name.
    pub name: NpmName,
    /// The version that the app holds.
    pub version: NpmVersion,
}

/// The packuments that the resolver reads (the binary fetches them; a test gives a map).
pub trait Metadata {
    /// Called with each breadth, sorted, before its packuments are read (ruling 25). Default: nothing.
    fn prefetch(&mut self, _names: &[NpmName]) {}
    /// The packument of `name`.
    ///
    /// # Errors
    /// The fetch error.
    fn packument(&mut self, name: &NpmName) -> Result<Arc<Packument>, FetchError>;
    /// The tree of a git dependency, fetched with `trust` (R6: `Untrusted` sends no token and reaches no private
    /// origin). The resolver asks each spec and trust once per resolve. An implementation holds one `GitWork` for the
    /// whole resolve, so that its repo and time budgets count over all the git fetches of the resolve. Default: no git
    /// source.
    ///
    /// # Errors
    /// The fetch error (the code and the text of the `NpmError` of the loader).
    fn git_tree(&mut self, _spec: &GitSpec, _trust: Trust) -> Result<Arc<GitTree>, FetchError> {
        Err(FetchError { code: "git_fetch_failed", message: "this resolve has no git source".into() })
    }
}

/// A fixed map of packuments: a name that is not in it is `npm_not_found`.
impl Metadata for BTreeMap<NpmName, Arc<Packument>> {
    fn packument(&mut self, name: &NpmName) -> Result<Arc<Packument>, FetchError> {
        self.get(name).cloned().ok_or_else(|| FetchError { code: "npm_not_found", message: format!("{} is not in the map", name.as_str()) })
    }
}

/// A Ferrobase package from npm whose npm dependencies the resolver resolves.
#[derive(Debug, Clone)]
pub struct DepsRoot {
    /// The Ferrobase package name.
    pub package: PackageName,
    /// The npm name.
    pub npm: NpmName,
    /// The version that the operation chose; for a git root, the `meta` of its tree.
    pub meta: VersionMeta,
    /// The tree of a package from git: its row has the key `RowKey::Git`, the tree value as its integrity and
    /// `git+https://<identity>` as `resolved`, and its git dependencies are fetched `Trusted`. `None` for a package
    /// from the registry.
    pub git: Option<Arc<GitTree>>,
}

/// The input of `resolve_deps`.
pub struct DepsInput<'a> {
    /// The packages whose dependencies the operation resolves.
    pub roots: &'a [DepsRoot],
    /// The framework pins of the app.
    pub pins: &'a [AppPin],
    /// The rows of the lockfile now.
    pub locked: &'a [LockRow],
    /// The npm operator packages that the operation keeps: their locked root rows (`package` set) and each row that
    /// they reach are in the result unchanged.
    pub kept: &'a [PackageName],
    /// The npm names of the Ferrobase packages of the set (installed, chosen, values of `peerSources`).
    pub package_npm_names: &'a BTreeSet<NpmName>,
    /// The installed packages from git whose record says that they are trusted (R6): the roots of the lock whose git rows
    /// a trusted fetch may load.
    pub trusted: &'a BTreeSet<String>,
    /// The platform of the server.
    pub platform: &'a Platform,
}

/// The lock rows of the new set (each root with `package` set, then each dependency), sorted, and the warnings.
#[derive(Debug, Clone)]
pub struct Resolved {
    /// The rows, sorted by [`RowId`]: name, then the version text, then the git identity.
    pub rows: Vec<LockRow>,
    /// The warnings (ruling 24), sorted.
    pub warnings: Vec<String>,
    /// Each git row of the result that this resolve fetched (the git roots too; a reused locked git row is not
    /// fetched): `(name, <host>/<repo>, sha, token)`, with `token` true when the fetch sent a token (R6). Sorted.
    pub git_fetches: Vec<(String, String, String, bool)>,
    /// The trusted git roots of the new set (R6): the kept packages that are recorded as trusted, and the roots whose
    /// tree a trusted fetch gave. The apply fetches by this set, so it has one rule, here.
    pub trusted_roots: BTreeSet<String>,
}

/// A refusal of the resolver: a public code and each failed edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepsRefusal {
    /// The public code.
    pub code: &'static str,
    /// Each failed edge, `<from>@<version> → <name>@<spec>: <reason>`, sorted.
    pub details: Vec<String>,
}

impl DepsRefusal {
    fn one(code: &'static str, detail: String) -> DepsRefusal {
        DepsRefusal { code, details: vec![detail] }
    }
}

/// Resolves the npm dependencies of `roots` with rulings 4, 5, 15 and 29. Pure but for `meta`.
///
/// # Errors
/// `npm_spec_unsupported`, `npm_no_version`, `npm_peer_conflict`, `npm_platform`, `npm_dependency_is_package`,
/// `npm_integrity_missing`, `npm_case_conflict`, `npm_too_large` (a budget; a git tree counts in the name budget),
/// `git_spec`, `git_spec_unsupported` (also a git peer spec), `git_name_mismatch`, and a `FetchError` code of a
/// required dependency (of a git tree too: `git_not_found`, `git_too_many`, `git_too_large`, ...).
pub fn resolve_deps(input: &DepsInput<'_>, meta: &mut dyn Metadata) -> Result<Resolved, DepsRefusal> {
    // The first pass starts from the trusted git rows of the kept trusted packages: each pass adds the whole locked
    // closure of a kept package, so each of those rows is in the set that the pass finds, and a resolve with no git root
    // (an npm-only command) needs no second pass for them.
    let kept_trusted: BTreeSet<String> =
        input.kept.iter().map(|package| package.as_str().to_owned()).filter(|name| input.trusted.contains(name)).collect();
    let mut retry = Retry { trusted: git_trust(input.locked, &kept_trusted), ..Retry::default() };
    // A pass ends in `Again` when it adds an optional edge to drop or a peer name to pick again (each only once, so those
    // passes end), or when the trusted git rows of its graph are not the set that it used (`raise`, `trust_moved`; that
    // set can grow and shrink, so only the budget bounds it). The pass budget bounds the work that a crafted registry or forge
    // can cause (ruling 29); past it the resolve fails closed with `npm_too_large`.
    for _ in 0..MAX_PASSES {
        let mut resolver = Resolver::new(input, &mut *meta, retry);
        resolver.add_kept()?;
        resolver.add_roots()?;
        loop {
            resolver.walk()?;
            if !resolver.decide_peers(false)? {
                break;
            }
        }
        resolver.decide_peers(true)?;
        match resolver.finish()? {
            Pass::Done(resolved) => return Ok(resolved),
            Pass::Again(next) => retry = next,
        }
    }
    Err(DepsRefusal::one("npm_too_large", format!("the resolve needs more than {MAX_PASSES} passes (the pass budget of one resolve)")))
}

/// A row key: the npm name and the [`RowKey`] (a git row and a registry row of one version are two keys).
type Key = RowId;

/// The key of the registry row `name@version`.
fn registry_key(name: &str, version: &str) -> Key {
    (name.to_owned(), RowKey::Registry(version.to_owned()))
}

/// What a pass carries to the next pass of one resolve.
#[derive(Default)]
struct Retry {
    /// The optional edges `(row, entry)` that a failure below them dropped.
    excluded: BTreeSet<(Key, String)>,
    /// One `npm_optional_skipped` warning for each dropped edge.
    dropped: BTreeSet<String>,
    /// For a peer name picked again, every constraint that the earlier pass collected for it.
    hints: BTreeMap<NpmName, Vec<Constraint>>,
    /// The packuments read (the name budget counts them over all passes).
    cache: BTreeMap<NpmName, Arc<Packument>>,
    /// The git trees asked, by spec text and trust (true for `Trusted`), and the failures: each is fetched once over
    /// all passes, and the name budget counts them with the packuments (C3).
    trees: BTreeMap<(String, bool), Result<Arc<GitTree>, FetchError>>,
    /// The git rows that the last pass found trusted (`git_trust` of its rows, RL11, and each row that a trusted edge
    /// reached): in this pass an untrusted edge to one of them fetches it trusted, or may reuse its trusted locked row.
    /// A pass whose rows give another set runs again with that set, so the trust of a row (and the fetches below it)
    /// is a fixed point of the graph, not of the walk order.
    trusted: BTreeSet<Key>,
}

/// The end of one pass.
enum Pass {
    Done(Resolved),
    Again(Retry),
}

/// A failed required edge and the row that has it.
struct Failure {
    code: &'static str,
    detail: String,
    from: Key,
    /// The peer name of an `npm_peer_conflict`: the entries of one conflict fail together.
    group: Option<NpmName>,
}

/// Why one edge failed: a public code and a reason.
struct Fail {
    code: &'static str,
    reason: String,
}

impl Fail {
    fn new(code: &'static str, reason: impl Into<String>) -> Fail {
        Fail { code, reason: reason.into() }
    }
}

impl From<NpmError> for Fail {
    fn from(error: NpmError) -> Fail {
        Fail { code: error.code, reason: error.message }
    }
}

impl From<FetchError> for Fail {
    fn from(error: FetchError) -> Fail {
        Fail { code: error.code, reason: error.message }
    }
}

/// A sound row of the lock: its version and edges read, every row that it reaches in the lock.
struct LockedRow {
    row: LockRow,
    version: NpmVersion,
    dependencies: BTreeMap<String, Edge>,
    peers: BTreeMap<String, Edge>,
}

/// The lock rows of a pass and its git fetches `(name, <host>/<repo>, sha, token)`.
type LockRows = (Vec<LockRow>, Vec<(String, String, String, bool)>);

/// An edge of a row of this resolve, and whether only an optional entry asked for it.
type Edges = BTreeMap<String, (Edge, bool)>;

/// A row of the result.
enum Node {
    /// A row that this resolve picked (and walks). A git row has its identity, `resolved` `git+https://<identity>`, the
    /// trust of its fetch (its git edges are fetched `Trusted` only when it is `Trusted`), and whether the fetch sent a
    /// token; a registry row has no identity, the tarball URL, `Untrusted` and no token.
    Fresh {
        meta: Box<VersionMeta>,
        integrity: String,
        package: Option<String>,
        dependencies: Edges,
        peers: Edges,
        walked: bool,
        git: Option<GitIdentity>,
        resolved: String,
        trust: Trust,
        token: bool,
    },
    /// A row of the lock, unchanged but for `optional`.
    Locked(Key),
}

/// A peer entry that waits for the peer decision of its name.
struct PeerRequest {
    from: Key,
    key: String,
    spec: String,
    target: NpmName,
    alias: bool,
    request: Request,
    optional: bool,
}

/// The constraints of a peer group, or each entry whose tag failed.
type GroupConstraints = Result<Vec<Constraint>, Vec<(usize, Fail)>>;

/// What one peer entry asks of a version.
#[derive(Clone)]
enum Constraint {
    Range(NpmRange),
    Exact(NpmVersion),
}

impl Constraint {
    fn fits(&self, version: &NpmVersion) -> bool {
        match self {
            Constraint::Range(range) => range.satisfies(version),
            Constraint::Exact(exact) => exact == version,
        }
    }
}

struct Resolver<'a, 'm> {
    input: &'a DepsInput<'a>,
    meta: &'m mut dyn Metadata,
    pins: BTreeMap<NpmName, NpmVersion>,
    lock: BTreeMap<Key, LockedRow>,
    lock_versions: BTreeMap<String, Vec<NpmVersion>>,
    /// The git rows of the lock that a trusted fetch made (`git_trust`, RL11). Each one in the result that no trusted
    /// path of this resolve reaches is fetched again untrusted at the end (`verify_locked`), whatever path added it.
    lock_trusted: BTreeSet<Key>,
    retry: Retry,
    /// A peer name must be picked again: the pass ends with `Again`.
    again: bool,
    rows: BTreeMap<Key, Node>,
    chosen: BTreeMap<String, Vec<NpmVersion>>,
    frontier: Vec<Key>,
    requests: Vec<PeerRequest>,
    decided: BTreeMap<NpmName, String>,
    /// The peer versions that kept and reused locked rows point to, by name.
    forced: BTreeMap<String, BTreeSet<String>>,
    failures: Vec<Failure>,
    warnings: BTreeSet<String>,
}

impl<'a, 'm> Resolver<'a, 'm> {
    fn new(input: &'a DepsInput<'a>, meta: &'m mut dyn Metadata, retry: Retry) -> Resolver<'a, 'm> {
        let pins = input.pins.iter().map(|pin| (pin.name.clone(), pin.version.clone())).collect();
        let lock = sound_lock(input.locked);
        let mut lock_versions: BTreeMap<String, Vec<NpmVersion>> = BTreeMap::new();
        for ((name, key), locked) in &lock {
            // A locked root of a Ferrobase package is never the row of a dependency edge, and a git row never answers a
            // range (R3, P4): only a git edge reaches it.
            if locked.row.package.is_none() && matches!(key, RowKey::Registry(_)) {
                insert_sorted(lock_versions.entry(name.clone()).or_default(), &locked.version);
            }
        }
        Resolver {
            input,
            meta,
            pins,
            lock,
            lock_versions,
            lock_trusted: git_trust(input.locked, input.trusted),
            retry,
            again: false,
            rows: BTreeMap::new(),
            chosen: BTreeMap::new(),
            frontier: Vec::new(),
            requests: Vec::new(),
            decided: BTreeMap::new(),
            forced: BTreeMap::new(),
            failures: Vec::new(),
            warnings: BTreeSet::new(),
        }
    }

    /// Each kept package's locked root and each row that it reaches.
    fn add_kept(&mut self) -> Result<(), DepsRefusal> {
        let mut kept: Vec<&PackageName> = self.input.kept.iter().collect();
        kept.sort();
        for package in kept {
            let found = self.input.locked.iter().find(|row| row.package.as_deref() == Some(package.as_str()));
            let Some(row) = found else {
                return Err(DepsRefusal::one("npm_metadata", format!("the lock has no root row of the kept package {package}")));
            };
            let key = row_id(row);
            if !self.lock.contains_key(&key) {
                return Err(DepsRefusal::one(
                    "npm_metadata",
                    format!("the lock rows that the kept package {package} reaches are not whole or not readable"),
                ));
            }
            self.add_locked(key)?;
        }
        Ok(())
    }

    fn add_roots(&mut self) -> Result<(), DepsRefusal> {
        let mut roots: Vec<(Key, &DepsRoot)> = self.input.roots.iter().map(|root| (root_key(root), root)).collect();
        roots.sort_by(|left, right| left.0.cmp(&right.0));
        for (key, root) in roots {
            if self.rows.contains_key(&key) {
                continue;
            }
            let git = root.git.as_deref();
            // The git edges of a git root are fetched with the trust of its tree (R6): trusted for a spec of the operator,
            // untrusted for the git `peerSources` of a registry package.
            let checked = match git {
                Some(tree) if tree.name != root.npm => Err(name_mismatch(root.npm.as_str(), tree)),
                _ => self.checked(&root.npm, &root.meta, git),
            };
            match checked {
                Ok(integrity) => {
                    let package = Some(root.package.as_str().to_owned());
                    self.add_fresh(&root.npm, root.meta.clone(), integrity, package, git.map(|tree| (tree, tree.trust)))?;
                }
                Err(fail) => {
                    let detail = format!("{}: {}", meta_label(&key, &root.meta), fail.reason);
                    self.failures.push(Failure { code: fail.code, detail, from: key, group: None });
                }
            }
        }
        let failures = mem::take(&mut self.failures);
        refuse(failures)
    }

    /// The platform rule and the integrity of a version that is not yet a row: for a git row the tree value, never
    /// `VersionMeta::integrity` (which refuses `ftree-sha512-`).
    fn checked(&self, name: &NpmName, meta: &VersionMeta, git: Option<&GitTree>) -> Result<String, Fail> {
        if !self.input.platform.matches(meta) {
            let platform = self.input.platform;
            return Err(Fail::new(
                "npm_platform",
                format!(
                    "{}@{} is for os {}, cpu {}, libc {}; this server is {} {} {}",
                    name.as_str(),
                    meta.version.as_str(),
                    clip(&format!("{:?}", meta.os)),
                    clip(&format!("{:?}", meta.cpu)),
                    clip(&format!("{:?}", meta.libc)),
                    platform.os,
                    platform.cpu,
                    platform.libc.as_deref().unwrap_or("-")
                ),
            ));
        }
        match git {
            Some(tree) => Ok(tree.integrity.to_text()),
            None => Ok(meta.integrity(name)?.to_sri()),
        }
    }

    /// Walks breadth by breadth until no row waits. A failed edge does not stop the walk: only the whole graph says
    /// whether it is under an optional edge.
    fn walk(&mut self) -> Result<(), DepsRefusal> {
        while !self.frontier.is_empty() && !self.again {
            let mut breadth = mem::take(&mut self.frontier);
            breadth.sort();
            breadth.dedup();
            self.prefetch_breadth(&breadth);
            for key in &breadth {
                self.expand(key)?;
            }
        }
        Ok(())
    }

    /// The names of the breadth whose packuments the walk will read (before the breadth changes the set).
    fn prefetch_breadth(&mut self, breadth: &[Key]) {
        let mut names = BTreeSet::new();
        for key in breadth {
            let Some(Node::Fresh { meta, .. }) = self.rows.get(key) else {
                continue;
            };
            for (entry, (spec, _)) in regular_entries(meta) {
                names.extend(self.needs_packument(entry, spec));
            }
        }
        self.prefetch(names);
    }

    fn prefetch(&mut self, names: BTreeSet<NpmName>) {
        let names: Vec<NpmName> = names.into_iter().filter(|name| !self.retry.cache.contains_key(name)).collect();
        if !names.is_empty() {
            self.meta.prefetch(&names);
        }
    }

    /// The name whose packument an entry will read now: the target when only the packument can answer it. A reused
    /// locked row reads none; one for another platform is resolved again from its packument.
    fn needs_packument(&self, entry: &str, spec: &str) -> Option<NpmName> {
        let (Ok(key), Ok(spec)) = (NpmName::parse(entry), DepSpec::parse(spec)) else {
            return None;
        };
        // A git spec reads no packument.
        let (target, request) = spec.target(&key)?;
        if self.input.package_npm_names.contains(target) {
            return None;
        }
        if let Request::Range(range) = &request {
            if self.pins.get(target).is_some_and(|pin| range.satisfies(pin)) {
                return None;
            }
            let locked = self.best_locked(target, range);
            let reused = locked.is_some_and(|version| self.locked_fits_platform(&registry_key(target.as_str(), &version)));
            if reused || self.best_chosen(target, range).is_some() {
                return None;
            }
        }
        Some(target.clone())
    }

    /// Resolves the regular entries of a fresh row and collects its peer entries. A name in both `dependencies` and
    /// `peerDependencies` gives one edge, the regular one (npm's Arborist).
    fn expand(&mut self, key: &Key) -> Result<(), DepsRefusal> {
        let Some(Node::Fresh { meta, walked: false, .. }) = self.rows.get(key) else {
            return Ok(());
        };
        let meta = meta.clone();
        let label = self.label(key);
        let regular = regular_entries(&meta);
        let peer_entries: Vec<(&String, &String)> = meta
            .peer_dependencies
            .iter()
            .filter(|(entry, _)| !regular.contains_key(entry.as_str()) && !meta.bundled.contains(*entry))
            .collect();
        let mut dependencies = Edges::new();
        for (entry, (spec, optional)) in regular {
            if self.retry.excluded.contains(&(key.clone(), entry.to_owned())) {
                continue;
            }
            match self.resolve_edge(key, &label, entry, spec)? {
                Ok(edge) => {
                    dependencies.insert(entry.to_owned(), (edge, optional));
                }
                Err(fail) => self.edge_failed(key, entry, spec, optional, fail),
            }
        }
        let mut peers = Edges::new();
        for (entry, spec) in peer_entries {
            if self.retry.excluded.contains(&(key.clone(), entry.clone())) {
                continue;
            }
            let optional = meta.optional_peers.contains(entry);
            match self.peer_entry(key, &label, entry, spec, optional)? {
                Ok(Some(edge)) => {
                    peers.insert(entry.clone(), (edge, optional));
                }
                Ok(None) => {}
                Err(fail) => self.edge_failed(key, entry, spec, optional, fail),
            }
        }
        if let Some(Node::Fresh { dependencies: stored, peers: stored_peers, walked, .. }) = self.rows.get_mut(key) {
            *stored = dependencies;
            *stored_peers = peers;
            *walked = true;
        }
        Ok(())
    }

    /// A failed edge: a refusal detail, or the warning of a skipped optional entry.
    fn edge_failed(&mut self, from: &Key, entry: &str, spec: &str, optional: bool, fail: Fail) {
        let text = format!("{} → {}@{}: {}", self.label(from), clip(entry), clip(spec), fail.reason);
        if optional {
            self.warnings.insert(format!("npm_optional_skipped: {text}"));
        } else {
            self.failures.push(Failure { code: fail.code, detail: text, from: from.clone(), group: None });
        }
    }

    /// The edge of one regular entry; the outer error is a budget.
    fn resolve_edge(&mut self, from: &Key, label: &str, entry: &str, spec_text: &str) -> Result<Result<Edge, Fail>, DepsRefusal> {
        let key = match NpmName::parse(entry) {
            Ok(key) => key,
            Err(error) => return Ok(Err(error.into())),
        };
        let spec = match DepSpec::parse(spec_text) {
            Ok(spec) => spec,
            Err(error) => return Ok(Err(error.into())),
        };
        // A git edge never checks a pin (R3).
        let (target, request) = match (&spec, spec.target(&key)) {
            (DepSpec::Git(git), _) => return self.git_edge(from, &key, spec_text, git),
            (_, Some(target)) => target,
            (_, None) => return Ok(Err(Fail::new("npm_metadata", "a registry spec has no target"))),
        };
        let target = target.clone();
        let alias = matches!(spec, DepSpec::Alias { .. }).then(|| target.as_str().to_owned());
        let edge = |to| Edge { range: spec_text.to_owned(), name: alias.clone(), to, git: None };
        if self.input.package_npm_names.contains(&target) {
            return Ok(Err(is_package(&target)));
        }
        let pin = self.pins.get(&target).cloned();
        if let Some(pin) = &pin {
            let fits = match &request {
                Request::Range(range) => range.satisfies(pin),
                Request::Tag(tag) => match self.read(&target)? {
                    Ok(packument) => packument.dist_tags.get(tag).is_some_and(|version| version == pin.as_str()),
                    Err(fail) => return Ok(Err(fail)),
                },
            };
            if fits {
                return Ok(Ok(edge(EdgeTarget::App)));
            }
        }
        let version = match self.version_for(&target, &request)? {
            Ok(version) => version,
            Err(fail) => return Ok(Err(fail)),
        };
        if let Some(pin) = pin {
            self.warnings.insert(format!(
                "npm_duplicate_of_app: {label} → {}@{}: the app has {} {}; this edge gets its own copy {version}",
                clip(entry),
                clip(spec_text),
                target.as_str(),
                pin.as_str()
            ));
        }
        Ok(Ok(edge(EdgeTarget::Version(version))))
    }

    /// The edge of the git entry `key` of the row `from`: the locked commit of a locked edge with the same spec text to
    /// the same repo and directory (P4), else the tree that the spec picks now. Two commits of one repo are two rows. The
    /// outer error is a budget.
    fn git_edge(&mut self, from: &Key, key: &NpmName, spec_text: &str, spec: &GitSpec) -> Result<Result<Edge, Fail>, DepsRefusal> {
        // Checked before the fetch, so that a refused edge reads no repo; the tree must have this name (below).
        if self.input.package_npm_names.contains(key) {
            return Ok(Err(is_package(key)));
        }
        let edge = |git: &GitIdentity, version: String| Edge {
            range: spec_text.to_owned(),
            name: None,
            to: EdgeTarget::Version(version),
            git: Some(git.clone()),
        };
        // R6: only a git row of the operator (a git root, or a git row below one) fetches with its token and its
        // private origins; a git edge below a registry row does not.
        let mut trust = if self.is_trusted(from) { Trust::Trusted } else { Trust::Untrusted };
        if let Some((git, version)) = self.locked_git(from, key, spec_text, spec) {
            let id = (key.as_str().to_owned(), RowKey::Git(git.clone()));
            // An untrusted edge fetched the row first; with the raise, it reuses this locked row and its closure. A trusted
            // locked row that an untrusted edge reuses is checked at the end (`verify_locked`).
            let closure: Vec<Key> = self.lock_closure(id.clone()).into_iter().filter(|row| self.lock_trusted.contains(row)).collect();
            self.raise(&id, trust, closure);
            if !self.rows.contains_key(&id) {
                self.add_locked(id)?;
            }
            return Ok(Ok(edge(&git, version)));
        }
        let (mut tree, id) = match self.named_tree(key, spec, trust)? {
            Ok(found) => found,
            Err(fail) => return Ok(Err(fail)),
        };
        // A row that a trusted edge reaches is trusted whatever edge adds it first (RL11): the last pass found it
        // trusted, so it is fetched again as the operator's, and so is each git edge below it. A failed untrusted fetch
        // stands (fail closed). A trusted fetch that gives another commit (a branch that moved between the two fetches)
        // names a row that no trusted path reaches: the edge keeps the row of the untrusted fetch, with the tree of a
        // trusted fetch of that row, or untrusted when there is none.
        if trust == Trust::Untrusted && self.retry.trusted.contains(&id) {
            match self.named_tree(key, spec, Trust::Trusted)? {
                Ok((raised, raised_id)) if raised_id == id => (tree, trust) = (raised, Trust::Trusted),
                Ok(_) => {
                    if let Some(trusted) = self.trusted_tree_of(&id) {
                        (tree, trust) = (trusted, Trust::Trusted);
                    }
                }
                Err(fail) => return Ok(Err(fail)),
            }
        }
        self.raise(&id, trust, Vec::new());
        let version = match self.rows.get(&id) {
            Some(Node::Fresh { meta, .. }) => meta.version.as_str().to_owned(),
            Some(Node::Locked(_)) => {
                self.lock.get(&id).map_or_else(|| tree.meta.version.as_str().to_owned(), |locked| locked.row.version.clone())
            }
            None => {
                match self.checked(key, &tree.meta, Some(&tree)) {
                    Ok(integrity) => self.add_fresh(key, tree.meta.clone(), integrity, None, Some((&tree, trust)))?,
                    Err(fail) => return Ok(Err(fail)),
                }
                tree.meta.version.as_str().to_owned()
            }
        };
        Ok(Ok(edge(&tree.identity, version)))
    }

    /// The locked row of a git entry `key` whose spec text is `spec_text` (P4): the target of the locked edge `key` of the
    /// row `from`, else of another locked row, with that spec text, to a sound row of the repo and the directory of
    /// `spec`, whose locked closure fits this platform. Any commit: a branch that moved keeps its locked commit. An
    /// untrusted edge reuses a row that a trusted fetch made only when the last pass found its closure trusted;
    /// else it fetches untrusted, as it would with no lock (fail closed).
    fn locked_git(&self, from: &Key, key: &NpmName, spec_text: &str, spec: &GitSpec) -> Option<(GitIdentity, String)> {
        let fits = |edge: &&Edge| {
            edge.range == spec_text && edge.name.is_none() && edge.git.as_ref().is_some_and(|git| GitRepo::spec_names(spec, git))
        };
        let own = self.lock.get(from).and_then(|locked| locked.dependencies.get(key.as_str())).filter(fits);
        let edge = own.or_else(|| self.lock.values().find_map(|locked| locked.dependencies.get(key.as_str()).filter(fits)))?;
        let git = edge.git.clone()?;
        let id = (key.as_str().to_owned(), RowKey::Git(git.clone()));
        let locked = self.lock.get(&id).filter(|locked| locked.row.package.is_none())?;
        let untrusted_reach = |row: &Key| self.lock_trusted.contains(row) && !self.retry.trusted.contains(row);
        if !self.is_trusted(from) && self.lock_closure(id.clone()).iter().any(untrusted_reach) {
            return None;
        }
        self.locked_fits_platform(&id).then(|| (git, locked.row.version.clone()))
    }

    /// A trusted edge that reaches a fresh git row fetched untrusted: the row (and `closure`, the trusted locked rows
    /// below its locked row) is trusted in a new pass, and so are the git edges below it (RL11). `finish` checks the
    /// same rule on the whole graph; this ends the pass early.
    fn raise(&mut self, id: &Key, trust: Trust, closure: Vec<Key>) {
        let untrusted = matches!(self.rows.get(id), Some(Node::Fresh { git: Some(_), trust: Trust::Untrusted, .. }));
        if trust == Trust::Trusted && untrusted {
            let before = self.retry.trusted.len();
            self.retry.trusted.insert(id.clone());
            self.retry.trusted.extend(closure);
            self.again |= self.retry.trusted.len() > before;
        }
    }

    /// True for a fresh git row whose fetch was trusted: its git edges are fetched trusted.
    fn is_trusted(&self, key: &Key) -> bool {
        matches!(self.rows.get(key), Some(Node::Fresh { git: Some(_), trust: Trust::Trusted, .. }))
    }

    /// The tree of the git entry `key` and the key of its row; `git_name_mismatch` when the tree names another
    /// package. The outer error is the name budget.
    fn named_tree(&mut self, key: &NpmName, spec: &GitSpec, trust: Trust) -> Result<Result<(Arc<GitTree>, Key), Fail>, DepsRefusal> {
        let tree = match self.git_tree(spec, trust)? {
            Ok(tree) => tree,
            Err(fail) => return Ok(Err(fail)),
        };
        if tree.name != *key {
            return Ok(Err(name_mismatch(key.as_str(), &tree)));
        }
        let id = (key.as_str().to_owned(), RowKey::Git(tree.identity.clone()));
        Ok(Ok((tree, id)))
    }

    /// A tree of the row `id` that a trusted fetch of this resolve gave, for any spec.
    fn trusted_tree_of(&self, id: &Key) -> Option<Arc<GitTree>> {
        self.retry.trees.iter().find_map(|((_, trusted), tree)| {
            let tree = tree.as_ref().ok().filter(|tree| *trusted && tree.name.as_str() == id.0)?;
            (id.1 == RowKey::Git(tree.identity.clone())).then(|| Arc::clone(tree))
        })
    }

    /// The tree of a git spec, asked once per spec and trust over all passes; the outer error is the name budget.
    fn git_tree(&mut self, spec: &GitSpec, trust: Trust) -> Result<Result<Arc<GitTree>, Fail>, DepsRefusal> {
        let ask = (spec.text().to_owned(), trust == Trust::Trusted);
        if let Some(found) = self.retry.trees.get(&ask) {
            return Ok(found.clone().map_err(Fail::from));
        }
        self.check_name_budget()?;
        let found = self.meta.git_tree(spec, trust);
        self.retry.trees.insert(ask, found.clone());
        Ok(found.map_err(Fail::from))
    }

    /// The version of `target` that a regular request reaches: a locked row, a chosen row, else the pick (a new row).
    fn version_for(&mut self, target: &NpmName, request: &Request) -> Result<Result<String, Fail>, DepsRefusal> {
        if let Request::Range(range) = request {
            if let Some(version) = self.best_locked(target, range) {
                let key = registry_key(target.as_str(), &version);
                if self.rows.contains_key(&key) {
                    return Ok(Ok(version));
                }
                if self.locked_fits_platform(&key) {
                    self.add_locked(key)?;
                    return Ok(Ok(version));
                }
                // The lock came from a server of another platform: the row is resolved again at its locked version.
                if let Some(version) = self.fresh_at(target, &version)? {
                    return Ok(Ok(version));
                }
            }
            if let Some(version) = self.best_chosen(target, range) {
                return Ok(Ok(version));
            }
        }
        let packument = match self.read(target)? {
            Ok(packument) => packument,
            Err(fail) => return Ok(Err(fail)),
        };
        let Some(meta) = packument.pick(request) else {
            return Ok(Err(Fail::new("npm_no_version", format!("no version of {} fits {}", target.as_str(), request_text(request)))));
        };
        let version = meta.version.as_str().to_owned();
        if !self.rows.contains_key(&registry_key(target.as_str(), &version)) {
            match self.checked(target, meta, None) {
                Ok(integrity) => self.add_fresh(target, meta.clone(), integrity, None, None)?,
                Err(fail) => return Ok(Err(fail)),
            }
        }
        Ok(Ok(version))
    }

    /// The row of `version` of `target` made from its packument (platform and integrity checked), or `None` when the
    /// packument does not have that version or it does not pass the checks.
    fn fresh_at(&mut self, target: &NpmName, version: &str) -> Result<Option<String>, DepsRefusal> {
        let Ok(packument) = self.read(target)? else {
            return Ok(None);
        };
        let Some(meta) = packument.versions.get(version) else {
            return Ok(None);
        };
        let Ok(integrity) = self.checked(target, meta, None) else {
            return Ok(None);
        };
        self.add_fresh(target, meta.clone(), integrity, None, None)?;
        Ok(Some(version.to_owned()))
    }

    /// The keys of a locked row and of each locked row that it reaches.
    fn lock_closure(&self, start: Key) -> Vec<Key> {
        let mut seen = BTreeSet::new();
        let mut stack = vec![start];
        while let Some(key) = stack.pop() {
            let Some(locked) = self.lock.get(&key) else {
                continue;
            };
            if !seen.insert(key.clone()) {
                continue;
            }
            stack.extend(locked.dependencies.iter().chain(&locked.peers).filter_map(|(entry, edge)| edge_id(entry, edge)));
        }
        seen.into_iter().collect()
    }

    /// False when a row of the locked closure is for another platform, by the `os`, `cpu` and `libc` lists that the
    /// lock row stores (no fetch: the lock works offline).
    fn locked_fits_platform(&self, start: &Key) -> bool {
        self.lock_closure(start.clone()).iter().filter(|key| !self.rows.contains_key(*key)).all(|key| {
            self.lock.get(key).is_none_or(|locked| self.input.platform.matches_lists(&locked.row.os, &locked.row.cpu, &locked.row.libc))
        })
    }

    /// One peer entry: an edge to the app, no edge (a Ferrobase package), or a request for the peer decision. The outer
    /// error is a budget.
    fn peer_entry(
        &mut self,
        from: &Key,
        label: &str,
        entry: &str,
        spec_text: &str,
        optional: bool,
    ) -> Result<Result<Option<Edge>, Fail>, DepsRefusal> {
        let key = match NpmName::parse(entry) {
            Ok(key) => key,
            Err(error) => return Ok(Err(error.into())),
        };
        let spec = match DepSpec::parse(spec_text) {
            Ok(spec) => spec,
            Err(error) => return Ok(Err(error.into())),
        };
        // A peer is one version of its name for the whole set: a git row never is one (R3, RL8).
        let (target, request) = match (&spec, spec.target(&key)) {
            (DepSpec::Git(_), _) => return Ok(Err(Fail::new("git_spec_unsupported", "a peer takes a registry range"))),
            (_, Some(target)) => target,
            (_, None) => return Ok(Err(Fail::new("npm_metadata", "a registry spec has no target"))),
        };
        let target = target.clone();
        if self.input.package_npm_names.contains(&target) {
            return Ok(Ok(None));
        }
        let alias = matches!(spec, DepSpec::Alias { .. }).then(|| target.as_str().to_owned());
        if let Some(pin) = self.pins.get(&target).cloned() {
            let fits = match &request {
                Request::Range(range) => range.satisfies(&pin),
                Request::Tag(tag) => match self.read(&target)? {
                    Ok(packument) => packument.dist_tags.get(tag).is_some_and(|version| version == pin.as_str()),
                    Err(fail) => return Ok(Err(fail)),
                },
            };
            if !fits {
                self.warnings.insert(format!(
                    "npm_peer_range_unmet: {label} → {}@{}: the app has {} {}, outside the range",
                    clip(entry),
                    clip(spec_text),
                    target.as_str(),
                    pin.as_str()
                ));
            }
            return Ok(Ok(Some(Edge { range: spec_text.to_owned(), name: alias, to: EdgeTarget::App, git: None })));
        }
        self.requests.push(PeerRequest {
            from: from.clone(),
            key: entry.to_owned(),
            spec: spec_text.to_owned(),
            target: target.clone(),
            alias: alias.is_some(),
            request,
            optional,
        });
        Ok(Ok(None))
    }

    /// Decides the peer version of each name that a required peer entry asks (and, when `last`, of each name that
    /// only optional entries ask, from the rows of the set only). True when a new row waits for the walk.
    fn decide_peers(&mut self, last: bool) -> Result<bool, DepsRefusal> {
        if self.again {
            return Ok(false);
        }
        let mut groups: BTreeMap<NpmName, Vec<usize>> = BTreeMap::new();
        for (index, request) in self.requests.iter().enumerate() {
            groups.entry(request.target.clone()).or_default().push(index);
        }
        let wanted: BTreeSet<NpmName> = groups
            .iter()
            .filter(|(name, members)| {
                !self.decided.contains_key(*name)
                    && !last
                    && members.iter().any(|index| !self.requests[*index].optional)
                    && !self.forced.contains_key(name.as_str())
            })
            .map(|(name, _)| name.clone())
            .collect();
        self.prefetch(wanted);
        let mut added = false;
        for (name, members) in groups {
            let required = members.iter().any(|index| !self.requests[*index].optional);
            if !self.decided.contains_key(&name) && !required && !last {
                continue;
            }
            let mut constraints = match self.constraints(&members)? {
                Ok(constraints) => constraints,
                Err(fails) => {
                    for (index, fail) in fails {
                        self.request_failed(index, fail);
                    }
                    continue;
                }
            };
            let hinted = self.retry.hints.get(&name).cloned();
            if let Some(hint) = &hinted {
                constraints.extend(hint.iter().cloned());
            }
            let fits_all = |version: &NpmVersion| constraints.iter().all(|constraint| constraint.fits(version));
            if let Some(version) = self.decided.get(&name) {
                let fits = NpmVersion::parse(version).is_ok_and(|version| fits_all(&version));
                if fits {
                    continue;
                }
                // A locked peer version stays; any other name is picked again once, in a new pass, with every range.
                if hinted.is_some() || self.forced.contains_key(name.as_str()) {
                    self.conflict(&name, &members);
                } else {
                    self.retry.hints.insert(name, constraints);
                    self.again = true;
                    return Ok(false);
                }
                continue;
            }
            let choice = match self.forced.get(name.as_str()) {
                Some(forced) => match forced.iter().collect::<Vec<_>>().as_slice() {
                    [only] => NpmVersion::parse(only).ok().filter(|version| fits_all(version)).map(|version| version.as_str().to_owned()),
                    _ => None,
                },
                None => self
                    .chosen
                    .get(name.as_str())
                    .and_then(|versions| versions.iter().rev().find(|version| fits_all(version)))
                    .map(|version| version.as_str().to_owned()),
            };
            if let Some(version) = choice {
                self.decided.insert(name, version);
                continue;
            }
            if !required || last || self.forced.contains_key(name.as_str()) {
                if required {
                    self.conflict(&name, &members);
                }
                continue;
            }
            let others = self.chosen.get(name.as_str()).cloned().unwrap_or_default();
            match self.new_peer_row(&name, &constraints)? {
                Ok(version) => {
                    if !others.is_empty() {
                        self.peer_unmet(&name, &members, &others, &version);
                    }
                    self.decided.insert(name, version);
                    added = true;
                }
                Err(fail) if fail.code == "npm_peer_conflict" => self.conflict(&name, &members),
                Err(fail) => {
                    for index in members {
                        if !self.requests[index].optional {
                            self.request_failed(index, Fail::new(fail.code, fail.reason.clone()));
                        }
                    }
                }
            }
        }
        Ok(added)
    }

    /// The constraint of each entry of a group (a tag reads the packument), or the entries whose tag fails.
    fn constraints(&mut self, members: &[usize]) -> Result<GroupConstraints, DepsRefusal> {
        let mut constraints = Vec::new();
        let mut fails = Vec::new();
        for index in members {
            let (target, request) = (self.requests[*index].target.clone(), self.requests[*index].request.clone());
            match request {
                Request::Range(range) => constraints.push(Constraint::Range(range)),
                Request::Tag(tag) => match self.read(&target)? {
                    Ok(packument) => match packument.dist_tags.get(&tag).and_then(|version| NpmVersion::parse(version).ok()) {
                        Some(version) => constraints.push(Constraint::Exact(version)),
                        None => fails.push((*index, Fail::new("npm_no_version", format!("{} has no tag {}", target.as_str(), clip(&tag))))),
                    },
                    Err(fail) => fails.push((*index, fail)),
                },
            }
        }
        Ok(if fails.is_empty() { Ok(constraints) } else { Err(fails) })
    }

    /// A new row for a peer name: the first candidate of the packument that fits every constraint.
    fn new_peer_row(&mut self, name: &NpmName, constraints: &[Constraint]) -> Result<Result<String, Fail>, DepsRefusal> {
        let packument = match self.read(name)? {
            Ok(packument) => packument,
            Err(fail) => return Ok(Err(fail)),
        };
        let anchor = constraints.iter().find_map(|constraint| match constraint {
            Constraint::Range(range) => Some(range),
            Constraint::Exact(_) => None,
        });
        let candidates = match anchor {
            Some(range) => packument.candidates(Some(range)),
            None => packument.versions.values().collect(),
        };
        let found = candidates.into_iter().find(|meta| constraints.iter().all(|constraint| constraint.fits(&meta.version)));
        let Some(meta) = found else {
            return Ok(Err(Fail::new("npm_peer_conflict", String::new())));
        };
        let version = meta.version.as_str().to_owned();
        match self.checked(name, meta, None) {
            Ok(integrity) => self.add_fresh(name, meta.clone(), integrity, None, None)?,
            Err(fail) => return Ok(Err(fail)),
        }
        Ok(Ok(version))
    }

    /// `npm_peer_conflict` for each entry of the group.
    fn conflict(&mut self, name: &NpmName, members: &[usize]) {
        for index in members {
            let reason = format!("no one version of {} satisfies every peer range of the set", name.as_str());
            let request = &self.requests[*index];
            let text = format!("{} → {}@{}: {reason}", self.label(&request.from), clip(&request.key), clip(&request.spec));
            let from = request.from.clone();
            self.failures.push(Failure { code: "npm_peer_conflict", detail: text, from, group: Some(name.clone()) });
        }
    }

    /// `npm_peer_unmet` (as pnpm's unmet peer) for each required entry of a peer name whose rows in the set are
    /// outside its range, so the peer got a copy of its own.
    fn peer_unmet(&mut self, name: &NpmName, members: &[usize], others: &[NpmVersion], version: &str) {
        let others: Vec<&str> = others.iter().map(NpmVersion::as_str).collect();
        for index in members {
            let request = &self.requests[*index];
            if request.optional {
                continue;
            }
            let from = self.label(&request.from);
            self.warnings.insert(format!(
                "npm_peer_unmet: {from} → {}@{}: the set has {} {}, outside the range; this peer gets its own copy {version}",
                clip(&request.key),
                clip(&request.spec),
                name.as_str(),
                others.join(", ")
            ));
        }
    }

    fn request_failed(&mut self, index: usize, fail: Fail) {
        let request = &self.requests[index];
        let (from, key, spec, optional) = (request.from.clone(), request.key.clone(), request.spec.clone(), request.optional);
        self.edge_failed(&from, &key, &spec, optional, fail);
    }

    /// The text of a row in a message: `<name>@<version>`, with ` from <identity>` for a git row.
    fn label(&self, key: &Key) -> String {
        let version = match (&key.1, self.rows.get(key), self.lock.get(key)) {
            (RowKey::Registry(version), _, _) => version.clone(),
            (RowKey::Git(_), Some(Node::Fresh { meta, .. }), _) => meta.version.as_str().to_owned(),
            (RowKey::Git(_), _, Some(locked)) => locked.row.version.clone(),
            (RowKey::Git(_), _, None) => return key_text(key),
        };
        let git = match &key.1 {
            RowKey::Git(git) => Some(git),
            RowKey::Registry(_) => None,
        };
        row_label(&key.0, &version, git)
    }

    /// The highest locked version of `name` in `range`.
    fn best_locked(&self, name: &NpmName, range: &NpmRange) -> Option<String> {
        let versions = self.lock_versions.get(name.as_str())?;
        versions.iter().rev().find(|version| range.satisfies(version)).map(|version| version.as_str().to_owned())
    }

    /// The highest version of `name` that this resolve chose, in `range`.
    fn best_chosen(&self, name: &NpmName, range: &NpmRange) -> Option<String> {
        let versions = self.chosen.get(name.as_str())?;
        versions.iter().rev().find(|version| range.satisfies(version)).map(|version| version.as_str().to_owned())
    }

    /// The packument of `name`, read once in a resolve; the outer error is the name budget.
    fn read(&mut self, name: &NpmName) -> Result<Result<Arc<Packument>, Fail>, DepsRefusal> {
        if let Some(packument) = self.retry.cache.get(name) {
            return Ok(Ok(Arc::clone(packument)));
        }
        self.check_name_budget()?;
        match self.meta.packument(name) {
            Ok(packument) => {
                self.retry.cache.insert(name.clone(), Arc::clone(&packument));
                Ok(Ok(packument))
            }
            Err(error) => Ok(Err(error.into())),
        }
    }

    /// The name budget: the packuments and the git trees that this resolve reads (C3).
    fn check_name_budget(&self) -> Result<(), DepsRefusal> {
        if self.retry.cache.len() + self.retry.trees.len() >= MAX_NAMES {
            return Err(DepsRefusal::one(
                "npm_too_large",
                format!("the resolve reads more than {MAX_NAMES} npm names (the name budget of one resolve)"),
            ));
        }
        Ok(())
    }

    fn check_row_budget(&self) -> Result<(), DepsRefusal> {
        if self.rows.len() >= MAX_ROWS {
            return Err(DepsRefusal::one(
                "npm_too_large",
                format!("the resolve makes more than {MAX_ROWS} rows (the row budget of one resolve)"),
            ));
        }
        Ok(())
    }

    /// A new row that the walk enters: a registry row, or the row of the git tree `git` fetched with its trust.
    fn add_fresh(
        &mut self,
        name: &NpmName,
        meta: VersionMeta,
        integrity: String,
        package: Option<String>,
        git: Option<(&GitTree, Trust)>,
    ) -> Result<(), DepsRefusal> {
        self.check_row_budget()?;
        let key = match git {
            Some((tree, _)) => (name.as_str().to_owned(), RowKey::Git(tree.identity.clone())),
            None => registry_key(name.as_str(), meta.version.as_str()),
        };
        let label = meta_label(&key, &meta);
        if meta.deprecated {
            self.warnings.insert(format!("npm_deprecated: {label}: the registry marks this version deprecated"));
        }
        if meta.has_install_script {
            self.warnings.insert(format!("npm_install_script_skipped: {label}: its install script does not run"));
        }
        let (git, resolved, trust, token) = match git {
            Some((tree, trust)) => {
                // `<code>: <text>` of the tree, with the row that it is about.
                for warning in &tree.warnings {
                    // Each warning of the loader is `<code>: <text>`; one of another form keeps its own text, with no
                    // code made up for it.
                    let warning = match warning.split_once(": ") {
                        Some((code, text)) => format!("{code}: {label}: {text}"),
                        None => warning.clone(),
                    };
                    self.warnings.insert(warning);
                }
                (Some(tree.identity.clone()), format!("git+https://{}", tree.identity.text()), trust, tree.token)
            }
            None => {
                // A git row never answers a range or a peer (R3): only a registry row is a chosen version of its name.
                insert_sorted(self.chosen.entry(key.0.clone()).or_default(), &meta.version);
                (None, meta.tarball.clone(), Trust::Untrusted, false)
            }
        };
        self.frontier.push(key.clone());
        let node = Node::Fresh {
            meta: Box::new(meta),
            integrity,
            package,
            dependencies: Edges::new(),
            peers: Edges::new(),
            walked: false,
            git,
            resolved,
            trust,
            token,
        };
        self.rows.insert(key, node);
        Ok(())
    }

    /// A sound locked row and each row that it reaches, unchanged; their peer versions bind the peer decision.
    fn add_locked(&mut self, start: Key) -> Result<(), DepsRefusal> {
        let mut stack = vec![start];
        while let Some(key) = stack.pop() {
            if self.rows.contains_key(&key) {
                continue;
            }
            let Some(locked) = self.lock.get(&key) else {
                return Err(DepsRefusal::one("npm_metadata", format!("the lock has no row {}", clip(&key_text(&key)))));
            };
            stack.extend(locked.dependencies.iter().chain(&locked.peers).filter_map(|(edge_key, edge)| edge_id(edge_key, edge)));
            for (edge_key, edge) in &locked.peers {
                // A git row is never a peer decision (RL8): only a registry peer version binds it.
                if let (EdgeTarget::Version(version), None) = (&edge.to, &edge.git) {
                    self.forced.entry(edge.target(edge_key).to_owned()).or_default().insert(version.clone());
                }
            }
            self.check_row_budget()?;
            // A git row never answers a range or a peer (R3, P4): it is no chosen version of its name.
            if matches!(key.1, RowKey::Registry(_)) {
                insert_sorted(self.chosen.entry(key.0.clone()).or_default(), &locked.version);
            }
            self.rows.insert(key.clone(), Node::Locked(key));
        }
        Ok(())
    }

    /// The rows: peer edges from the decisions, then the failures (dropped optional branches, or the refusal), then
    /// `optional` from what reaches each row and the directory check.
    fn finish(mut self) -> Result<Pass, DepsRefusal> {
        if self.again {
            return Ok(Pass::Again(self.retry));
        }
        let requests = mem::take(&mut self.requests);
        for request in requests {
            let Some(version) = self.decided.get(&request.target) else {
                continue;
            };
            let alias = request.alias.then(|| request.target.as_str().to_owned());
            let edge = Edge { range: request.spec, name: alias, to: EdgeTarget::Version(version.clone()), git: None };
            if let Some(Node::Fresh { peers, .. }) = self.rows.get_mut(&request.from) {
                peers.insert(request.key, (edge, request.optional));
            }
        }
        // Before the failures: a failure below a row that is fetched untrusted in error can go when the row is raised.
        let (rows, _) = self.lock_rows(&BTreeSet::new())?;
        // The trusted roots of the result: the kept packages that are recorded as trusted, and the roots of this resolve
        // whose tree a trusted fetch gave.
        let kept = self.input.kept.iter().map(|package| package.as_str().to_owned()).filter(|name| self.input.trusted.contains(name));
        let fresh = self.input.roots.iter().filter(|root| root.git.as_ref().is_some_and(|tree| tree.trust == Trust::Trusted));
        let trusted_roots: BTreeSet<String> = kept.chain(fresh.map(|root| root.package.as_str().to_owned())).collect();
        let found = git_trust(&rows, &trusted_roots);
        if self.trust_moved(&found)? {
            return Ok(Pass::Again(self.retry));
        }
        if !self.failures.is_empty() {
            return self.drop_or_refuse();
        }
        let verified = self.verify_locked(&found)?;
        let required = self.required();
        let (rows, mut git_fetches) = self.lock_rows(&required)?;
        git_fetches.extend(verified);
        check_case(&rows)?;
        let mut warnings = self.warnings;
        warnings.extend(self.retry.dropped);
        git_fetches.sort();
        Ok(Pass::Done(Resolved { rows, warnings: warnings.into_iter().collect(), git_fetches, trusted_roots }))
    }

    /// True when the trusted set of this pass (`found`, the `git_trust` of its rows, RL11) is not the set that the pass
    /// used, in either direction: the next pass takes `found`. A row leaves the set when the trusted path to it went (an
    /// optional edge that a failure dropped), so the set does not only grow. With no change of the set, a fresh git row
    /// that was fetched untrusted and that `found` holds stays as it is (its rows stay untrusted, which fails closed).
    ///
    /// # Errors
    /// `git_auth`: with no change of the set, a fresh git row below the roots that was fetched trusted and that no
    /// trusted path reaches (R6: its git edges were fetched with the token).
    fn trust_moved(&mut self, found: &BTreeSet<Key>) -> Result<bool, DepsRefusal> {
        if *found != self.retry.trusted {
            self.retry.trusted = found.clone();
            return Ok(true);
        }
        // No resolve reaches this refusal today, so no test does: every root is a row before the walk, and a fresh git
        // row below the roots is fetched trusted only by an edge of a trusted fresh row (an edge of that row in `rows`,
        // which `git_trust` follows) or by the raise of an id of `retry.trusted`, which here is `found`. It stays as a
        // hard error, not a debug assertion: if a change breaks that rule, a row fetched with a token and reached by no
        // trusted package must refuse the resolve in a release build too (R6).
        let stale = self.rows.iter().find(|(id, node)| {
            matches!(node, Node::Fresh { git: Some(_), trust: Trust::Trusted, package: None, .. }) && !found.contains(*id)
        });
        match stale {
            Some(((name, _), _)) => Err(DepsRefusal::one(
                "git_auth",
                format!("{}: a git row was fetched with a token, and no trusted package reaches it", clip(name)),
            )),
            None => Ok(false),
        }
    }

    /// Each locked git row of the result that a trusted fetch made (`lock_trusted`) and that no trusted path of this
    /// resolve reaches (`found`), whatever path added it (a kept package, a reused registry row, a git edge): its
    /// commit is fetched again untrusted, with no token, and must give the files of the lock (R6, RL11). A tree that an
    /// untrusted fetch of this resolve gave for the same commit counts. Gives the git fetch of each.
    ///
    /// # Errors
    /// `git_auth` when the untrusted fetch fails (the text names only the repo), `git_integrity_mismatch` when it gives
    /// other files; the name budget.
    fn verify_locked(&mut self, found: &BTreeSet<Key>) -> Result<Vec<(String, String, String, bool)>, DepsRefusal> {
        let untrusted: Vec<(Key, GitIdentity, String)> = self
            .rows
            .iter()
            .filter(|(id, node)| matches!(node, Node::Locked(_)) && self.lock_trusted.contains(*id) && !found.contains(*id))
            .filter_map(|(id, _)| match (&id.1, self.lock.get(id)) {
                (RowKey::Git(git), Some(locked)) => Some((id.clone(), git.clone(), locked.row.integrity.clone())),
                _ => None,
            })
            .collect();
        let mut fetches = Vec::new();
        for (id, git, expected) in untrusted {
            let label = format!("{}/{}", git.host(), git.repo());
            let same = |tree: &GitTree| tree.identity == git && tree.name.as_str() == id.0 && tree.integrity.to_text() == expected;
            let seen = self.retry.trees.iter().any(|((_, trusted), tree)| !trusted && tree.as_ref().is_ok_and(|tree| same(tree)));
            if !seen {
                let refused = |reason: String| {
                    DepsRefusal::one(
                        "git_auth",
                        format!(
                            "{}: the lock holds a commit of {label} that was fetched with a token, no trusted package reaches it now, \
                             and a fetch with no token {reason}",
                            clip(&id.0)
                        ),
                    )
                };
                let spec = GitSpec::parse_dep(&format!("git+https://{}", git.text()))
                    .ok()
                    .flatten()
                    .ok_or_else(|| refused("cannot be made".to_owned()))?;
                match self.git_tree(&spec, Trust::Untrusted)? {
                    Ok(tree) if same(&tree) => {}
                    Ok(_) => {
                        return Err(DepsRefusal::one(
                            "git_integrity_mismatch",
                            format!("{}: a fetch with no token of the locked commit of {label} gives other files", clip(&id.0)),
                        ));
                    }
                    Err(fail) => return Err(refused(format!("failed ({})", fail.code))),
                }
            }
            fetches.push((id.0.clone(), label, git.sha().to_owned(), false));
        }
        Ok(fetches)
    }

    /// The lock rows of this pass, with `optional` for each row that `required` does not hold, and each git fetch.
    fn lock_rows(&self, required: &BTreeSet<Key>) -> Result<LockRows, DepsRefusal> {
        let mut rows = Vec::new();
        let mut git_fetches = Vec::new();
        for (key, node) in &self.rows {
            let optional = !required.contains(key);
            let row = match node {
                Node::Fresh { meta, integrity, package, dependencies, peers, git, resolved, token, .. } => {
                    if let Some(git) = git {
                        git_fetches.push((key.0.clone(), format!("{}/{}", git.host(), git.repo()), git.sha().to_owned(), *token));
                    }
                    LockRow {
                        name: key.0.clone(),
                        version: meta.version.as_str().to_owned(),
                        integrity: integrity.clone(),
                        resolved: resolved.clone(),
                        package: package.clone(),
                        dependencies: edges_json(&plain(dependencies)),
                        peers: edges_json(&plain(peers)),
                        optional,
                        os: meta.os.clone(),
                        cpu: meta.cpu.clone(),
                        libc: meta.libc.clone(),
                        git: git.clone(),
                    }
                }
                Node::Locked(locked) => {
                    let Some(locked) = self.lock.get(locked) else {
                        return Err(DepsRefusal::one("npm_metadata", format!("the lock has no row {}", clip(&key_text(key)))));
                    };
                    LockRow { optional, ..locked.row.clone() }
                }
            };
            rows.push(row);
        }
        Ok((rows, git_fetches))
    }

    /// npm's rule for a failure: a failed edge that a root reaches through required edges alone refuses the resolve;
    /// any other failure drops each nearest optional edge above it (one warning each), and the resolve runs again.
    fn drop_or_refuse(mut self) -> Result<Pass, DepsRefusal> {
        let mut parents: BTreeMap<Key, Vec<(Key, String, EdgeKind)>> = BTreeMap::new();
        for key in self.rows.keys() {
            for (entry, child, kind) in self.out_edges(key) {
                parents.entry(child).or_default().push((key.clone(), entry, kind));
            }
        }
        let mut failures = mem::take(&mut self.failures);
        failures.sort_by(|left, right| left.detail.cmp(&right.detail));
        let mut hard = Vec::new();
        let mut drops: BTreeMap<(Key, String), String> = BTreeMap::new();
        // A peer conflict one of whose entries is under an optional edge drops that branch; its other entries wait for
        // the next pass, where the conflict may be gone.
        let mut dropping_groups = BTreeSet::new();
        for failure in failures {
            // Each row from which the failed row is reached through required edges only.
            let mut above = BTreeSet::new();
            let mut stack = vec![failure.from.clone()];
            while let Some(key) = stack.pop() {
                if above.insert(key.clone()) {
                    let required_parents = parents.get(&key).into_iter().flatten().filter(|(_, _, kind)| *kind == EdgeKind::Required);
                    stack.extend(required_parents.map(|(parent, _, _)| parent.clone()));
                }
            }
            let new_drops: Vec<(Key, String)> = above
                .iter()
                .flat_map(|key| parents.get(key).into_iter().flatten())
                .filter(|(parent, entry, kind)| {
                    *kind == EdgeKind::Optional && !self.retry.excluded.contains(&(parent.clone(), entry.clone()))
                })
                .map(|(parent, entry, _)| (parent.clone(), entry.clone()))
                .collect();
            // A root above it: a required path, refused now (a later pass would find the same failure again).
            if above.iter().any(|key| self.is_root(key)) || new_drops.is_empty() {
                hard.push(failure);
                continue;
            }
            for (parent, entry) in new_drops {
                let spec = self.edge_spec(&parent, &entry);
                let warning =
                    format!("npm_optional_skipped: {} → {}@{}: {}", self.label(&parent), clip(&entry), clip(&spec), failure.detail);
                drops.entry((parent, entry)).or_insert(warning);
            }
            if let Some(group) = failure.group {
                dropping_groups.insert(group);
            }
        }
        hard.retain(|failure| failure.group.as_ref().is_none_or(|group| !dropping_groups.contains(group)));
        refuse(hard)?;
        for (edge, warning) in drops {
            self.retry.excluded.insert(edge);
            self.retry.dropped.insert(warning);
        }
        Ok(Pass::Again(self.retry))
    }

    /// The spec text of an edge of a fresh row.
    fn edge_spec(&self, key: &Key, entry: &str) -> String {
        match self.rows.get(key) {
            Some(Node::Fresh { dependencies, peers, .. }) => {
                dependencies.get(entry).or_else(|| peers.get(entry)).map_or_default(|(edge, _)| edge.range.clone())
            }
            _ => String::new(),
        }
    }

    /// True for the row of a Ferrobase package (a root, or a kept package's locked root).
    fn is_root(&self, key: &Key) -> bool {
        match self.rows.get(key) {
            Some(Node::Fresh { package, .. }) => package.is_some(),
            Some(Node::Locked(locked)) => self.lock.get(locked).is_some_and(|locked| locked.row.package.is_some()),
            None => false,
        }
    }

    /// The edges of a row to rows: the entry, the row reached, and the kind. Below a locked row, an edge to a row that
    /// the lock marks optional is `Locked` (the lock does not say which of its edges were optional).
    fn out_edges(&self, key: &Key) -> Vec<(String, Key, EdgeKind)> {
        let mut edges = Vec::new();
        match self.rows.get(key) {
            Some(Node::Fresh { dependencies, peers, .. }) => {
                for (entry, (edge, optional)) in dependencies.iter().chain(peers) {
                    if let Some(child) = edge_id(entry, edge) {
                        let kind = if *optional { EdgeKind::Optional } else { EdgeKind::Required };
                        edges.push((entry.clone(), child, kind));
                    }
                }
            }
            Some(Node::Locked(locked)) => {
                if let Some(locked) = self.lock.get(locked) {
                    for (entry, edge) in locked.dependencies.iter().chain(&locked.peers) {
                        if let Some(child) = edge_id(entry, edge) {
                            let optional = self.lock.get(&child).is_some_and(|child| child.row.optional);
                            edges.push((entry.clone(), child, if optional { EdgeKind::Locked } else { EdgeKind::Required }));
                        }
                    }
                }
            }
            None => {}
        }
        edges
    }

    /// The rows that a required edge reaches from a root.
    fn required(&self) -> BTreeSet<Key> {
        let mut required = BTreeSet::new();
        let mut stack: Vec<Key> = self.rows.keys().filter(|key| self.is_root(key)).cloned().collect();
        while let Some(key) = stack.pop() {
            if required.insert(key.clone()) {
                let children = self.out_edges(&key).into_iter().filter(|(_, _, kind)| *kind == EdgeKind::Required);
                stack.extend(children.map(|(_, child, _)| child));
            }
        }
        required
    }
}

/// The kind of an edge for the optional rule.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EdgeKind {
    /// A required entry.
    Required,
    /// An optional entry of a row of this resolve: a failure below it can drop it.
    Optional,
    /// An edge of a locked row to a row that the lock marks optional: not required, and not dropped.
    Locked,
}

/// The refusal of `failures`: each detail sorted once; the code of the first. `Ok` when there is none.
fn refuse(mut failures: Vec<Failure>) -> Result<(), DepsRefusal> {
    if failures.is_empty() {
        return Ok(());
    }
    failures.sort_by(|left, right| left.detail.cmp(&right.detail));
    failures.dedup_by(|left, right| left.detail == right.detail);
    let code = failures.first().map_or("npm_metadata", |failure| failure.code);
    Err(DepsRefusal { code, details: failures.into_iter().map(|failure| failure.detail).collect() })
}

/// `npm_case_conflict` for two siblings of one directory of the module tree with one lower-case form: the rule of
/// `modules::case_conflicts`, which the build calls on the same rows.
fn check_case(rows: &[LockRow]) -> Result<(), DepsRefusal> {
    let details: Vec<String> = super::modules::case_conflicts(rows)
        .into_iter()
        .map(|(first, second)| format!("{} and {} share one directory on a case-insensitive file system", clip(&first), clip(&second)))
        .collect();
    if details.is_empty() {
        return Ok(());
    }
    Err(DepsRefusal { code: "npm_case_conflict", details })
}

/// The `dependencies` and `optionalDependencies` entries of a version, less the bundled names (pre-flight F29), with
/// whether each is optional (an `optionalDependencies` entry wins over a `dependencies` entry of the same key).
fn regular_entries(meta: &VersionMeta) -> BTreeMap<&str, (&str, bool)> {
    let mut entries = BTreeMap::new();
    for (entry, spec) in &meta.dependencies {
        entries.insert(entry.as_str(), (spec.as_str(), false));
    }
    for (entry, spec) in &meta.optional_dependencies {
        entries.insert(entry.as_str(), (spec.as_str(), true));
    }
    entries.retain(|entry, _| !meta.bundled.contains(*entry));
    entries
}

/// The key of the row of a root: `RowKey::Git` for a root from git.
fn root_key(root: &DepsRoot) -> Key {
    match &root.git {
        Some(tree) => (root.npm.as_str().to_owned(), RowKey::Git(tree.identity.clone())),
        None => registry_key(root.npm.as_str(), root.meta.version.as_str()),
    }
}

/// The text of the row `key` of the version `meta`.
fn meta_label(key: &Key, meta: &VersionMeta) -> String {
    let git = match &key.1 {
        RowKey::Git(git) => Some(git),
        RowKey::Registry(_) => None,
    };
    row_label(&key.0, meta.version.as_str(), git)
}

/// `npm_dependency_is_package`: a regular edge to a Ferrobase package.
fn is_package(target: &NpmName) -> Fail {
    Fail::new(
        "npm_dependency_is_package",
        format!(
            "{} is a Ferrobase package; name it in peerDependencies and in peerVersions, and import its exports by its npm name",
            target.as_str()
        ),
    )
}

/// `git_name_mismatch`: the `package.json` of the tree names another package than the key that asked for it (M2).
fn name_mismatch(key: &str, tree: &GitTree) -> Fail {
    Fail::new(
        "git_name_mismatch",
        format!(
            "the package.json of {} names {}, not {}; the key of a git dependency is the name of its package",
            tree.identity.text(),
            tree.name.as_str(),
            clip(key)
        ),
    )
}

/// The text of a key with no row: `<name>@<version>`, or `<name> from <identity>` for a git key.
fn key_text(key: &Key) -> String {
    match &key.1 {
        RowKey::Registry(version) => format!("{}@{version}", key.0),
        RowKey::Git(git) => format!("{} from {}", key.0, git.text()),
    }
}

/// Adds `version` to an ascending list that holds each version once.
fn insert_sorted(versions: &mut Vec<NpmVersion>, version: &NpmVersion) {
    if let Err(at) = versions.binary_search(version) {
        versions.insert(at, version.clone());
    }
}

fn plain(edges: &Edges) -> BTreeMap<String, Edge> {
    edges.iter().map(|(key, (edge, _))| (key.clone(), edge.clone())).collect()
}

fn request_text(request: &Request) -> String {
    match request {
        Request::Range(range) => clip(range.as_str()),
        Request::Tag(tag) => format!("the tag {}", clip(tag)),
    }
}

/// The rows of the lock that can be reused: each one whose name, version and edges read, whose key no other row has, and
/// whose every edge reaches a row of the version that it names that is itself sound (the greatest such set; a cycle of
/// sound rows is sound).
fn sound_lock(rows: &[LockRow]) -> BTreeMap<Key, LockedRow> {
    let mut count: BTreeMap<Key, usize> = BTreeMap::new();
    for row in rows {
        *count.entry(row_id(row)).or_default() += 1;
    }
    let mut lock = BTreeMap::new();
    for row in rows {
        let id = row_id(row);
        // Two rows of one key (one name and one git identity at two versions, a hand edit): neither is sound.
        if count.get(&id).is_some_and(|rows| *rows > 1) {
            continue;
        }
        let read = NpmName::parse(&row.name).ok().and_then(|_| {
            let version = NpmVersion::parse(&row.version).ok()?;
            let dependencies = parse_edges(&row.dependencies).ok()?;
            let peers = parse_edges(&row.peers).ok()?;
            Some(LockedRow { row: row.clone(), version, dependencies, peers })
        });
        if let Some(locked) = read {
            lock.insert(id, locked);
        }
    }
    loop {
        // An edge is whole when its key names a row of the version that the edge names (a git key holds no version).
        let whole = |key: &String, edge: &Edge| match (edge_id(key, edge), &edge.to) {
            (Some(target), EdgeTarget::Version(to)) => lock.get(&target).is_some_and(|locked: &LockedRow| locked.row.version == *to),
            _ => true,
        };
        let broken: Vec<Key> = lock
            .iter()
            .filter(|(_, locked)| locked.dependencies.iter().chain(&locked.peers).any(|(key, edge)| !whole(key, edge)))
            .map(|(key, _)| key.clone())
            .collect();
        if broken.is_empty() {
            return lock;
        }
        for key in broken {
            lock.remove(&key);
        }
    }
}
