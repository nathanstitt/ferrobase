//! The npm source of one package operation (plan 4g, Task 13): the registry, the store and the packuments that one operation
//! reads, as the two indexes that the solver and the resolver read. Its methods block (a fetch waits on the runtime of the
//! caller), so the operation calls them from `spawn_blocking`.
//!
//! The git source (lane git, Task 9): one [`GitWork`] for each source, so the repo and time budgets count over all the
//! git fetches of one operation (its plan and apply, a start fill, or one `package fetch`; the README says so); the
//! archives take the tarball permits of the registry. The git loader writes the store
//! and reads the tree with blocking file calls inside its futures: the private `NpmSource::fetch` drives them with `block_on` on
//! the blocking thread of the caller, never on a worker of the runtime.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, PoisonError},
};

use anyhow::Context;
use ferrobase_config::{Layers, Registry as SettingsRegistry};
use ferrobase_data::{GitIdentity, PackageName, package_lock::LockRow};
use ferrobase_packages::{
    manifest::{CompiledManifest, ManifestError},
    npm::{
        EdgeTarget, FetchError, HttpRegistry, Integrity, Metadata, Modules, NpmError, NpmName, NpmRange, NpmVersion, Packument, Registry,
        Request, RowId, RowIntegrity, RowKey, Store, StoreError, UnpackLimits, VersionMeta,
        git::{Advertisement, Forge, GIT_BUDGET, GitRepo, GitSettings, GitSpec, GitTree, GitWork, Sha40, Trust, git_trust},
        parse_edges, row_id,
    },
    solve::{Chosen, ChosenReason, NpmCandidate, SolveError, SolveIndex},
    version::PackageVersion,
};
use zeroize::Zeroizing;

use crate::npm_settings::{NpmSecrets, NpmSettings};

/// The key of the secret `packages.npmToken` (the token of the default registry).
const TOKEN_KEY: &str = "packages.npmToken";
/// The key of the list secret `packages.npmTokens` (`host=token` items).
const TOKENS_KEY: &str = "packages.npmTokens";
/// The key of the list secret `packages.gitTokens` (`host=token` items).
const GIT_TOKENS_KEY: &str = "packages.gitTokens";

/// The npm part of a plan (ruling 22) and what the later steps need.
#[derive(Debug, Clone)]
pub struct NpmPlan {
    /// The npm packages that the operation installs, upgrades or downgrades, in package-name order.
    pub chosen: Vec<Chosen>,
    /// The Rust packages of the binary that the solve installs as peers, with the reason.
    pub rust: Vec<(ferrobase_data::PackageName, ChosenReason)>,
    /// The lock rows of the new set, sorted.
    pub rows: Vec<LockRow>,
    /// The lock rows that the resolve read (the rows of the database at the plan): the hold compares them again.
    pub locked: Vec<LockRow>,
    /// The `npm` key of the plan JSON (ruling 22). It has no URL of a tarball.
    pub json: serde_json::Value,
    /// The warnings of the solve and of the resolve.
    pub warnings: Vec<String>,
    /// The source JSON of each package from git of `chosen`, by package name (section 8).
    pub git_sources: BTreeMap<String, serde_json::Value>,
    /// The packages from git of the new set that are recorded as trusted (R6): the roots of the trust of its git rows.
    pub trusted_git: BTreeSet<String>,
    /// The packages from git that the upgrade moves to another commit of the installed version (U1): the planner lets
    /// them keep their version.
    pub same_version: BTreeSet<String>,
}

impl NpmPlan {
    /// The JSON text of the `source` column of the row of `package` (ruling 21): `{"npm", "integrity", "range"}`, or for a
    /// package from git `{"git", "ref", "path", "sha", "integrity", "trusted"}`.
    #[must_use]
    pub fn source_json(&self, package: &str) -> Option<String> {
        if let Some(git) = self.git_sources.get(package) {
            return Some(git.to_string());
        }
        let found = self.json["packages"].as_array()?.iter().find(|entry| entry["package"] == package)?;
        Some(serde_json::json!({ "npm": found["npm"], "integrity": found["integrity"], "range": found["range"] }).to_string())
    }
}

/// The registry, the store and the caches of one operation. A clone shares them, so a clone can move into a thread.
#[derive(Clone)]
pub struct NpmSource {
    inner: Arc<Inner>,
}

struct Inner {
    data: PathBuf,
    app: PathBuf,
    registry: Arc<dyn Registry>,
    /// The settings of the forge of `git` (`GitWork::tree` reads the token flag from them).
    git_settings: GitSettings,
    /// The git work of the operation: it holds the forge and the budgets.
    git: GitWork,
    limits: UnpackLimits,
    store: Store,
    handle: tokio::runtime::Handle,
    packuments: Mutex<BTreeMap<String, Arc<Packument>>>,
    /// The manifests, by the key of the row (a git row and a registry row of one version are two keys).
    manifests: Mutex<BTreeMap<RowId, CompiledManifest>>,
    /// The trees that `git_tree` loaded, by the spec text and the trust (true: trusted).
    git_trees: Mutex<BTreeMap<(String, bool), Arc<GitTree>>>,
    /// The git packages of the solve: npm name → tree.
    git_roots: Mutex<BTreeMap<String, Arc<GitTree>>>,
    /// The stop of `serve`: a fetch that runs when it comes ends with `stopped` (ruling 51 of plan 4c).
    stop: OnceLock<tokio::sync::watch::Receiver<bool>>,
}

/// The code of a fetch that the stop of `serve` ended.
pub(crate) const STOPPED: &str = "stopped";

