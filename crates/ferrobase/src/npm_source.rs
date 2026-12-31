//! The npm source of one package operation (plan 4g, Task 13): the registry, the store and the packuments that one operation
//! reads, as the two indexes that the solver and the resolver read. Its methods block (a fetch waits on the runtime of the
//! caller), so the operation calls them from `spawn_blocking`.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, PoisonError},
};

use anyhow::Context;
use ferrobase_config::{Layers, Registry as SettingsRegistry};
use ferrobase_data::{PackageName, package_lock::LockRow};
use ferrobase_packages::{
    manifest::{CompiledManifest, ManifestError},
    npm::{
        EdgeTarget, FetchError, HttpRegistry, Integrity, Metadata, Modules, NpmError, NpmName, NpmRange, NpmVersion, Packument, Registry,
        Request, RowIntegrity, Store, StoreError, UnpackLimits, VersionMeta, parse_edges,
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
}

impl NpmPlan {
    /// The JSON text of the `source` column of the row of `package` (ruling 21): `{"npm", "integrity", "range"}`.
    #[must_use]
    pub fn source_json(&self, package: &str) -> Option<String> {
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
    limits: UnpackLimits,
    store: Store,
    handle: tokio::runtime::Handle,
    packuments: Mutex<BTreeMap<String, Arc<Packument>>>,
    manifests: Mutex<BTreeMap<(String, String), CompiledManifest>>,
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
        NpmSource::with_registry(data, app, Arc::new(registry), settings.limits)
    }

    /// The source with a registry that the caller gives (a test makes one).
    ///
    /// # Errors
    /// A store that cannot be opened, no Tokio runtime.
    pub fn with_registry(data: &Path, app: &Path, registry: Arc<dyn Registry>, limits: UnpackLimits) -> anyhow::Result<NpmSource> {
        let store = Store::open(data).with_context(|| format!("cannot open the npm store of {}", data.display()))?;
        let handle = tokio::runtime::Handle::try_current().context("an npm operation needs a Tokio runtime")?;
        Ok(NpmSource {
            inner: Arc::new(Inner {
                data: data.to_path_buf(),
                app: app.to_path_buf(),
                registry,
                limits,
                store,
                handle,
                packuments: Mutex::new(BTreeMap::new()),
                manifests: Mutex::new(BTreeMap::new()),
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
        let key = (name.as_str().to_string(), meta.version.as_str().to_string());
        if let Some(found) = locked(&self.inner.manifests).get(&key) {
            return Ok(found.clone());
        }
        let integrity = meta.integrity(name).map_err(|error| npm_error(&error))?;
        let dir = self.put_tarball(name, &integrity, &meta.tarball)?;
        let label = format!("node_modules/{}/manifest.ts", name.as_str());
        let manifest = self
            .inner
            .handle
            .block_on(crate::manifest::load_manifest_dir(&self.inner.app, &dir, name.as_str(), &label))
            .map_err(|error| manifest_error(&error))?;
        locked(&self.inner.manifests).insert(key, manifest.clone());
        Ok(manifest)
    }
}

impl SolveIndex for NpmSource {
    fn candidates(&mut self, npm: &NpmName) -> Result<Vec<NpmCandidate>, SolveError> {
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
        let packument = self.read_packument(npm).map_err(|error| fetch_error(&error))?;
        Ok(packument.pick(request).and_then(|meta| meta.version.package_version()))
    }

    fn manifest(&mut self, npm: &NpmName, version: &PackageVersion) -> Result<CompiledManifest, SolveError> {
        let packument = self.read_packument(npm).map_err(|error| fetch_error(&error))?;
        let meta = packument.versions.get(version.as_str()).ok_or_else(|| SolveError {
            code: "npm_no_version",
            text: format!("the registry has no version {version} of {}", npm.as_str()),
        })?;
        self.load_manifest(npm, meta)
    }
}

impl Metadata for NpmSource {
    fn packument(&mut self, name: &NpmName) -> Result<Arc<Packument>, FetchError> {
        self.read_packument(name)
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

/// The refill of the store at a start and in `ferrobase package fetch` (ruling 19 of plan 4g). On a read-only open, it reads
/// `_package_lock` and the operator rows from npm; it puts the tarball of each lock row whose store entry is not there in
/// the store (from the `resolved` URL of the row, checked against the integrity of the row, with the token that the URL
/// chooses); then it makes the module tree of the lock and the link `sources/<package>/<version>` of each operator row from
/// npm again, and checks each `app` edge against the pins of the app. It writes nothing to the database. `settings` is called
/// only when a tarball must be fetched. The caller holds the lock of the data directory, before any write of the start.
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
    let (lock, operator) = refill_step("storage", move || installed_npm(&read)).await?;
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
        report.fetched = refill_step("package_store_missing", move || fetch_missing(&source, &missing)).await?;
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

/// An operator package from npm: its package name, its npm name and its version.
type NpmOperator = (PackageName, NpmName, NpmVersion);

/// The rows of `_package_lock` and the operator rows of `_packages` from npm, on a read-only open. Blocks.
fn installed_npm(data: &Path) -> anyhow::Result<(Vec<LockRow>, Vec<NpmOperator>)> {
    use crate::operation::record::{has_table, read_only};
    let Some(conn) = read_only(data)? else { return Ok((Vec::new(), Vec::new())) };
    let lock = if has_table(&conn, "_package_lock")? { ferrobase_data::package_lock::lock_rows_on(&conn)? } else { Vec::new() };
    let rows = if has_table(&conn, "_packages")? { ferrobase_data::packages::rows_on(&conn)? } else { Vec::new() };
    let mut operator = Vec::new();
    for row in rows.iter().filter(|row| crate::operation::npm::is_operator_npm(row)) {
        let npm = crate::operation::npm::npm_of(row).unwrap_or_default();
        let parsed = (PackageName::parse(&row.name).ok(), NpmName::parse(&npm).ok(), NpmVersion::parse(&row.version).ok());
        let (Some(package), Some(npm), Some(version)) = parsed else {
            anyhow::bail!("the operator row of {:?} names {:?} at {:?}, which is not an npm package version", row.name, npm, row.version);
        };
        operator.push((package, npm, version));
    }
    Ok((lock, operator))
}

/// Puts the tarball of each row of `missing` in the store, with its integrity checked. Gives the `name@version` of each.
/// Blocks.
///
/// # Errors
/// `package_store_missing`, with each row that failed and its code.
fn fetch_missing(source: &NpmSource, missing: &[LockRow]) -> anyhow::Result<Vec<String>> {
    let (mut fetched, mut failures) = (Vec::new(), Vec::new());
    for row in missing {
        let label = format!("{}@{}", row.name, row.version);
        let put = NpmName::parse(&row.name)
            .and_then(|name| Ok((name, Integrity::parse(&row.integrity)?)))
            .map_err(|error| npm_error(&error))
            .and_then(|(name, integrity)| source.put_tarball(&name, &integrity, &row.resolved));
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

/// The module tree of the lock rows, the link `sources/<package>/<version>` of each operator package from npm, and the
/// check of each `app` edge against the pins of the app: a pin that is gone stops (`npm_pin_missing`), a pin outside the
/// range of its edge is a warning. Blocks.
///
/// # Errors
/// The error of the module tree (`npm_pin_missing`, `package_store_missing`, a write that fails), or of a link.
fn make_tree(data: &Path, app: &Path, lock: &[LockRow], operator: &[NpmOperator]) -> anyhow::Result<Vec<String>> {
    let store = Store::open(data)?;
    let modules = Modules::open(data)?;
    modules.materialize(&store, lock, app).map_err(|error| anyhow::anyhow!("{error}"))?;
    for (package, npm, version) in operator {
        // An operator package from npm has a registry root row (`git` is `None`).
        modules.link_source(package, version.as_str(), &modules.package_dir(npm, version, None))?;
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
        for code in REFILL_CODES {
            let own = anyhow::anyhow!("{code}: a reason");
            assert_eq!(coded(&own, "storage").to_string(), format!("{code}: a reason"));
        }
    }
}
