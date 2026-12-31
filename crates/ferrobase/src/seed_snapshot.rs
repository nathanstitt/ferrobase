//! The snapshot of a seed run, its key, its cache and its restore (plan 4d, Task 7; rulings 14 to 17, 21, 40, 41).
//!
//! A start that seeds (`ferrobase dev --seed`, and `test-server` in a later task) finds one of two databases. An empty one
//! gets the snapshot of its environment: made one time by a fresh seed run under a lock, kept in `<cache>/seed/<key>/`, and
//! copied into the data directory with a new database id. A database that holds data gets an in-place run on the first
//! backend: the caller runs it with the environment that `seed_at_start` gives back.
//!
//! The cache is a value of the start (`SeedCache`); no state is global. The lock `<cache>/seed/lock` is a file lock, so
//! two processes of one app share one make: the second waits, then reuses the snapshot.
use std::{
    future::Future,
    io::Read as _,
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use anyhow::{Context as _, anyhow, bail};
use ferrobase_auth::secrets::{EnvValues, SECRET_KEY_ENV};
use ferrobase_backup::copy::{SystemPacer, copy_database, open_source};
use ferrobase_config::{Layers, Registry};
use ferrobase_data::HookTimer;
use ferrobase_js::seed::SeedEnv;
use ferrobase_log::spawn::FileLock;
use rusqlite::OptionalExtension as _;
use sha2::{Digest as _, Sha256};

use crate::{
    Settings,
    app::App,
    backend::{AuthInputs, BackendInputs, migration_files},
    seed_run::{FreshRun, RunKind, SeedRun, run_seeds},
    server_code_settings::ServerCodeSettings,
};

/// What a start seeds (rulings 20, 21): the environment, the cache directory (`<app>/.ferrobase/cache`), the first day of
/// the seed clock, and the call limit of a seed. The caller resolves each one from its flag and its settings
/// (`on_start_of`).
#[derive(Debug, Clone)]
pub struct SeedOnStart {
    /// The environment.
    pub env: SeedEnv,
    /// The cache directory; the snapshots are in its `seed` directory.
    pub cache: PathBuf,
    /// The start of the seed clock in ms (`seed.clock`, ruling 18).
    pub start_ms: i64,
    /// True for `seed.clock = now`: the clock of `test-server` is then the system time at each open, not `start_ms`.
    pub real_time: bool,
    /// The minutes that the seed's local midnight comes before UTC midnight (`seed.utcOffsetMinutes`).
    pub utc_offset_minutes: i16,
    /// The call limit and the turn limit of a seed (ruling 46).
    pub limit: Duration,
    /// The hash of the running executable for the snapshot key, computed at most one time for this value and its clones.
    pub binary: BinaryId,
}

/// The hex SHA-256 of the running executable (a part of the snapshot key), computed on first use and then kept (ruling
/// 41; plan test-e2e, ruling 26). The clones of one value share the result: `test-server` opens each reset with a clone of
/// the settings of its start, so the start and its resets compute it one time. It is a value of the start, not a static.
/// `dev --seed` and the hidden `seed-snapshot` command seed one time for each process, so they need no more than this.
#[derive(Debug, Clone, Default)]
pub struct BinaryId(Arc<tokio::sync::OnceCell<String>>);

impl BinaryId {
    /// The hash: the kept one, or a new one on the blocking pool.
    ///
    /// # Errors
    ///
    /// The executable cannot be found or read.
    pub(crate) async fn get(&self) -> anyhow::Result<String> {
        let id = self
            .0
            .get_or_try_init(|| async { ferrobase_log::spawn_blocking(binary_id).await.context("the hash of the executable did not end")? })
            .await?;
        Ok(id.clone())
    }
}

/// The seed of a start that seeded, for the `seed` of its ready line (plan test-e2e, ruling 4): the environment, the start
/// of the seed clock, `seed.utcOffsetMinutes`, and the key of the snapshot that the start restored. The key holds no
/// secret: it is a hash of the inputs of [`snapshot_key`], which leaves the secrets out.
#[derive(Debug, Clone)]
pub(crate) struct SeedReady {
    pub(crate) env: SeedEnv,
    pub(crate) start_ms: i64,
    pub(crate) utc_offset_minutes: i16,
    pub(crate) key: String,
}

impl SeedReady {
    /// The seed of a start that seeded on `on`. A start of the harness has a new data directory, so it always restores a
    /// snapshot; a start that ran in place (no key) is refused, as `@ferrobase/client/testing` refuses a seed with no key.
    ///
    /// # Errors
    ///
    /// The start restored no snapshot.
    pub(crate) fn of_start(on: &SeedOnStart, started: Started) -> anyhow::Result<SeedReady> {
        let Some(key) = started.key else {
            bail!("the seed of the test server ran in place: its data directory was not empty, so no snapshot was restored");
        };
        Ok(SeedReady { env: on.env.clone(), start_ms: on.start_ms, utc_offset_minutes: on.utc_offset_minutes, key })
    }

    /// `{"day": "YYYY-MM-DD", "startMs": ms, "utcOffsetMinutes": minutes, "env": name, "key": key}`.
    pub(crate) fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "day": ferrobase_data::seed::day_text(self.start_ms),
            "startMs": self.start_ms,
            "utcOffsetMinutes": self.utc_offset_minutes,
            "env": self.env.as_str(),
            "key": self.key,
        })
    }
}

/// The seed of a start as its flag and its settings give it: `flag` is the name after `--env` (or none), `default` the
/// environment of a start with neither the flag nor `seed.env`.
///
/// # Errors
///
/// A name, a clock, an offset or a limit that the settings refuse.
pub(crate) fn on_start_of(
    flag: Option<&str>,
    app: &Path,
    layers: &Layers,
    registry: &Registry,
    default: &str,
) -> anyhow::Result<SeedOnStart> {
    let env = crate::seed_settings::seed_env_of(flag, layers, registry, default)?;
    let limit = crate::seed_settings::seed_limit_of(None, layers, registry)?;
    let start = crate::seed_settings::seed_start_of(layers, registry)?;
    let utc_offset_minutes = crate::seed_settings::seed_utc_offset_of(layers, registry)?;
    Ok(SeedOnStart {
        env,
        cache: app.join(".ferrobase").join("cache"),
        start_ms: start.start_ms(now_ms()),
        real_time: start == ferrobase_data::seed::SeedStart::Now,
        utc_offset_minutes,
        limit,
        binary: BinaryId::default(),
    })
}

/// The system time in ms.
fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(0))
}

/// The snapshots that stay after a make, the current one included (ruling 15).
const KEEP: usize = 5;

/// The format text in the key.
const KEY_FORMAT: &str = "ferrobase-seed/3";

/// A future that a make gives. It borrows the inputs of the start, so it is not `'static`.
pub(crate) type MakeFuture<'a> = Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + 'a>>;

/// True when some package of the app has a seed: a JS package with `seed.ts`, or an installed Rust package whose decl says
/// `has_seed`.
pub(crate) fn has_seed(app: &App) -> bool {
    app.packages.iter().any(|package| package.manifest.seed.is_some() || package.rust().is_some_and(|rust| rust.decl().has_seed))
}