impl std::fmt::Debug for NpmSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("NpmSource").field("data", &self.inner.data).finish_non_exhaustive()
    }
}

/// The error of the store as a `SolveError` (the public code and the text).
fn store_error(error: &StoreError) -> SolveError {
    match error {
        StoreError::Tarball(failure) => SolveError { code: failure.code, text: failure.to_string() },
        StoreError::Mismatch => SolveError { code: "npm_integrity_mismatch", text: error.to_string() },
        StoreError::TreeMismatch => SolveError { code: "git_integrity_mismatch", text: error.to_string() },
        StoreError::Io(_) => SolveError { code: "storage", text: error.to_string() },
    }
}

fn fetch_error(error: &FetchError) -> SolveError {
    SolveError { code: error.code, text: error.message.clone() }
}

/// The error of the git loader as the error of a fetch (the code and the text).
fn git_fetch_error(error: NpmError) -> FetchError {
    FetchError { code: error.code, message: error.message }
}

/// The forge of a source with no git source: each call is `git_fetch_failed`.
struct NoForge;

impl NoForge {
    fn refused() -> FetchError {
        FetchError { code: "git_fetch_failed", message: "this operation has no git source".to_string() }
    }
}

impl Forge for NoForge {
    fn refs<'a>(&'a self, _: &'a GitRepo, _: Trust) -> futures_util::future::BoxFuture<'a, Result<Advertisement, FetchError>> {
        Box::pin(async { Err(NoForge::refused()) })
    }

    fn archive<'a>(&'a self, _: &'a GitRepo, _: &'a Sha40, _: Trust) -> futures_util::future::BoxFuture<'a, Result<Vec<u8>, FetchError>> {
        Box::pin(async { Err(NoForge::refused()) })
    }
}

fn npm_error(error: &NpmError) -> SolveError {
    SolveError { code: error.code, text: error.message.clone() }
}

/// The error of a manifest that does not load.
fn manifest_error(error: &anyhow::Error) -> SolveError {
    match error.chain().find_map(|cause| cause.downcast_ref::<ManifestError>()) {
        Some(failure) => SolveError { code: failure.code, text: format!("{}: {}", failure.file, failure.message) },
        None => SolveError { code: "manifest_invalid", text: format!("{error:#}") },
    }
}