/// Each table whose rows count as data, with the static statement that tells whether it exists.
const DATA_TABLES: [(&str, &str); 7] = [
    ("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'users')", "SELECT EXISTS (SELECT 1 FROM users)"),
    ("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_secrets')", "SELECT EXISTS (SELECT 1 FROM _secrets)"),
    ("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_kv')", "SELECT EXISTS (SELECT 1 FROM _kv)"),
    (
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_oauth_providers')",
        "SELECT EXISTS (SELECT 1 FROM _oauth_providers)",
    ),
    (
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_tls_certs')",
        "SELECT EXISTS (SELECT 1 FROM _tls_certs)",
    ),
    (
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_acme_accounts')",
        "SELECT EXISTS (SELECT 1 FROM _acme_accounts)",
    ),
    ("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_totp')", "SELECT EXISTS (SELECT 1 FROM _totp)"),
];

/// True when the data directory holds no data (rulings 17, 40; fix round 1, item 5): no `db/data.sqlite`, a file with no
/// `_meta` table, or `_meta('seq') = 0` and no row in `users`, `_secrets`, `_kv`, `_oauth_providers`, `_tls_certs`,
/// `_acme_accounts` and `_totp`. A restore deletes the keyed rows that the master key wraps, so a database that has one of
/// them is not empty. A read with static SQL; nothing is written.
///
/// # Errors
///
/// The database file cannot be read, or it is a link.
pub(crate) fn is_empty(data: &Path) -> anyhow::Result<bool> {
    // The directory is resolved one time (it can sit behind a link, as `/var` does on macOS), so the open can refuse a link
    // in the rest of the path.
    let data = match std::fs::canonicalize(data) {
        Ok(found) => found,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", data.display())),
    };
    let file = data.join("db").join("data.sqlite");
    match std::fs::symlink_metadata(&file) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", file.display())),
    }
    let conn = ferrobase_data::connection::open_unchanged(&file, true).with_context(|| format!("cannot open {}", file.display()))?;
    let has_meta: bool = conn
        .query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_meta')", [], |row| row.get(0))
        .with_context(|| format!("cannot read {}", file.display()))?;
    if !has_meta {
        return Ok(true);
    }
    let seq: Option<i64> = conn
        .query_row("SELECT value FROM _meta WHERE key = 'seq'", [], |row| row.get(0))
        .optional()
        .with_context(|| format!("cannot read {}", file.display()))?;
    if seq.unwrap_or(0) != 0 {
        return Ok(false);
    }
    for (exists, any) in DATA_TABLES {
        let there: bool = conn.query_row(exists, [], |row| row.get(0)).with_context(|| format!("cannot read {}", file.display()))?;
        if there && conn.query_row(any, [], |row| row.get::<_, bool>(0)).with_context(|| format!("cannot read {}", file.display()))? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The hex SHA-256 of the file `path`.
fn hash_file(path: &Path) -> anyhow::Result<String> {
    let mut file = std::fs::File::open(path).with_context(|| format!("cannot read {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 256 * 1024];
    loop {
        let count = file.read(&mut buffer).with_context(|| format!("cannot read {}", path.display()))?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(data_encoding::HEXLOWER.encode(&hasher.finalize()))
}

/// The hex SHA-256 of the running executable (ruling 41). A start calls it through [`BinaryId`], which computes it one
/// time for the start and its resets. Each call logs `binary_id_computed` (`info`), which the tests count.
///
/// # Errors
///
/// The executable cannot be found or read.
fn binary_id() -> anyhow::Result<String> {
    let id = hash_file(&std::env::current_exe().context("cannot find the running executable")?)?;
    tracing::info!(event = "binary_id_computed", "binary_id_computed: the hash of the running executable for the snapshot key");
    Ok(id)
}

/// The package, the path and the SHA-256 of each file of each `seed-assets` directory, sorted.
fn seed_assets(app: &App) -> anyhow::Result<Vec<(String, String, String)>> {
    let mut found = Vec::new();
    for package in &app.packages {
        let Some(dir) = package.local_dir() else { continue };
        let root = dir.join("seed-assets");
        if !root.is_dir() {
            continue;
        }
        let canonical = std::fs::canonicalize(&root).with_context(|| format!("cannot read {}", root.display()))?;
        // The walk follows no link (so a cycle ends); a link is read as the run reads it: a link that leads out of the
        // directory is refused, a link to a file counts as that file, and a link to a directory adds nothing (the files
        // under it have their own paths).
        for entry in walkdir::WalkDir::new(&root).follow_links(false).sort_by_file_name() {
            let entry = entry.with_context(|| format!("cannot read {}", root.display()))?;
            let file = if entry.file_type().is_symlink() {
                let target =
                    std::fs::canonicalize(entry.path()).with_context(|| format!("cannot read the link {}", entry.path().display()))?;
                if !target.starts_with(&canonical) {
                    bail!("seed_asset_path: the link {} leads out of the seed-assets directory of the package", entry.path().display());
                }
                target
            } else {
                entry.path().to_path_buf()
            };
            if !std::fs::metadata(&file).with_context(|| format!("cannot read {}", file.display()))?.is_file() {
                continue;
            }
            let relative = entry.path().strip_prefix(&root).with_context(|| format!("cannot name {}", entry.path().display()))?;
            let path: Vec<String> = relative.components().map(|part| part.as_os_str().to_string_lossy().into_owned()).collect();
            found.push((package.name.as_str().to_string(), path.join("/"), hash_file(&file)?));
        }
    }
    found.sort();
    Ok(found)
}

/// The text that the key hashes (ruling 14, with the executable of ruling 41), in the order of the plan.
#[derive(serde::Serialize)]
struct KeyText<'a> {
    format: &'static str,
    binary: &'a str,
    env: &'a str,
    start: i64,
    utc_offset_minutes: i16,
    ledger: Vec<(String, &'a str, String)>,
    schemas: &'a [(String, String)],
    packages: Vec<(&'a str, &'static str, &'a str)>,
    bundle: String,
    assets: Vec<(String, String, String)>,
    /// The hex SHA-256 of the canonical JSON of the package settings that the seed run gets (plan test-e2e, ruling 9).
    settings: String,
}

/// The kind of a package as the key names it.
fn kind_name(kind: ferrobase_packages::manifest::PackageKind) -> &'static str {
    match kind {
        ferrobase_packages::manifest::PackageKind::Js => "js",
        ferrobase_packages::manifest::PackageKind::Rust => "rust",
    }
}

/// The key of a snapshot: the hex SHA-256 of the JSON text of everything that a seed run reads from the app (ruling 14,
/// with the executable of ruling 41), of the start of the clock (`seed.clock`), of `seed.utcOffsetMinutes`, and of the
/// package settings that the run gets (plan test-e2e, ruling 9). The secrets of the packages, the auth settings, other
/// settings and the env values are not in it: a seed that reads a changed secret or auth setting reuses an old snapshot.
/// No value derived from a secret is in a cache path.
///
/// # Errors
///
/// A seed asset that cannot be read.
pub(crate) fn snapshot_key(
    inputs: &BackendInputs,
    env: &SeedEnv,
    start_ms: i64,
    utc_offset_minutes: i16,
    binary: &str,
) -> anyhow::Result<String> {
    let mut bundle = Sha256::new();
    for module in &inputs.bundle.modules {
        for text in [&module.name, &module.code] {
            bundle.update((text.len() as u64).to_le_bytes());
            bundle.update(text.as_bytes());
        }
    }
    // The snapshot holds the ledger, which stores each stored step module.
    for (key, code) in &inputs.bundle.step_modules {
        for text in [key, code] {
            bundle.update((text.len() as u64).to_le_bytes());
            bundle.update(text.as_bytes());
        }
    }
    let text = KeyText {
        format: KEY_FORMAT,
        binary,
        env: env.as_str(),
        start: start_ms,
        utc_offset_minutes,
        ledger: migration_files(&inputs.migrations),
        schemas: &inputs.app.compiled,
        packages: inputs
            .app
            .packages
            .iter()
            .map(|package| (package.name.as_str(), kind_name(package.manifest.kind), package.manifest.version.as_str()))
            .collect(),
        bundle: data_encoding::HEXLOWER.encode(&bundle.finalize()),
        assets: seed_assets(&inputs.app)?,
        settings: data_encoding::HEXLOWER
            .encode(&Sha256::digest(inputs.package_config.canonical_json().context("cannot write the package settings of the key")?)),
    };
    let json = serde_json::to_vec(&text).context("cannot write the key text")?;
    Ok(data_encoding::HEXLOWER.encode(&Sha256::digest(json)))
}

/// The cache of snapshots of one app: the directory `<cache>/seed`.
pub(crate) struct SeedCache {
    /// The cache directory (`<app>/.ferrobase/cache`), with a cache directory tag.
    cache: PathBuf,
    root: PathBuf,
}

impl SeedCache {
    /// The cache in `<cache>/seed`. It makes no directory.
    pub(crate) fn new(cache: &Path) -> SeedCache {
        SeedCache { cache: cache.to_path_buf(), root: cache.join("seed") }
    }

    /// The snapshot of `key`, made by `make` under the lock when it is missing. `make` gets the path that the snapshot
    /// must have, and makes it whole (a rename of a finished directory). The result holds the lock: shared for a snapshot
    /// that was there, exclusive for one that this call made (the make and the prune after it, ruling 41). The caller keeps
    /// it until its copy ends, so no prune can remove the snapshot in between (fix round 1, item 1).
    ///
    /// # Errors
    ///
    /// The lock or the directory cannot be used, or `make` failed.
    pub(crate) async fn ensure<'a, F>(&self, key: &str, make: F) -> anyhow::Result<Held>
    where
        F: FnOnce(PathBuf) -> MakeFuture<'a>,
    {
        let path = self.root.join(key);
        let exists = || std::fs::symlink_metadata(&path).is_ok_and(|kind| kind.is_dir());
        let shared = self.lock(false).await?;
        if exists() {
            tracing::info!(event = "seed_snapshot_reused", key, "seed_snapshot_reused: {key}");
            return Ok(Held { path, made: false, _lock: shared });
        }
        // A lock cannot go from shared to exclusive with no gap, so another start can make the snapshot in between.
        drop(shared);
        let lock = self.lock(true).await?;
        if exists() {
            tracing::info!(event = "seed_snapshot_reused", key, "seed_snapshot_reused: {key}");
            return Ok(Held { path, made: false, _lock: lock });
        }
        make(path.clone()).await?;
        let (root, current) = (self.root.clone(), key.to_string());
        let pruned =
            ferrobase_log::spawn_blocking(move || prune(&root, KEEP, &current)).await.context("the prune of the seed cache did not end")?;
        // The snapshot is there and good; a prune that fails leaves old ones for the next make.
        let removed = pruned.unwrap_or_else(|error| {
            tracing::warn!(
                event = "seed_snapshot_prune_failed",
                "seed_snapshot_prune_failed: cannot prune {}: {error}",
                self.root.display()
            );
            Vec::new()
        });
        tracing::info!(event = "seed_snapshot_made", key, removed = removed.len(), "seed_snapshot_made: {key}");
        Ok(Held { path, made: true, _lock: lock })
    }

    /// Takes the lock of the cache, exclusive or shared; a wait is logged first (ruling 41). The cache directory gets
    /// its tag here, after `open_lock` made it, so that no scan of a build reads a snapshot (G83).
    async fn lock(&self, exclusive: bool) -> anyhow::Result<FileLock> {
        let file = open_lock(&self.root)?;
        ferrobase_build::walk::tag_cache_dir(&self.cache)
            .with_context(|| format!("cannot tag the cache directory {}", self.cache.display()))?;
        let tried = if exclusive { file.try_lock() } else { file.try_lock_shared() };
        match tried {
            Ok(()) => Ok(FileLock::held(file)),
            Err(std::fs::TryLockError::WouldBlock) => {
                tracing::info!(
                    event = "seed_snapshot_lock_wait",
                    "seed_snapshot_lock_wait: another start holds the lock of the seed cache (it makes a snapshot or copies one); \
                     waiting for it"
                );
                ferrobase_log::spawn_blocking(move || {
                    if exclusive { file.lock() } else { file.lock_shared() }.map(|()| FileLock::held(file))
                })
                .await
                .context("the wait for the lock of the seed cache did not end")?
                .context("cannot take the lock of the seed cache")
            }
            Err(std::fs::TryLockError::Error(error)) => Err(error).context("cannot take the lock of the seed cache"),
        }
    }
}

/// A snapshot of the cache and the lock that protects it; the lock ends when this value drops.
pub(crate) struct Held {
    /// The directory of the snapshot.
    pub path: PathBuf,
    /// True when this call made the snapshot.
    pub made: bool,
    _lock: FileLock,
}

/// Removes the scratch directory `path`; a failure is logged (the next prune removes what is left).
fn remove_scratch(path: &Path) {
    if let Err(error) = std::fs::remove_dir_all(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(event = "seed_snapshot_scratch_left", "seed_snapshot_scratch_left: cannot remove {}: {error}", path.display());
    }
}

/// Opens (and makes) the lock file of the cache `root`.
fn open_lock(root: &Path) -> anyhow::Result<std::fs::File> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(root).with_context(|| format!("cannot make {}", root.display()))?;
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(root.join("lock"))
        .with_context(|| format!("cannot open the lock file in {}", root.display()))
}

/// Removes a directory, a file or a link without following it.
fn remove_entry(path: &Path, kind: &std::fs::FileType) -> std::io::Result<()> {
    if kind.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) }
}

/// The time of the make of the snapshot in `dir`; 0 for a snapshot with no readable `made`, which is the oldest.
fn made_of(dir: &Path) -> i64 {
    std::fs::read_to_string(dir.join("made")).ok().and_then(|text| text.trim().parse().ok()).unwrap_or(0)
}

/// Removes what a make left or no longer needs, under the lock of the make (ruling 15): each `run-*` and `tmp-*`
/// entry, and each snapshot but `current` and the newest ones, so that `keep` snapshots stay in all. Gives the names
/// that it removed.
///
/// # Errors
///
/// A directory cannot be read or removed.
pub(crate) fn prune(root: &Path, keep: usize, current: &str) -> std::io::Result<Vec<String>> {
    let mut removed = Vec::new();
    let mut snapshots: Vec<(i64, String)> = Vec::new();
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let kind = entry.file_type()?;
        if name.starts_with("run-") || name.starts_with("tmp-") {
            remove_entry(&entry.path(), &kind)?;
            removed.push(name);
        } else if kind.is_dir() {
            snapshots.push((made_of(&entry.path()), name));
        }
    }
    snapshots.sort_by(|left, right| right.cmp(left));
    let has_current = snapshots.iter().any(|(_, name)| name == current);
    let mut room = keep.saturating_sub(usize::from(has_current));
    for (_, name) in snapshots {
        if name == current {
            continue;
        }
        if room > 0 {
            room -= 1;
            continue;
        }
        std::fs::remove_dir_all(root.join(&name))?;
        removed.push(name);
    }
    Ok(removed)
}

/// Copies the file `from` to the new file `to` (0600). A link is refused.
fn copy_file(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut source = std::fs::OpenOptions::new().read(true).custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits()).open(from)?;
    let mut target = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(to)?;
    std::io::copy(&mut source, &mut target)?;
    target.sync_all()
}

/// Copies the directory `from` to the new directory `to` (0700, and 0600 for each file). A link or a file of another kind
/// is refused, so a snapshot cannot lead a copy out of itself.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new().mode(0o700).create(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&source, &target)?;
        } else if kind.is_file() {
            copy_file(&source, &target)?;
        } else {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{} is a link or a special file", source.display())));
        }
    }
    Ok(())
}

/// The part of a snapshot that `name` is, and its kind.
fn check_part(snapshot: &Path, name: &str, directory: bool) -> anyhow::Result<()> {
    let found = std::fs::symlink_metadata(snapshot.join(name)).ok();
    let right = found.is_some_and(|kind| if directory { kind.is_dir() } else { kind.is_file() });
    if right { Ok(()) } else { bail!("seed_snapshot_broken: {} has no {name}; remove it and start again", snapshot.display()) }
}

/// Copies the snapshot into the empty data directory `data` (rulings 16, 40, 41): `db/`, `files/` and `secret.key` are
/// replaced, and the database gets a new id. The caller holds the lock of the cache ([`Held`]) while this runs.
///
/// The parts are built in `<data>/restore-*` first, so a failure while it builds leaves the data directory as it was. The
/// moves into place come last, with the database after the files and the master key, so no failure leaves a database that
/// has no key (fix round 1, item 2).
///
/// # Errors
///
/// `seed_snapshot_broken` for a snapshot with no `db`, `files/` or `secret.key`, or with a link in it; the errors of the
/// copy.
pub(crate) fn restore(snapshot: &Path, data: &Path) -> anyhow::Result<()> {
    check_part(snapshot, "db", false)?;
    check_part(snapshot, "files", true)?;
    check_part(snapshot, "secret.key", false)?;
    let staging = data.join(format!("restore-{}", random_hex()?));
    std::fs::DirBuilder::new().mode(0o700).create(&staging).with_context(|| format!("cannot make {}", staging.display()))?;
    let done = build_restore(snapshot, &staging).and_then(|()| place_restore(&staging, data));
    remove_scratch(&staging);
    done
}