/// The lock of a mutex, also after a thread that held it panicked: the caches hold finished values only.
fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl NpmSource {
    /// The source of the data directory `data` and the app `app` with the registries of `settings`.
    ///
    /// # Errors
    /// A registry that cannot be made, a store that cannot be opened, no Tokio runtime.
    pub fn new(data: &Path, app: &Path, settings: NpmSettings) -> anyhow::Result<NpmSource> {
        let registry = HttpRegistry::new(settings.registry).map_err(|error| anyhow::anyhow!("{error}"))?;
        // C1: the archives of git take the tarball permits of this registry.
        let forge = ferrobase_packages::npm::git::HttpForge::new(settings.git.clone(), registry.tarball_permits())
            .map_err(|error| anyhow::anyhow!("{}: {}", error.code, error.message))?;
        NpmSource::with_sources(data, app, Arc::new(registry), Arc::new(forge), settings.git, settings.limits)
    }

    /// The source with a registry that the caller gives (a test makes one), and no git source.
    ///
    /// # Errors
    /// A store that cannot be opened, no Tokio runtime.
    pub fn with_registry(data: &Path, app: &Path, registry: Arc<dyn Registry>, limits: UnpackLimits) -> anyhow::Result<NpmSource> {
        let git_settings = GitSettings::new(limits.max_bytes);
        NpmSource::with_sources(data, app, registry, Arc::new(NoForge), git_settings, limits)
    }

    /// The source with a registry and a forge that the caller gives. `git_settings` must be the settings of `forge`.
    ///
    /// # Errors
    /// A store that cannot be opened, no Tokio runtime.
    pub fn with_sources(
        data: &Path,
        app: &Path,
        registry: Arc<dyn Registry>,
        forge: Arc<dyn Forge>,
        git_settings: GitSettings,
        limits: UnpackLimits,
    ) -> anyhow::Result<NpmSource> {
        let store = Store::open(data).with_context(|| format!("cannot open the npm store of {}", data.display()))?;
        let handle = tokio::runtime::Handle::try_current().context("an npm operation needs a Tokio runtime")?;
        Ok(NpmSource {
            inner: Arc::new(Inner {
                data: data.to_path_buf(),
                app: app.to_path_buf(),
                registry,
                git_settings,
                git: GitWork::new(forge, GIT_BUDGET),
                limits,
                store,
                handle,
                packuments: Mutex::new(BTreeMap::new()),
                manifests: Mutex::new(BTreeMap::new()),
                git_trees: Mutex::new(BTreeMap::new()),
                git_roots: Mutex::new(BTreeMap::new()),
                stop: OnceLock::new(),
            }),
        })
    }

    /// From now on, a fetch of this source (and of each clone) ends with the code `stopped` when `stop` turns true: the
    /// stop of `serve` cancels the plan and the fetch step of a live operation (ruling 51 of plan 4c). A second call keeps
    /// the first receiver.
    pub fn stop_at(&self, stop: tokio::sync::watch::Receiver<bool>) {
        let _ = self.inner.stop.set(stop);
    }

    /// Waits for `work` on the runtime of the source, or for the stop of `serve`, whichever comes first. Blocks.
    fn fetch<T>(&self, work: impl Future<Output = Result<T, FetchError>>) -> Result<T, FetchError> {
        let Some(stop) = self.inner.stop.get() else { return self.inner.handle.block_on(work) };
        let mut stop = stop.clone();
        self.inner.handle.block_on(async move {
            tokio::select! {
                biased;
                Ok(_) = stop.wait_for(|stopped| *stopped) => {
                    Err(FetchError { code: STOPPED, message: "the server stopped during the fetch".to_string() })
                }
                done = work => done,
            }
        })
    }

    /// The data directory.
    #[must_use]
    pub fn data(&self) -> &Path {
        &self.inner.data
    }

    /// The app directory.
    #[must_use]
    pub fn app(&self) -> &Path {
        &self.inner.app
    }

    /// The store.
    #[must_use]
    pub fn store(&self) -> &Store {
        &self.inner.store
    }

    /// The packument of `name`, read once.
    ///
    /// # Errors
    /// The fetch error, or `npm_metadata` for a packument that does not read.
    pub fn read_packument(&self, name: &NpmName) -> Result<Arc<Packument>, FetchError> {
        if let Some(found) = locked(&self.inner.packuments).get(name.as_str()) {
            return Ok(found.clone());
        }
        let bytes = self.fetch(self.inner.registry.packument(name))?;
        let packument = Arc::new(Packument::parse(&bytes, name).map_err(|error| FetchError { code: error.code, message: error.message })?);
        locked(&self.inner.packuments).insert(name.as_str().to_string(), packument.clone());
        Ok(packument)
    }

    /// Puts the tarball of one version in the store when it is not there, and gives its directory. The integrity is
    /// checked before a byte is written.
    ///
    /// # Errors
    /// `npm_integrity_missing`, a fetch code, `npm_integrity_mismatch`, a tarball code, or `storage`.
    pub fn put_tarball(&self, name: &NpmName, integrity: &Integrity, url: &str) -> Result<PathBuf, SolveError> {
        if self.inner.store.contains(integrity) {
            return Ok(self.inner.store.entry_dir(integrity));
        }
        let bytes = self.fetch(self.inner.registry.tarball(name, url)).map_err(|error| fetch_error(&error))?;
        self.inner.store.put(integrity, &bytes, &self.inner.limits).map_err(|error| store_error(&error))
    }

    /// The manifest of one version: its tarball goes in the store, and `manifest.ts` of the entry loads (it imports only
    /// `@ferrobase/client/manifest` and files of its package, and runs only in the pure context).
    fn load_manifest(&self, name: &NpmName, meta: &VersionMeta) -> Result<CompiledManifest, SolveError> {
        let key = (name.as_str().to_string(), RowKey::Registry(meta.version.as_str().to_string()));
        self.manifest_of(key, name, || {
            let integrity = meta.integrity(name).map_err(|error| npm_error(&error))?;
            self.put_tarball(name, &integrity, &meta.tarball)
        })
    }

    /// The manifest of the row `key`, read once: `dir` gives the store entry of the row, and its `manifest.ts` loads.
    fn manifest_of(
        &self,
        key: RowId,
        name: &NpmName,
        dir: impl FnOnce() -> Result<PathBuf, SolveError>,
    ) -> Result<CompiledManifest, SolveError> {
        if let Some(found) = locked(&self.inner.manifests).get(&key) {
            return Ok(found.clone());
        }
        let dir = dir()?;
        let label = format!("node_modules/{}/manifest.ts", name.as_str());
        let manifest = self
            .inner
            .handle
            .block_on(crate::manifest::load_manifest_dir(&self.inner.app, &dir, name.as_str(), &label))
            .map_err(|error| manifest_error(&error))?;
        locked(&self.inner.manifests).insert(key, manifest.clone());
        Ok(manifest)
    }

    /// The tree of the git spec `spec`, fetched with `trust`, read once for each spec text and trust of the operation (a
    /// branch that moves during the operation keeps its first commit). Blocks: the loader's file work runs on the thread
    /// of the caller.
    ///
    /// # Errors
    /// The code of the git loader (`git_host_unknown`, `git_too_many`, a fetch or a pick code, `git_package_json`, ...),
    /// or `stopped`.
    pub fn git_tree(&self, spec: &GitSpec, trust: Trust) -> Result<Arc<GitTree>, SolveError> {
        let key = (spec.text().to_owned(), trust == Trust::Trusted);
        if let Some(found) = locked(&self.inner.git_trees).get(&key) {
            return Ok(found.clone());
        }
        let inner = &self.inner;
        let tree = self
            .fetch(async { inner.git.tree(spec, &inner.git_settings, &inner.store, &inner.limits, trust).await.map_err(git_fetch_error) })
            .map_err(|error| fetch_error(&error))?;
        let tree = Arc::new(tree);
        locked(&self.inner.git_trees).insert(key, tree.clone());
        Ok(tree)
    }

    /// From now on the solve reads the npm name of `tree` from `tree`: its one version and its `manifest.ts`.
    pub fn add_git_root(&self, tree: Arc<GitTree>) {
        locked(&self.inner.git_roots).insert(tree.name.as_str().to_owned(), tree);
    }

    /// The tree of a git package of the solve.
    pub(crate) fn git_root(&self, npm: &NpmName) -> Option<Arc<GitTree>> {
        locked(&self.inner.git_roots).get(npm.as_str()).cloned()
    }

    /// Puts the tree of the git lock row `row` in the store when it is not there, and gives its directory: the archive of
    /// the stored commit (never of a ref), from the identity with the settings of now, written only when its tree value
    /// is the row's (C6, R11). Blocks.
    ///
    /// # Errors
    /// `npm_metadata` for a row with no git identity or no tree value, a fetch code, `git_integrity_mismatch` (nothing
    /// written), an archive code, `storage`, or `stopped`.
    pub fn put_git_row(&self, row: &LockRow, trust: Trust) -> Result<PathBuf, SolveError> {
        let label = format!("{}@{}", clipped(&row.name), clipped(&row.version));
        let Some(identity) = row.git.as_ref() else {
            return Err(SolveError { code: "npm_metadata", text: format!("the lock row of {label} is not a git row") });
        };
        let RowIntegrity::Tree(integrity) = RowIntegrity::of_row(row).map_err(|error| npm_error(&error))? else {
            return Err(SolveError { code: "npm_metadata", text: format!("the lock row of {label} has no tree value") });
        };
        if self.inner.store.contains_tree(&integrity) {
            return Ok(self.inner.store.tree_entry_dir(&integrity));
        }
        let inner = &self.inner;
        self.fetch(async {
            inner.git.refetch(identity, &integrity, &inner.git_settings, &inner.store, &inner.limits, trust).await.map_err(git_fetch_error)
        })
        .map_err(|error| fetch_error(&error))
    }
}