/// Builds the copy of the snapshot in the empty directory `staging`.
///
/// The sizes of the rows are not checked: the key of a snapshot holds the hash of the running executable, so this build
/// wrote each row, through a connection with the store limit of one row (`MAX_STORED_VALUE_BYTES`). A person who edits
/// the cache can edit the database of the app too.
fn build_restore(snapshot: &Path, staging: &Path) -> anyhow::Result<()> {
    // The directory is private before the database file is made, so that the WAL files take the mode of the file.
    let db_dir = staging.join("db");
    std::fs::DirBuilder::new().mode(0o700).create(&db_dir).with_context(|| format!("cannot make {}", db_dir.display()))?;
    let target = db_dir.join("data.sqlite");
    let source = open_source(&snapshot.join("db")).with_context(|| format!("cannot read the database of {}", snapshot.display()))?;
    copy_database(&source, &target, &AtomicBool::new(false), &SystemPacer, None)
        .with_context(|| format!("cannot copy the database of {}", snapshot.display()))?;
    drop(source);
    let mut conn = ferrobase_data::connection::open(&target).with_context(|| format!("cannot open {}", target.display()))?;
    ferrobase_data::replace_database_id(&mut conn).map_err(|error| anyhow!("cannot give the copy a new database id: {error}"))?;
    conn.close().map_err(|(_, error)| anyhow!("cannot close {}: {error}", target.display()))?;
    let broken = |error: std::io::Error| anyhow!("seed_snapshot_broken: {}: {error}", snapshot.display());
    copy_tree(&snapshot.join("files"), &staging.join("files")).map_err(broken)?;
    copy_file(&snapshot.join("secret.key"), &staging.join("secret.key")).map_err(broken)
}

/// Replaces `db/`, `files/` and `secret.key` of `data` by the parts in `staging`. The old database goes first and the new
/// one comes last: a failure in between leaves a directory with no database, which counts as empty at the next start.
fn place_restore(staging: &Path, data: &Path) -> anyhow::Result<()> {
    for name in ["db", "files", "secret.key"] {
        let path = data.join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(kind) => remove_entry(&path, &kind.file_type()).with_context(|| format!("cannot remove {}", path.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).with_context(|| format!("cannot read {}", path.display())),
        }
    }
    for name in ["files", "secret.key", "db"] {
        let to = data.join(name);
        std::fs::rename(staging.join(name), &to).with_context(|| format!("cannot move the copy to {}", to.display()))?;
    }
    Ok(())
}

/// What a start found and did.
#[derive(Debug)]
pub(crate) struct Started {
    /// The key of the snapshot that was restored; `None` for a database with data.
    pub key: Option<String>,
    /// True when this start made the snapshot.
    pub made: bool,
    /// The environment of the in-place run that the caller owes; `None` after a restore.
    pub in_place: Option<SeedEnv>,
}

/// The seams of the tests of a start.
#[derive(Default)]
pub(crate) struct Seams {
    /// The maker waits for a line on stdin after it took the lock (`--test-hold-make`).
    #[cfg(feature = "test-support")]
    pub hold_make: bool,
    /// The start waits for a line on stdin after it holds the lock of the restore (`--test-hold-restore`).
    #[cfg(feature = "test-support")]
    pub hold_restore: bool,
}

/// A snapshot would hold secrets that the master key wraps; a key from the environment is not in the data directory, so
/// the next start could not open them (ruling 16).
///
/// # Errors
///
/// `seed_key_from_env` when the environment or the `.env` file gives the master key.
pub(crate) fn refuse_key_from_env(env: &EnvValues) -> anyhow::Result<()> {
    if env.get(SECRET_KEY_ENV).is_some() {
        bail!(
            "seed_key_from_env: {SECRET_KEY_ENV} is set, in the environment or in the .env file; a snapshot holds secrets that \
             this key wraps, and a start with another key could not open them. Remove the variable for a start that seeds"
        );
    }
    Ok(())
}

/// The start path (rulings 16, 17, 21): an empty database gets the snapshot of the environment (`key` is the key of the
/// snapshot); a database with data gives `in_place`, and the caller runs an in-place run on its first backend.
///
/// # Errors
///
/// `seed_key_from_env`, the failure of the make (`seed_failed` …) and of the restore.
pub(crate) async fn seed_at_start(
    inputs: &BackendInputs,
    data: &Path,
    on: &SeedOnStart,
    auth: &AuthInputs,
    server_code: &ServerCodeSettings,
    counts: &Arc<ferrobase_js::EngineCounts>,
    timer: &Arc<dyn HookTimer>,
) -> anyhow::Result<Started> {
    let started = start_seed(inputs, data, on, auth, server_code, counts, timer, &Seams::default()).await?;
    if let Some(key) = &started.key {
        tracing::info!(event = "seed_snapshot_restored", key = %key, made = started.made, "seed_snapshot_restored: {key}");
    }
    Ok(started)
}

/// [`seed_at_start`] with its result and its seams, for the hidden command of the tests. `server_code` is the operator's
/// setting of the server code, `counts` the engine counts of the start and `timer` the timer of its hook limits: the seed
/// pool of the make takes all three.
#[expect(clippy::too_many_arguments, reason = "each argument is one input of the start; a struct would only rename them")]
pub(crate) async fn start_seed(
    inputs: &BackendInputs,
    data: &Path,
    on: &SeedOnStart,
    auth: &AuthInputs,
    server_code: &ServerCodeSettings,
    counts: &Arc<ferrobase_js::EngineCounts>,
    timer: &Arc<dyn HookTimer>,
    seams: &Seams,
) -> anyhow::Result<Started> {
    let owned = data.to_path_buf();
    let empty = ferrobase_log::spawn_blocking(move || is_empty(&owned)).await.context("the check of the data directory did not end")??;
    if !empty {
        return Ok(Started { key: None, made: false, in_place: Some(on.env.clone()) });
    }
    refuse_key_from_env(auth.env())?;
    let binary = on.binary.get().await?;
    let key = snapshot_key(inputs, &on.env, on.start_ms, on.utc_offset_minutes, &binary)?;
    let cache = SeedCache::new(&on.cache);
    // The lock stays until the copy ends: a prune of another start cannot remove the snapshot before.
    let held = cache.ensure(&key, |path| Box::pin(make_snapshot(inputs, on, auth, server_code, counts, timer, path, seams))).await?;
    let (snapshot, made) = (held.path.clone(), held.made);
    #[cfg(feature = "test-support")]
    if seams.hold_restore {
        hold_line("seed_snapshot_restore_held").await?;
    }
    let target = data.to_path_buf();
    ferrobase_log::spawn_blocking(move || restore(&snapshot, &target)).await.context("the restore did not end")??;
    drop(held);
    auth.reload_master()?;
    Ok(Started { key: Some(key), made, in_place: None })
}

/// Waits for a line on stdin (the seams of `--test-hold-make`, `--test-hold-restore` and `--test-hold-seed`), after it logs
/// `event`.
#[cfg(feature = "test-support")]
pub(crate) async fn hold_line(event: &'static str) -> anyhow::Result<()> {
    tracing::info!(event, "{event}");
    ferrobase_log::spawn_blocking(|| std::io::stdin().read_line(&mut String::new()))
        .await
        .context("the hold of the make did not end")?
        .context("cannot read stdin")?;
    Ok(())
}

/// The fresh run and the copy of its result to `path` (ruling 15).
#[expect(clippy::too_many_arguments, reason = "each argument is one input of the make; a struct would only rename them")]
async fn make_snapshot(
    inputs: &BackendInputs,
    on: &SeedOnStart,
    auth: &AuthInputs,
    server_code: &ServerCodeSettings,
    counts: &Arc<ferrobase_js::EngineCounts>,
    timer: &Arc<dyn HookTimer>,
    path: PathBuf,
    seams: &Seams,
) -> anyhow::Result<()> {
    #[cfg(feature = "test-support")]
    if seams.hold_make {
        hold_line("seed_snapshot_lock_held").await?;
    }
    #[cfg(not(feature = "test-support"))]
    let _ = seams;
    let root = path.parent().ok_or_else(|| anyhow!("the snapshot path has no parent"))?.to_path_buf();
    let run = root.join(format!("run-{}", random_hex()?));
    std::fs::DirBuilder::new().mode(0o700).create(&run).with_context(|| format!("cannot make {}", run.display()))?;
    // A snapshot is for dev and tests: the local file store and the captures of mail and push (ruling 15).
    let defaults = Settings::default();
    let fresh = RunKind::Fresh(Box::new(FreshRun {
        dir: &run,
        auth: auth.settings.clone(),
        env_values: auth.env().clone(),
        secret_keys: auth.secret_keys().to_vec(),
        files: defaults.files,
        mail: defaults.mail,
        push: defaults.push,
        timer: timer.clone(),
    }));
    let done = run_seeds(SeedRun {
        inputs,
        kind: fresh,
        env: on.env.clone(),
        start_ms: on.start_ms,
        utc_offset_minutes: on.utc_offset_minutes,
        limit: crate::seed_run::SeedLimit::timer(on.limit),
        server_code: server_code.clone(),
        counts: counts.clone(),
    })
    .await;
    let result = match done {
        Ok(_) => {
            let (from, to) = (run.clone(), path);
            ferrobase_log::spawn_blocking(move || copy_out(&from, &to)).await.context("the copy of the snapshot did not end")?
        }
        Err(error) => Err(error),
    };
    remove_scratch(&run);
    result
}

/// Writes the snapshot `path` from the finished run directory `run`: a temporary directory, then one rename. The
/// database goes through the backup API (journal mode DELETE); the files and the master key are copied.
fn copy_out(run: &Path, path: &Path) -> anyhow::Result<()> {
    let root = path.parent().ok_or_else(|| anyhow!("the snapshot path has no parent"))?;
    let tmp = root.join(format!("tmp-{}", random_hex()?));
    let made = (|| -> anyhow::Result<()> {
        std::fs::DirBuilder::new().mode(0o700).create(&tmp).with_context(|| format!("cannot make {}", tmp.display()))?;
        let source = open_source(&run.join("db").join("data.sqlite")).context("cannot read the database of the seed run")?;
        copy_database(&source, &tmp.join("db"), &AtomicBool::new(false), &SystemPacer, None)
            .context("cannot copy the database of the seed run")?;
        drop(source);
        let files = run.join("files");
        if std::fs::symlink_metadata(&files).is_ok() {
            copy_tree(&files, &tmp.join("files")).context("cannot copy the files of the seed run")?;
        } else {
            std::fs::DirBuilder::new().mode(0o700).create(tmp.join("files")).context("cannot make the files directory")?;
        }
        copy_file(&run.join("secret.key"), &tmp.join("secret.key")).context("cannot copy the master key of the seed run")?;
        let mut stamp = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(tmp.join("made"))?;
        std::io::Write::write_all(&mut stamp, now_ms().to_string().as_bytes())?;
        stamp.sync_all()?;
        std::fs::rename(&tmp, path).with_context(|| format!("cannot move the snapshot to {}", path.display()))
    })();
    if made.is_err() {
        remove_scratch(&tmp);
    }
    made
}

/// 16 lower-case hex characters from the system's random source.
fn random_hex() -> anyhow::Result<String> {
    let mut bytes = [0_u8; 8];
    getrandom::fill(&mut bytes).map_err(|error| anyhow!("cannot make a random name: {error}"))?;
    Ok(data_encoding::HEXLOWER.encode(&bytes))
}

/// What the hidden command `ferrobase-test seed-snapshot` takes (feature `test-support`).
#[cfg(feature = "test-support")]
pub struct SnapshotForTests {
    /// The app directory; the cache is `<app>/.ferrobase/cache`.
    pub app: PathBuf,
    /// The data directory, which the command locks.
    pub data: PathBuf,
    /// `--env`; the default is `test`.
    pub env: Option<String>,
    /// The maker waits for a line on stdin after it took the lock (`--test-hold-make`).
    pub hold_make: bool,
    /// The start waits for a line on stdin after it holds the lock of the restore (`--test-hold-restore`).
    pub hold_restore: bool,
    /// `--test-runtime-memory-mb`: the operator's runtime memory limit of the server code.
    pub runtime_memory_mb: Option<usize>,
}