impl SolveIndex for NpmSource {
    fn candidates(&mut self, npm: &NpmName) -> Result<Vec<NpmCandidate>, SolveError> {
        if let Some(tree) = self.git_root(npm) {
            let meta = &tree.meta;
            return Ok(meta
                .version
                .package_version()
                .map(|version| NpmCandidate { version, deprecated: meta.deprecated, latest: true })
                .into_iter()
                .collect());
        }
        let packument = self.read_packument(npm).map_err(|error| fetch_error(&error))?;
        let latest = packument.dist_tags.get("latest");
        Ok(packument
            .candidates(None)
            .into_iter()
            .filter_map(|meta| {
                Some(NpmCandidate {
                    version: meta.version.package_version()?,
                    deprecated: meta.deprecated,
                    latest: latest.is_some_and(|latest| latest == meta.version.as_str()),
                })
            })
            .collect())
    }

    fn pick(&mut self, npm: &NpmName, request: &Request) -> Result<Option<PackageVersion>, SolveError> {
        if let Some(tree) = self.git_root(npm) {
            // A git package has no dist-tag: its one version answers a tag, and a range that it is in.
            let fits = match request {
                Request::Range(range) => range.satisfies(&tree.meta.version),
                Request::Tag(_) => true,
            };
            return Ok(tree.meta.version.package_version().filter(|_| fits));
        }
        let packument = self.read_packument(npm).map_err(|error| fetch_error(&error))?;
        Ok(packument.pick(request).and_then(|meta| meta.version.package_version()))
    }

    fn manifest(&mut self, npm: &NpmName, version: &PackageVersion) -> Result<CompiledManifest, SolveError> {
        if let Some(tree) = self.git_root(npm) {
            if tree.meta.version.as_str() != version.as_str() {
                return Err(SolveError {
                    code: "git_no_version",
                    text: format!("the git tree of {} has the version {}, not {version}", npm.as_str(), tree.meta.version.as_str()),
                });
            }
            let key = (npm.as_str().to_owned(), RowKey::Git(tree.identity.clone()));
            return self.manifest_of(key, npm, || Ok(tree.dir.clone()));
        }
        let packument = self.read_packument(npm).map_err(|error| fetch_error(&error))?;
        let meta = packument.versions.get(version.as_str()).ok_or_else(|| SolveError {
            code: "npm_no_version",
            text: format!("the registry has no version {version} of {}", npm.as_str()),
        })?;
        self.load_manifest(npm, meta)
    }

    fn git_source(&mut self, spec: &GitSpec, trusted: bool) -> Result<NpmName, SolveError> {
        let tree = NpmSource::git_tree(self, spec, if trusted { Trust::Trusted } else { Trust::Untrusted })?;
        let name = tree.name.clone();
        self.add_git_root(tree);
        Ok(name)
    }
}

impl Metadata for NpmSource {
    fn packument(&mut self, name: &NpmName) -> Result<Arc<Packument>, FetchError> {
        self.read_packument(name)
    }

    fn git_tree(&mut self, spec: &GitSpec, trust: Trust) -> Result<Arc<GitTree>, FetchError> {
        NpmSource::git_tree(self, spec, trust).map_err(|error| FetchError { code: error.code, message: error.text })
    }
}

/// What a refill of the store did (ruling 19 of plan 4g).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct RefillReport {
    /// The `name@version` of each lock row whose tarball the refill put in the store, in the order of the lock.
    pub fetched: Vec<String>,
    /// The warnings of the check of the pins: an `app` edge whose pin is outside the range of the edge.
    pub warnings: Vec<String>,
}

/// The npm settings of a data directory: the settings of `layers` and the tokens (ruling 14).
///
/// # Errors
/// `storage` when the stored secrets cannot be read; the refusal of a setting (`npm_registry_not_tls`, ...).
pub(crate) fn settings_of(
    data: &Path,
    layers: &Layers,
    registry: &SettingsRegistry,
    env_values: &ferrobase_auth::secrets::EnvValues,
    allow: Vec<ipnet::IpNet>,
) -> anyhow::Result<NpmSettings> {
    let secrets = npm_secrets(data, layers, env_values)?;
    NpmSettings::resolve(layers, registry, secrets, allow)
}

/// The refill of the store at a start and in `ferrobase package fetch` (ruling 19 of plan 4g). On a read-only open, it
/// reads `_package_lock` and the operator rows from npm and from git; it puts the tarball of each lock row whose store
/// entry is not there in the store (from the `resolved` URL of the row, checked against the integrity of the row, with
/// the token that the URL chooses), and the tree of each such git row (the archive of its locked commit, from its
/// identity with the git settings of now and the trust of `git_trust`, checked against its tree value); then it makes
/// the module tree of the lock and the link `sources/<package>/<link name>` of each operator row from npm or git again
/// (`source_link_name`), and checks each `app` edge against the pins of the app. It writes nothing to the database.
/// `settings` is called only when a tarball must be fetched. The caller holds the lock of the data directory, before any
/// write of the start.
///
/// # Errors
/// `package_store_missing` with each name, version and fetch code; `npm_pin_missing`; a tree that cannot be made; a
/// database that cannot be read.
pub(crate) async fn refill_store(
    data: &Path,
    app: &Path,
    settings: impl FnOnce() -> anyhow::Result<NpmSettings>,
) -> anyhow::Result<RefillReport> {
    let (data, app) = (data.to_path_buf(), app.to_path_buf());
    let read = data.clone();
    let InstalledNpm { lock, operator, trusted_git } = refill_step("storage", move || installed_npm(&read)).await?;
    if lock.is_empty() && operator.is_empty() {
        return Ok(RefillReport::default());
    }
    let open = data.clone();
    let store = refill_step("storage", move || Ok(Store::open(&open)?)).await?;
    let missing: Vec<LockRow> =
        lock.iter().filter(|row| !RowIntegrity::of_row(row).is_ok_and(|integrity| store.contains_of(&integrity))).cloned().collect();
    let mut report = RefillReport::default();
    if !missing.is_empty() {
        let settings = settings().map_err(|error| coded(&error, "invalid_config"))?;
        let source = NpmSource::new(&data, &app, settings).map_err(|error| coded(&error, "plan_internal_error"))?;
        // RL11: the trust of a git row is a function of the lock graph and of the trusted roots, as at the plan.
        let trusted = git_trust(&lock, &trusted_git);
        report.fetched = refill_step("package_store_missing", move || fetch_missing(&source, &missing, &trusted)).await?;
    }
    report.warnings = refill_step("plan_internal_error", move || make_tree(&data, &app, &lock, &operator)).await?;
    Ok(report)
}

/// `work` on a blocking thread. An error with no code of its own gets the code `code` (the text `code: message`).
async fn refill_step<T: Send + 'static>(
    code: &'static str,
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    let ended = ferrobase_log::spawn_blocking(work).await.map_err(anyhow::Error::from).and_then(|done| done);
    ended.map_err(|error| coded(&error, code))
}

/// The codes that the steps of a refill and its settings give (their own errors write the code at the start of the text).
const REFILL_CODES: &[&str] = &[
    "invalid_config",
    "storage",
    "plan_internal_error",
    "package_store_missing",
    "npm_pin_missing",
    "npm_case_conflict",
    "npm_lock_edge",
    "npm_lock_duplicate",
    "npm_not_a_package",
    "npm_name",
    "npm_version",
    "npm_metadata",
    "npm_integrity_missing",
    "npm_integrity_mismatch",
    "npm_registry_not_tls",
    "npm_tarball_url",
    "npm_fetch_failed",
    "npm_not_found",
    "npm_auth",
    "npm_too_large",
    "tarball_entry",
    "tarball_format",
    "tarball_too_large",
    // The codes of a refetch of a git row (`GitWork::refetch`) and of the start of the git client (`HttpForge::new`).
    "git_host_unknown",
    "git_spec",
    "git_not_tls",
    "git_url_credentials",
    "git_auth",
    "git_not_found",
    "git_fetch_failed",
    "git_too_large",
    "git_archive_mismatch",
    "git_integrity_mismatch",
    "git_path",
];

/// The error `error` as the text `code: message`: its own code when its text starts with a code of [`REFILL_CODES`], else
/// `code`. A foreign error (an I/O or a database error) can start with a word and `: `, which is not a code.
fn coded(error: &anyhow::Error, code: &str) -> anyhow::Error {
    let text = format!("{error:#}");
    match text.split_once(": ") {
        Some((own, message)) if REFILL_CODES.contains(&own) => anyhow::anyhow!("{own}: {message}"),
        _ => anyhow::anyhow!("{code}: {text}"),
    }
}

/// An operator package from npm or from git: its package name, its npm name, its version, and the identity of its root
/// lock row (`None` for a package from the registry).
type NpmOperator = (PackageName, NpmName, NpmVersion, Option<GitIdentity>);

/// What the database holds of npm and git.
#[derive(Default)]
struct InstalledNpm {
    /// The rows of `_package_lock`.
    lock: Vec<LockRow>,
    /// The operator rows of `_packages` from npm and from git.
    operator: Vec<NpmOperator>,
    /// The packages from git that are recorded as trusted (R6).
    trusted_git: BTreeSet<String>,
}