/// Runs [`start_seed`] as the hidden command does and gives `{"key","made","inPlace"}` as JSON text (feature
/// `test-support`).
///
/// # Errors
///
/// The errors of the settings, of the load of the app and of [`start_seed`].
#[cfg(feature = "test-support")]
pub async fn snapshot_for_tests(args: SnapshotForTests) -> anyhow::Result<String> {
    let SnapshotForTests { app, data, env, hold_make, hold_restore, runtime_memory_mb } = args;
    let _lock = crate::lock_data_dir(&data)?;
    let mut registry = crate::serve_settings::registry()?;
    let start = crate::AuthStart { flags: vec![("http.publicUrl".to_string(), "http://127.0.0.1:1".to_string())], ..Default::default() };
    let layers = crate::serve_settings::layers(&data, Some(&app), None, &start)?;
    let mut settings = Settings::default();
    if let Some(memory) = runtime_memory_mb {
        settings.server_code.runtime_memory_mb = memory;
    }
    let rust = crate::rust_packages_of(&settings)?;
    let (auth_settings, env_values) = crate::load_auth_settings(layers.clone(), &registry)?;
    // Before the master key loads: a key that the environment gives is refused by its presence, and not by its form.
    let seeds_empty = is_empty(&data)?;
    if seeds_empty {
        refuse_key_from_env(&env_values)?;
    }
    // The operator packages of the data directory are in the set (ruling 36 of plan 4c); the npm ones load from the tree of
    // the lock, made again first (this command holds the lock of the directory).
    crate::seed_run::off_the_workers(|| crate::operation::steps::tree_of_the_lock(&data, &app))?;
    let operator = crate::operation::record::operator_rows(&data)?;
    let roles = crate::core_package::ManagerRoles::of(&auth_settings);
    let loaded = App::load_in(&app, &data, &roles, rust.clone(), &operator).await?;
    let package_settings = crate::package_settings::resolve_package_settings(&loaded.packages, &layers, &mut registry)?;
    let secret_keys: Vec<String> = registry.secret_keys().map(String::from).collect();
    settings.server_code.loaded_memory_max_mb = crate::serve_settings::loaded_memory_max_mb_of(&layers, &registry)?;
    let loaded_memory_max = settings.server_code.pool().runtime.loaded_memory_max_bytes;
    let inputs = BackendInputs::load(&app, &roles, rust, package_settings.config, &operator, Some(&data), loaded_memory_max).await?;
    let auth = crate::seed_run::auth_inputs_of(&data, auth_settings, env_values, secret_keys)?;
    let on = on_start_of(env.as_deref(), &app, &layers, &registry, "test")?;
    // The hidden command of the tests is one start of its own.
    let counts = ferrobase_js::EngineCounts::new();
    let timer = crate::hook_timer(&settings);
    let seams = Seams { hold_make, hold_restore };
    let started = start_seed(&inputs, &data, &on, &auth, &settings.server_code, &counts, &timer, &seams).await?;
    Ok(serde_json::json!({ "key": started.key, "made": started.made, "inPlace": started.in_place.is_some() }).to_string())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ferrobase_packages::rust_package::RustPackages;

    use crate::core_package::ManagerRoles;

    /// The operator rows of these tests: they load an app with no data directory, so there are none.
    const NO_DATA: &[ferrobase_data::PackageRow] = &[];

    /// The most loaded size of the check load of these tests: the default.
    const LOADED: usize = crate::server_code_settings::DEFAULT_LOADED_MEMORY_MAX_MB << 20;

    use super::*;

    const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/seed");

    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    /// A copy of the fixture with a link to the example's `node_modules`.
    fn app() -> tempfile::TempDir {
        let app = ferrobase_testlog::private_tempdir();
        copy_dir(Path::new(FIXTURE), app.path());
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
        std::os::unix::fs::symlink(modules, app.path().join("node_modules")).unwrap();
        app
    }

    /// The key of the app in `dir` for the environment `env`, the start `start` and the executable text `binary`.
    async fn key_of(dir: &Path, env: &str, start: i64, binary: &str) -> String {
        key_at(dir, env, start, 0, binary).await
    }

    /// As [`key_of`], with the offset `offset` of `seed.utcOffsetMinutes`.
    async fn key_at(dir: &Path, env: &str, start: i64, offset: i16, binary: &str) -> String {
        let inputs =
            BackendInputs::load(dir, &ManagerRoles::NONE, RustPackages::default(), Arc::default(), NO_DATA, None, LOADED).await.unwrap();
        snapshot_key(&inputs, &SeedEnv::parse(env).unwrap(), start, offset, binary).unwrap()
    }

    /// Replaces `from` by `to` in the file `path` of the copy; the file must hold `from`.
    fn edit(app: &Path, path: &str, from: &str, to: &str) {
        let file = app.join(path);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains(from), "{path} holds {from}");
        std::fs::write(file, text.replace(from, to)).unwrap();
    }

    /// A child that holds a copy of the descriptor does not keep the lock of the seed cache after the drop. A child that
    /// another thread spawns holds such a copy until its exec; here the copy stays until the kill.
    #[tokio::test]
    async fn a_child_with_a_copy_does_not_keep_the_seed_lock() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = ferrobase_testlog::private_tempdir();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let cache = SeedCache::new(dir.path());
        let lock = cache.lock(true).await.unwrap();
        let child = ferrobase_testlog::ChildWithCopy::start(&lock);
        drop(lock);
        let again = open_lock(&cache.root).unwrap().try_lock().map_err(|error| error.to_string());
        drop(child);
        assert_eq!(again, Ok(()), "the copy of the descriptor in the child kept the lock of the seed cache after the drop");
    }

    /// G83 (c): the seed cache directory gets a cache directory tag when it is made, so that no scan of a build reads it.
    #[tokio::test]
    async fn the_seed_cache_is_tagged_when_it_is_made() {
        let dir = ferrobase_testlog::private_tempdir();
        let cache_dir = dir.path().join(".ferrobase/cache");
        let cache = SeedCache::new(&cache_dir);
        drop(cache.lock(false).await.unwrap());
        let tag = std::fs::read_to_string(cache_dir.join("CACHEDIR.TAG")).unwrap_or_default();
        assert!(tag.starts_with("Signature: 8a477f597d28d172789f06886806bc55"), "the seed cache has no tag: {tag:?}");
    }

    /// N2: each input of the key changes it; a file that no seed reads does not.
    #[tokio::test]
    async fn the_key_follows_its_inputs() {
        let base_app = app();
        let base = key_of(base_app.path(), "test", 1000, "binary-a").await;
        assert_eq!(base.len(), 64);
        let again = app();
        assert_eq!(key_of(again.path(), "test", 1000, "binary-a").await, base, "the key holds no path of the app");

        let mut keys = vec![base.clone()];
        let changes: [(&str, &str, &str); 5] = [
            ("packages/demo/seed.ts", "'first'", "'first one'"),
            ("packages/demo/migrations/0001_init.sql", "ix_demo_logs:_seq", "ix_demo_logs_by_seq"),
            ("packages/extra/manifest.ts", "version: '1.0.0'", "version: '1.0.1'"),
            ("packages/demo/schema.ts", "title: text({ required: true })", "title: text()"),
            ("packages/demo/seed-assets/seed-titles.txt", "second", "secone"),
        ];
        for (path, from, to) in changes {
            let changed = app();
            edit(changed.path(), path, from, to);
            keys.push(key_of(changed.path(), "test", 1000, "binary-a").await);
        }
        keys.push(key_of(base_app.path(), "demo", 1000, "binary-a").await);
        keys.push(key_of(base_app.path(), "test", 1001, "binary-a").await);
        keys.push(key_of(base_app.path(), "test", 1000, "binary-b").await);
        let mut distinct = keys.clone();
        distinct.sort();
        distinct.dedup();
        assert_eq!(distinct.len(), keys.len(), "each change gives a new key: {keys:?}");

        std::fs::write(base_app.path().join("packages/demo/README.md"), "A text that no seed reads.\n").unwrap();
        assert_eq!(key_of(base_app.path(), "test", 1000, "binary-a").await, base, "a file that no seed reads is not in the key");
    }

    /// The seed of the ready line always has a key (`@ferrobase/client/testing` refuses a seed with none): a start that
    /// restored a snapshot gives it; a start that ran in place is refused.
    #[test]
    fn the_seed_of_the_ready_line_always_has_a_key() {
        let on = SeedOnStart {
            env: SeedEnv::parse("test").unwrap(),
            cache: PathBuf::from("/nowhere"),
            start_ms: 1_773_576_000_000,
            real_time: false,
            utc_offset_minutes: -300,
            limit: Duration::from_secs(1),
            binary: BinaryId::default(),
        };
        let restored = Started { key: Some("k".repeat(64)), made: true, in_place: None };
        let ready = SeedReady::of_start(&on, restored).unwrap();
        let want = serde_json::json!({
            "day": "2026-03-15",
            "startMs": 1_773_576_000_000_i64,
            "utcOffsetMinutes": -300,
            "env": "test",
            "key": "k".repeat(64),
        });
        assert_eq!(ready.to_json(), want);
        let in_place = Started { key: None, made: false, in_place: Some(on.env.clone()) };
        let error = SeedReady::of_start(&on, in_place).map(|ready| ready.to_json()).map_err(|error| error.to_string());
        assert!(error.as_ref().is_err_and(|text| text.contains("ran in place")), "{error:?}");
    }

    /// N2b: the day of `seed.clock` is in the key: two days give two keys, one day the same key at each start.
    #[tokio::test]
    async fn the_key_follows_the_day() {
        let app = app();
        let registry = crate::serve_settings::registry().unwrap();
        let start_of = |day: &str| {
            let env = ferrobase_config::EnvValues::new(
                std::collections::BTreeMap::from([("FERROBASE_SEED_CLOCK".to_string(), day.to_string())]),
                std::collections::BTreeMap::new(),
            );
            let layers = Layers { env, ..Layers::default() };
            on_start_of(None, app.path(), &layers, &registry, "test").unwrap().start_ms
        };
        let first = key_of(app.path(), "test", start_of("2026-03-15"), "binary-a").await;
        let again = key_of(app.path(), "test", start_of("2026-03-15"), "binary-a").await;
        let second = key_of(app.path(), "test", start_of("2026-03-16"), "binary-a").await;
        assert_eq!(first, again, "one day gives one key");
        assert_ne!(first, second, "two days give two keys");
    }

    /// `seed.utcOffsetMinutes` is in the key: offsets 0 and 60 give two keys, one offset the same key at each start.
    #[tokio::test]
    async fn the_key_follows_the_utc_offset() {
        let app = app();
        let registry = crate::serve_settings::registry().unwrap();
        let on_of = |offset: &str| {
            let env = ferrobase_config::EnvValues::new(
                std::collections::BTreeMap::from([("FERROBASE_SEED_UTC_OFFSET_MINUTES".to_string(), offset.to_string())]),
                std::collections::BTreeMap::new(),
            );
            let layers = Layers { env, ..Layers::default() };
            on_start_of(None, app.path(), &layers, &registry, "test").unwrap()
        };
        let mut keys = Vec::new();
        for offset in ["0", "60", "60"] {
            let on = on_of(offset);
            keys.push(key_at(app.path(), "test", on.start_ms, on.utc_offset_minutes, "binary-a").await);
        }
        assert_eq!(keys[1], keys[2], "one offset gives one key");
        assert_ne!(keys[0], keys[1], "offsets 0 and 60 give two keys");
    }

    const TABLES: &str = "CREATE TABLE _meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);
        INSERT INTO _meta (key, value) VALUES ('seq', 0);
        CREATE TABLE users (id TEXT PRIMARY KEY);
        CREATE TABLE _secrets (id TEXT PRIMARY KEY);
        CREATE TABLE _kv (id TEXT PRIMARY KEY);
        CREATE TABLE _oauth_providers (id TEXT PRIMARY KEY);
        CREATE TABLE _tls_certs (id TEXT PRIMARY KEY);
        CREATE TABLE _acme_accounts (id TEXT PRIMARY KEY);
        CREATE TABLE _totp (id TEXT PRIMARY KEY);";

    /// A data directory whose database has the tables of `TABLES` and then runs `more`.
    fn data_with(more: &str) -> tempfile::TempDir {
        let data = ferrobase_testlog::private_tempdir();
        std::fs::create_dir(data.path().join("db")).unwrap();
        let conn = ferrobase_data::connection::open(data.path().join("db/data.sqlite")).unwrap();
        conn.execute_batch(TABLES).unwrap();
        conn.execute_batch(more).unwrap();
        data
    }

    /// N9: the cases of an empty database; each twin differs by one row.
    #[test]
    fn is_empty_cases() {
        let none = ferrobase_testlog::private_tempdir();
        assert!(is_empty(none.path()).unwrap(), "no file");

        let zero = ferrobase_testlog::private_tempdir();
        std::fs::create_dir(zero.path().join("db")).unwrap();
        std::fs::write(zero.path().join("db/data.sqlite"), b"").unwrap();
        assert!(is_empty(zero.path()).unwrap(), "a file of 0 bytes");

        assert!(is_empty(data_with("").path()).unwrap(), "tables with no row");
        assert!(!is_empty(data_with("INSERT INTO users (id) VALUES ('u')").path()).unwrap(), "a user");
        assert!(!is_empty(data_with("INSERT INTO _secrets (id) VALUES ('s')").path()).unwrap(), "a secret");
        assert!(!is_empty(data_with("INSERT INTO _kv (id) VALUES ('k')").path()).unwrap(), "a key-value row");
        assert!(!is_empty(data_with("UPDATE _meta SET value = 1 WHERE key = 'seq'").path()).unwrap(), "a write");
        // Fix round 1, item 5: a restore deletes the keyed rows, so a database with one of them is not empty.
        let keyed = [
            ("_oauth_providers", "INSERT INTO _oauth_providers (id) VALUES ('x')"),
            ("_tls_certs", "INSERT INTO _tls_certs (id) VALUES ('x')"),
            ("_acme_accounts", "INSERT INTO _acme_accounts (id) VALUES ('x')"),
            ("_totp", "INSERT INTO _totp (id) VALUES ('x')"),
        ];
        for (table, insert) in keyed {
            assert!(!is_empty(data_with(insert).path()).unwrap(), "a row of {table}");
        }
    }

    /// Fix round 1, item 3: a data directory that sits behind a link is read; a link in place of the database file is refused.
    #[test]
    fn is_empty_reads_through_a_linked_directory_and_refuses_a_linked_file() {
        let real = data_with("INSERT INTO users (id) VALUES ('u')");
        let outer = ferrobase_testlog::private_tempdir();
        let linked = outer.path().join("data");
        std::os::unix::fs::symlink(real.path(), &linked).unwrap();
        assert!(!is_empty(&linked).unwrap(), "the data directory is a link");

        let target = data_with("");
        let holder = ferrobase_testlog::private_tempdir();
        std::fs::create_dir(holder.path().join("db")).unwrap();
        std::os::unix::fs::symlink(target.path().join("db/data.sqlite"), holder.path().join("db/data.sqlite")).unwrap();
        assert!(is_empty(holder.path()).is_err(), "the database file is a link");
    }

    /// Fix round 1, item 4: the key walk follows no link. A link out of `seed-assets` is refused as the run refuses it; a link
    /// to a directory in a cycle neither hangs nor fails the key.
    #[tokio::test]
    async fn the_key_walk_follows_no_link() {
        let cycle = app();
        let assets = cycle.path().join("packages/demo/seed-assets");
        std::os::unix::fs::symlink(&assets, assets.join("again")).unwrap();
        let inputs = BackendInputs::load(cycle.path(), &ManagerRoles::NONE, RustPackages::default(), Arc::default(), NO_DATA, None, LOADED)
            .await
            .unwrap();
        assert!(snapshot_key(&inputs, &SeedEnv::parse("test").unwrap(), 1, 0, "b").is_ok(), "a cycle is no error");

        let out = app();
        let outside = ferrobase_testlog::private_tempdir();
        std::fs::write(outside.path().join("secret.txt"), b"x").unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret.txt"), out.path().join("packages/demo/seed-assets/leak.txt")).unwrap();
        let inputs = BackendInputs::load(out.path(), &ManagerRoles::NONE, RustPackages::default(), Arc::default(), NO_DATA, None, LOADED)
            .await
            .unwrap();
        let error = snapshot_key(&inputs, &SeedEnv::parse("test").unwrap(), 1, 0, "b").unwrap_err();
        assert!(error.to_string().contains("leak.txt"), "{error:#}");
    }

    /// N3: a prune keeps the current snapshot and the newest ones up to `keep`, and removes each scratch directory.
    #[test]
    fn prune_keeps_five() {
        let root = ferrobase_testlog::private_tempdir();
        for number in 1..=7 {
            let dir = root.path().join(format!("k{number}"));
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("made"), number.to_string()).unwrap();
        }
        for scratch in ["run-x", "tmp-y"] {
            std::fs::create_dir(root.path().join(scratch)).unwrap();
            std::fs::write(root.path().join(scratch).join("partial"), b"x").unwrap();
        }
        std::fs::write(root.path().join("lock"), b"").unwrap();
        let mut removed = prune(root.path(), 5, "k2").unwrap();
        removed.sort();
        assert_eq!(removed, ["k1", "k3", "run-x", "tmp-y"]);
        let mut left: Vec<String> =
            std::fs::read_dir(root.path()).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["k2", "k4", "k5", "k6", "k7", "lock"]);
    }

    /// A Rust package with no seed: `fbtest` with the parts that a seed does not need taken out and `has_seed` false.
    const PLAIN: ferrobase_packages::rust::PackageDecl = ferrobase_packages::rust::PackageDecl {
        name: "plain",
        schema: None,
        migrations: &[],
        private_tables: &[],
        registries: &[],
        config: &[],
        secrets: &[],
        required: &[],
        listeners: &[],
        top_level_paths: &[],
        exact_paths: &[],
        has_seed: false,
        wrapped_tables: &[],
        audit: &[],
        ..ferrobase_pkg_fbtest::DECL
    };

    /// `plain` at another version.
    const PLAIN_NEXT: ferrobase_packages::rust::PackageDecl = ferrobase_packages::rust::PackageDecl { version: "99.0.0", ..PLAIN };

    /// A test Rust package with the decl that it holds.
    struct Plain(&'static ferrobase_packages::rust::PackageDecl);

    impl ferrobase_packages::rust_package::RustPackage for Plain {
        fn decl(&self) -> &'static ferrobase_packages::rust::PackageDecl {
            self.0
        }

        fn router(&self, _cx: &Arc<ferrobase_packages::rust_package::PackageContext>) -> axum::Router {
            axum::Router::new()
        }

        fn start(
            &self,
            _cx: Arc<ferrobase_packages::rust_package::PackageContext>,
        ) -> ferrobase_packages::rust_package::PackageFuture<
            'static,
            Result<ferrobase_packages::rust_package::PackageHandle, ferrobase_packages::rust_package::PackageError>,
        > {
            Box::pin(async { Ok(ferrobase_packages::rust_package::PackageHandle::none()) })
        }
    }

    /// The inputs of the app in `dir` with the Rust packages `rust` installed by name.
    async fn inputs_with(dir: &Path, rust: Vec<Arc<dyn ferrobase_packages::rust_package::RustPackage>>) -> BackendInputs {
        let names: Vec<&str> = rust.iter().map(|package| package.decl().name).collect();
        std::fs::write(dir.join("package.json"), serde_json::json!({"ferrobase": {"packages": names}}).to_string()).unwrap();
        let rust = RustPackages::new(rust).unwrap();
        BackendInputs::load(dir, &ManagerRoles::NONE, rust, Arc::default(), NO_DATA, None, LOADED).await.unwrap()
    }

    /// U3: the key covers a Rust package and its version, and an installed Rust package whose decl says `has_seed` is a seed.
    /// The twin is a Rust package that says `false`.
    #[tokio::test]
    async fn the_key_covers_the_rust_version() {
        let without = app();
        let base = inputs_with(without.path(), vec![]).await;
        let with = app();
        let fbtest = inputs_with(with.path(), vec![Arc::new(ferrobase_pkg_fbtest::Fbtest::default())]).await;
        let env = SeedEnv::parse("test").unwrap();
        let key = |inputs: &BackendInputs| snapshot_key(inputs, &env, 1000, 0, "binary-a").unwrap();
        assert_ne!(key(&base), key(&fbtest), "the Rust package is in the key");
        let again = app();
        let same = inputs_with(again.path(), vec![Arc::new(ferrobase_pkg_fbtest::Fbtest::default())]).await;
        assert_eq!(key(&fbtest), key(&same), "and it is stable");

        // The version: the same package at two versions gives two keys.
        let (first, second) = (app(), app());
        let old = inputs_with(first.path(), vec![Arc::new(Plain(&PLAIN))]).await;
        let new = inputs_with(second.path(), vec![Arc::new(Plain(&PLAIN_NEXT))]).await;
        assert_ne!(key(&old), key(&new), "the version of the Rust package is in the key");

        // No JS seed here, so only the Rust decl can make a seed.
        let empty = ferrobase_testlog::private_tempdir();
        let plain = inputs_with(empty.path(), vec![Arc::new(Plain(&PLAIN))]).await;
        assert!(!has_seed(&plain.app), "a Rust package with has_seed false has no seed");
        let seeded = ferrobase_testlog::private_tempdir();
        let rust = inputs_with(seeded.path(), vec![Arc::new(ferrobase_pkg_fbtest::Fbtest::default())]).await;
        assert!(has_seed(&rust.app), "a Rust package with has_seed true has a seed");
    }

    /// A restore refuses a snapshot that lacks a part or holds a link, and changes nothing of the data directory then. The
    /// twin is N1, which restores a whole snapshot.
    #[test]
    fn a_broken_snapshot_is_refused() {
        let cache = ferrobase_testlog::private_tempdir();
        let data = ferrobase_testlog::private_tempdir();
        std::fs::create_dir(data.path().join("files")).unwrap();
        std::fs::write(data.path().join("files/keep"), b"kept").unwrap();
        let snapshot = cache.path().join("k");
        std::fs::create_dir(&snapshot).unwrap();
        std::fs::create_dir(snapshot.join("files")).unwrap();
        std::fs::write(snapshot.join("secret.key"), b"key").unwrap();
        let error = restore(&snapshot, data.path()).unwrap_err();
        assert!(error.to_string().contains("seed_snapshot_broken") && error.to_string().contains("db"), "{error}");
        assert!(data.path().join("files/keep").exists(), "the data directory is as it was");

        std::fs::remove_dir(snapshot.join("files")).unwrap();
        std::os::unix::fs::symlink(data.path(), snapshot.join("files")).unwrap();
        std::fs::write(snapshot.join("db"), b"").unwrap();
        let error = restore(&snapshot, data.path()).unwrap_err();
        assert!(error.to_string().contains("seed_snapshot_broken") && error.to_string().contains("files"), "{error}");
        assert!(data.path().join("files/keep").exists(), "a link is not followed");
    }
}