/// The rows of `_package_lock` and of `_packages`, on a read-only open. The npm name of an operator package from git is
/// the name of its root lock row (RL6). Blocks.
fn installed_npm(data: &Path) -> anyhow::Result<InstalledNpm> {
    use crate::operation::record::{has_table, read_only};
    let Some(conn) = read_only(data)? else { return Ok(InstalledNpm::default()) };
    let lock = if has_table(&conn, "_package_lock")? { ferrobase_data::package_lock::lock_rows_on(&conn)? } else { Vec::new() };
    let rows = if has_table(&conn, "_packages")? { ferrobase_data::packages::rows_on(&conn)? } else { Vec::new() };
    let mut operator = Vec::new();
    for row in rows.iter().filter(|row| crate::operation::npm::is_operator_npm(row)) {
        let npm = crate::operation::npm::npm_of(row).unwrap_or_default();
        let parsed = (PackageName::parse(&row.name).ok(), NpmName::parse(&npm).ok(), NpmVersion::parse(&row.version).ok());
        let (Some(package), Some(npm), Some(version)) = parsed else {
            anyhow::bail!("the operator row of {:?} names {:?} at {:?}, which is not an npm package version", row.name, npm, row.version);
        };
        operator.push((package, npm, version, None));
    }
    for row in rows.iter().filter(|row| crate::operation::npm::is_operator_git(row)) {
        let root = lock.iter().find(|lock_row| lock_row.package.as_deref() == Some(row.name.as_str()) && lock_row.git.is_some());
        let Some(root) = root.filter(|root| root.version == row.version) else {
            anyhow::bail!(
                "the operator row of {:?} at {:?} is from git, and the lock has no git root row of it at that version",
                row.name,
                row.version
            );
        };
        let parsed = (PackageName::parse(&row.name).ok(), NpmName::parse(&root.name).ok(), NpmVersion::parse(&row.version).ok());
        let (Some(package), Some(npm), Some(version)) = parsed else {
            anyhow::bail!(
                "the operator row of {:?} names {:?} at {:?}, which is not an npm package version",
                row.name,
                root.name,
                row.version
            );
        };
        operator.push((package, npm, version, root.git.clone()));
    }
    let trusted_git = crate::operation::npm::trusted_git_packages(&rows);
    Ok(InstalledNpm { lock, operator, trusted_git })
}

/// Puts the tarball or the tree of each row of `missing` in the store, with its integrity checked; a git row is fetched
/// with the trust of `trusted` (the rows of `git_trust`). Gives the `name@version` of each. Blocks.
///
/// # Errors
/// `package_store_missing`, with each row that failed and its code.
fn fetch_missing(source: &NpmSource, missing: &[LockRow], trusted: &BTreeSet<RowId>) -> anyhow::Result<Vec<String>> {
    let (mut fetched, mut failures) = (Vec::new(), Vec::new());
    for row in missing {
        let label = format!("{}@{}", row.name, row.version);
        let put = if row.git.is_some() {
            let trust = if trusted.contains(&row_id(row)) { Trust::Trusted } else { Trust::Untrusted };
            source.put_git_row(row, trust)
        } else {
            NpmName::parse(&row.name)
                .and_then(|name| Ok((name, Integrity::parse(&row.integrity)?)))
                .map_err(|error| npm_error(&error))
                .and_then(|(name, integrity)| source.put_tarball(&name, &integrity, &row.resolved))
        };
        match put {
            Ok(_) => {
                tracing::info!(name = %row.name, version = %row.version, "npm_store_refill");
                fetched.push(label);
            }
            Err(error) => failures.push(format!("{label}: {}: {}", error.code, error.text)),
        }
    }
    if !failures.is_empty() {
        anyhow::bail!(
            "package_store_missing: the store has no entry of the npm packages that the lockfile names, and the registry did not give them, so nothing was written: {}",
            failures.join("; ")
        );
    }
    Ok(fetched)
}

/// The module tree of the lock rows, the link `sources/<package>/<link name>` of each operator package (`<version>` from
/// npm, `<version>_git_<16 hex of its commit>` from git: `source_link_name`), and the check of each `app` edge against
/// the pins of the app: a pin that is gone stops (`npm_pin_missing`), a pin outside the range of its edge is a warning.
/// Blocks.
///
/// # Errors
/// The error of the module tree (`npm_pin_missing`, `package_store_missing`, a write that fails), or of a link.
fn make_tree(data: &Path, app: &Path, lock: &[LockRow], operator: &[NpmOperator]) -> anyhow::Result<Vec<String>> {
    let store = Store::open(data)?;
    let modules = Modules::open(data)?;
    modules.materialize(&store, lock, app).map_err(|error| anyhow::anyhow!("{error}"))?;
    for (package, npm, version, git) in operator {
        // The entry of a git root row is named by its identity, and its link by its version and its commit.
        let link = ferrobase_packages::npm::identity_link_name(version.as_str(), git.as_ref());
        modules.link_source(package, &link, &modules.package_dir(npm, version, git.as_ref()))?;
    }
    let pins = crate::app::npm_pins(app)?;
    let mut warnings = Vec::new();
    for row in lock {
        for text in [&row.dependencies, &row.peers] {
            for (key, edge) in parse_edges(text).map_err(|error| anyhow::anyhow!("{error}"))? {
                let target = edge.target(&key);
                let Some(pin) = pins.iter().find(|pin| edge.to == EdgeTarget::App && pin.name.as_str() == target) else { continue };
                if NpmRange::parse(&edge.range).is_ok_and(|range| !range.satisfies(&pin.version)) {
                    let warning = format!(
                        "npm_pin_out_of_range: {}@{} needs {target} {}, and the app has {target} {}",
                        row.name,
                        row.version,
                        clipped(&edge.range),
                        pin.version.as_str()
                    );
                    tracing::warn!("{warning}");
                    warnings.push(warning);
                }
            }
        }
    }
    Ok(warnings)
}

/// A text of the database that came from a registry, escaped and clipped to 120 characters for a message.
fn clipped(text: &str) -> String {
    text.escape_debug().take(120).collect()
}

/// The secrets of the npm settings (ruling 14): each from the process environment or the `.env` file (an empty value is
/// set, and hides a stored secret), else from the stored secrets of the data directory, which a command with no server
/// reads with the key file of the directory.
///
/// # Errors
/// `storage` when the stored secrets cannot be read.
pub fn npm_secrets(data: &Path, layers: &Layers, env_values: &ferrobase_auth::secrets::EnvValues) -> anyhow::Result<NpmSecrets> {
    // Each token goes straight into a `Zeroizing`: no plain `String` holds one (the env value is the layer's own).
    let from_env = |key: &str| layers.env.get(&SettingsRegistry::env_name(key)).map(|(value, _)| value);
    let stored = |key: &str| -> anyhow::Result<Option<Zeroizing<String>>> {
        ferrobase_auth::config_secrets::stored_secret_offline(data, env_values, key).map_err(|error| anyhow::anyhow!("{error}"))
    };
    let default = match from_env(TOKEN_KEY) {
        Some(value) => Some(Zeroizing::new(value.to_string())),
        None => stored(TOKEN_KEY)?,
    };
    let tokens_of = |text: &str, separator: char| -> Vec<Zeroizing<String>> {
        text.split(separator).map(str::trim).filter(|item| !item.is_empty()).map(|item| Zeroizing::new(item.to_string())).collect()
    };
    // The env value of a list is split on `,`; the stored one has one item for each line.
    let list = |key: &str| -> anyhow::Result<Vec<Zeroizing<String>>> {
        Ok(match from_env(key) {
            Some(value) => tokens_of(value, ','),
            None => stored(key)?.map_or_default(|text| tokens_of(&text, '\n')),
        })
    };
    Ok(NpmSecrets {
        default_token: default.filter(|token| !token.is_empty()),
        host_tokens: list(TOKENS_KEY)?,
        git_tokens: list(GIT_TOKENS_KEY)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrobase_packages::npm::git::{
        HttpForge,
        fake::{FakeComment, FakeCommit, FakeForge, FakeKind, FakeRepo},
    };
    use ferrobase_sync::test_support::HANG_GUARD;

    const MAIN: &str = "0123456789abcdef0123456789abcdef01234567";
    const LIMITS: UnpackLimits = UnpackLimits { max_bytes: 1 << 20, max_entries: 1000 };
    const CRM_MANIFEST: &str = "import { defineManifest } from '@ferrobase/client/manifest'\n\nexport default defineManifest({\n    name: 'crm',\n    version: '1.2.3',\n    description: 'A package from git',\n    peerVersions: { ferrobase: '*' },\n})\n";

    /// A registry that the test never reaches.
    struct Nowhere;

    impl Registry for Nowhere {
        fn packument<'a>(&'a self, _: &'a NpmName) -> futures_util::future::BoxFuture<'a, Result<Vec<u8>, FetchError>> {
            Box::pin(async { Err(FetchError { code: "npm_unreachable", message: "no registry in this test".to_string() }) })
        }

        fn tarball<'a>(&'a self, _: &'a NpmName, _: &'a str) -> futures_util::future::BoxFuture<'a, Result<Vec<u8>, FetchError>> {
            Box::pin(async { Err(FetchError { code: "npm_unreachable", message: "no registry in this test".to_string() }) })
        }
    }

    /// A public gitea fake with the repo `acme/crm`: `main` (and `HEAD`) is `MAIN`, a package `@acme/crm@1.2.3`.
    async fn crm_forge() -> FakeForge {
        let files = vec![
            ("package.json".to_owned(), br#"{"name":"@acme/crm","version":"1.2.3"}"#.to_vec()),
            ("manifest.ts".to_owned(), CRM_MANIFEST.as_bytes().to_vec()),
        ];
        let repo = FakeRepo {
            parts: vec!["acme".to_owned(), "crm".to_owned()],
            refs: vec![("refs/heads/main".to_owned(), MAIN.to_owned())],
            peeled: Vec::new(),
            head: Some("refs/heads/main".to_owned()),
            commits: vec![FakeCommit { sha: MAIN.to_owned(), files, comment: FakeComment::Sha }],
        };
        FakeForge::start(FakeKind::Gitea, vec![repo]).await
    }

    /// The data and the app directories (0700).
    fn private_dirs() -> tempfile::TempDir {
        let dir = ferrobase_testlog::private_tempdir();
        std::fs::set_permissions(dir.path(), std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        std::fs::create_dir_all(dir.path().join("app")).unwrap();
        dir
    }

    /// A source whose forge is `fake` (named in `packages.gitHosts`), on the data directory of `dir`.
    fn source_of(dir: &Path, fake: &FakeForge) -> NpmSource {
        let settings = GitSettings::new(LIMITS.max_bytes).with_host(&fake.host_item(), fake.kind().setting()).unwrap();
        let forge = HttpForge::new(settings.clone(), Arc::new(tokio::sync::Semaphore::new(2))).unwrap();
        NpmSource::with_sources(&dir.join("data"), &dir.join("app"), Arc::new(Nowhere), Arc::new(forge), settings, LIMITS).unwrap()
    }

    fn crm_spec(fake: &FakeForge) -> GitSpec {
        GitSpec::parse_top(&format!("git+http://{}/acme/crm", fake.host_item())).unwrap().unwrap()
    }

    /// Runs `work` on a blocking thread, as an operation calls the source.
    async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
        tokio::time::timeout(HANG_GUARD, ferrobase_log::spawn_blocking(work)).await.expect("the work did not end").unwrap()
    }

    fn archive_paths(fake: &FakeForge) -> Vec<String> {
        fake.requests().into_iter().map(|request| request.path).filter(|path| path.contains("/archive/")).collect()
    }

    /// A git root of the solve answers the solver from its tree: one candidate, a pick of its version, and the manifest
    /// from `manifest.ts` of the tree. No packument is read (the registry is not reachable).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_git_root_answers_the_solve() {
        let dir = private_dirs();
        let fake = crm_forge().await;
        let mut source = source_of(dir.path(), &fake);
        let spec = crm_spec(&fake);
        let (candidates, pick, manifest) = blocking(move || {
            let tree = source.git_tree(&spec, Trust::Trusted).unwrap();
            source.add_git_root(tree);
            let npm = NpmName::parse("@acme/crm").unwrap();
            let candidates = source.candidates(&npm);
            let pick = source.pick(&npm, &Request::Range(NpmRange::parse("^1").unwrap()));
            let manifest = source.manifest(&npm, &PackageVersion::parse("1.2.3").unwrap());
            (candidates, pick, manifest)
        })
        .await;
        let candidates = candidates
            .map(|list| list.into_iter().map(|each| (each.version.as_str().to_owned(), each.deprecated, each.latest)).collect::<Vec<_>>())
            .map_err(|error| error.code);
        assert_eq!(candidates, Ok(vec![("1.2.3".to_owned(), false, true)]));
        assert_eq!(
            pick.map(|version| version.map(|version| version.as_str().to_owned())).map_err(|error| error.code),
            Ok(Some("1.2.3".to_owned()))
        );
        let manifest = manifest.map(|manifest| (manifest.name, manifest.version)).map_err(|error| error.code);
        assert_eq!(manifest, Ok(("crm".to_owned(), "1.2.3".to_owned())));
    }

    /// Two asks of one spec and trust read the archive of the commit once (one tree for the operation).
    #[tokio::test(flavor = "multi_thread")]
    async fn the_tree_is_read_once_per_identity() {
        let dir = private_dirs();
        let fake = crm_forge().await;
        let source = source_of(dir.path(), &fake);
        let spec = crm_spec(&fake);
        let (first, second) = blocking(move || {
            let first = source.git_tree(&spec, Trust::Trusted).unwrap();
            let second = source.git_tree(&spec, Trust::Trusted).unwrap();
            (first, second)
        })
        .await;
        assert_eq!(first.identity, second.identity);
        assert_eq!(archive_paths(&fake), vec![format!("/api/v1/repos/acme/crm/archive/{MAIN}.tar.gz")]);
    }

    /// A git lock row whose store entry is gone is fetched again by its locked SHA: one archive request, no refs read.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_missing_git_row_is_fetched_again_by_its_sha() {
        let dir = private_dirs();
        let fake = crm_forge().await;
        let first = source_of(dir.path(), &fake);
        let spec = crm_spec(&fake);
        let tree = blocking(move || first.git_tree(&spec, Trust::Trusted).unwrap()).await;
        let row = LockRow {
            name: tree.name.as_str().to_owned(),
            version: tree.meta.version.as_str().to_owned(),
            integrity: tree.integrity.to_text(),
            resolved: tree.meta.tarball.clone(),
            package: Some("crm".to_owned()),
            dependencies: "{}".to_owned(),
            peers: "{}".to_owned(),
            optional: false,
            os: Vec::new(),
            cpu: Vec::new(),
            libc: Vec::new(),
            git: Some(tree.identity.clone()),
        };
        let data = dir.path().join("data");
        ferrobase_packages::npm::store::make_writable_for_tests(&data).unwrap();
        std::fs::remove_dir_all(data.join("packages/store")).unwrap();
        // The branch moves: the refetch reads the locked commit, never the branch.
        fake.set_ref("refs/heads/main", "fedcba9876543210fedcba9876543210fedcba98");
        let before = fake.requests().len();

        let second = source_of(dir.path(), &fake);
        let put = blocking(move || second.put_git_row(&row, Trust::Trusted)).await;
        let dir_of = put.map_err(|error| error.code);
        assert_eq!(dir_of.as_ref().ok(), Some(&tree.dir));
        assert!(tree.dir.join("manifest.ts").is_file());
        let paths: BTreeSet<String> = fake.requests().into_iter().skip(before).map(|request| request.path).collect();
        assert_eq!(paths, BTreeSet::from([format!("/api/v1/repos/acme/crm/archive/{MAIN}.tar.gz")]));
    }

    /// A code of the text of a foreign error is a code only when the list of the codes of a refill has it (final pass of
    /// Task 14): the text of an I/O or a database error can start with a word and `: `.
    #[test]
    fn only_a_known_code_leads_the_text_of_an_error() {
        let foreign = anyhow::anyhow!("disk_full: no room left");
        assert_eq!(coded(&foreign, "storage").to_string(), "storage: disk_full: no room left");
        let plain = anyhow::anyhow!("no room left");
        assert_eq!(coded(&plain, "storage").to_string(), "storage: no room left");

        // The twins: each code of the list keeps its place.
        assert!(REFILL_CODES.contains(&"package_store_missing") && REFILL_CODES.contains(&"npm_pin_missing"));
        // Each code of a refetch of a git row (`GitWork::refetch`) and of the start of the git client keeps its place.
        let git = [
            "git_host_unknown",
            "git_spec",
            "git_not_tls",
            "git_url_credentials",
            "git_auth",
            "git_not_found",
            "git_fetch_failed",
            "git_too_large",
            "git_archive_mismatch",
            "git_integrity_mismatch",
            "git_path",
        ];
        for code in git {
            let own = anyhow::anyhow!("{code}: a reason");
            assert_eq!(coded(&own, "plan_internal_error").to_string(), format!("{code}: a reason"));
        }
        for code in REFILL_CODES {
            let own = anyhow::anyhow!("{code}: a reason");
            assert_eq!(coded(&own, "storage").to_string(), format!("{code}: a reason"));
        }
    }
}
