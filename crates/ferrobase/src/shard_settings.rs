//! The settings of a shard and of the orgs that it serves (plan 9-1, Task 3; rulings 3, 7, 8, 11 and 12).
//!
//! A shard is one process that serves many orgs. Each key of the registry has a level ([`Level`]): a key of the shard
//! (its port, its TLS, its listeners, its disk, its Sentry, the sizes of server code) is set only by the supervisor; a
//! key of the org may also be set in the files of the org. The settings of an org ([`OrgLayers`]) come, in order, from
//! the `set` of the supervisor, the env file of the supervisor, the `.env` of the data directory, its `ferrobase.toml`
//! and the `package.json` of the app. They never come from the environment of the process: a `FERROBASE_` value of the
//! process is of the shard, not of an org.
//!
//! An operator secret that a standalone server reads from the process environment (the master key
//! `FERROBASE_SECRET_KEY`, the Sentry DSN `log.sentry.dsn`, the mail and push keys, the S3 keys) is read from the env
//! file of the supervisor in an org of a shard. The `.env` of the data directory can give each secret of the org too.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, anyhow, bail};
use ferrobase_config::{ConfigFile, EnvSource, EnvValues, KeySpec, Layers, Level, Place, Registry};

use crate::{
    ServerCodeFlags, ServerCodeSettings, Settings, backup_settings::BackupSettings, file_settings::FileSettings, log_settings::LogSettings,
    mail_settings::MailSettings, push_settings::PushSettings, serve_settings, tls_settings::TlsSettings,
};

/// A key of the shard.
const fn shard_key(key: &'static str) -> KeySpec {
    KeySpec { key, place: Place::Deployment, repeat: false, level: Level::Shard }
}

/// The keys `shard.*`, each a key of the shard: the ceilings of the shard (ruling 12) and the sizes of each org (ruling
/// 11).
pub const KEYS: &[KeySpec] = &[
    shard_key("shard.maxOrgs"),
    shard_key("shard.maxKeptRuntimes"),
    shard_key("shard.memoryMb"),
    shard_key("shard.org.writeRuntimes"),
    shard_key("shard.org.sharedThreads"),
    shard_key("shard.org.runtimeMemoryMb"),
    shard_key("shard.org.sharedCallMemoryMb"),
    shard_key("shard.org.sharedThreadMemoryMb"),
    shard_key("shard.org.readers"),
];

/// The default of `shard.maxOrgs`. Task 11 of plan 9-1 sets it from a measurement.
pub const DEFAULT_MAX_ORGS: usize = 50;

/// The default of `shard.maxKeptRuntimes`: the sum of the kept runtimes of all orgs (ruling 12).
pub const DEFAULT_MAX_KEPT_RUNTIMES: usize = 32;

/// The default of `shard.memoryMb`: the memory of the server code of all orgs, in MiB, that the check at an open counts.
pub const DEFAULT_MEMORY_MB: u64 = 8192;

/// The most orgs that `shard.maxOrgs` takes.
const MAX_ORGS: u64 = 100_000;

/// The sizes of the server code and of the database readers of each org of a shard (ruling 11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrgSizes {
    /// `shard.org.writeRuntimes`: `serverCode.writeRuntimes` of each org, 1.
    pub write_runtimes: usize,
    /// `shard.org.sharedThreads`: `serverCode.sharedThreads` of each org, 1.
    pub shared_threads: usize,
    /// `shard.org.runtimeMemoryMb`: `serverCode.runtimeMemoryMb` of each org, 64.
    pub runtime_memory_mb: usize,
    /// `shard.org.sharedCallMemoryMb`: `serverCode.sharedCallMemoryMb` of each org, 16.
    pub shared_call_memory_mb: usize,
    /// `shard.org.sharedThreadMemoryMb`: `serverCode.sharedThreadMemoryMb` of each org, 64 (4 places).
    pub shared_thread_memory_mb: usize,
    /// `shard.org.readers`: the database readers of each org at the open, and the most idle ones, 2.
    pub readers: usize,
}

impl Default for OrgSizes {
    /// The sizes of ruling 11.
    fn default() -> Self {
        OrgSizes {
            write_runtimes: 1,
            shared_threads: 1,
            runtime_memory_mb: 64,
            shared_call_memory_mb: 16,
            shared_thread_memory_mb: 64,
            readers: 2,
        }
    }
}

impl OrgSizes {
    /// The sizes as the keys of an org: the entries that the shard puts in the `set` of each org
    /// ([`OrgLayers::with_sizes`]).
    #[must_use]
    pub fn set_entries(&self) -> BTreeMap<String, String> {
        [
            ("serverCode.writeRuntimes", self.write_runtimes),
            ("serverCode.sharedThreads", self.shared_threads),
            ("serverCode.runtimeMemoryMb", self.runtime_memory_mb),
            ("serverCode.sharedCallMemoryMb", self.shared_call_memory_mb),
            ("serverCode.sharedThreadMemoryMb", self.shared_thread_memory_mb),
            (serve_settings::READERS_KEY, self.readers),
            (serve_settings::MAX_IDLE_READERS_KEY, self.readers),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
    }
}

/// The settings of a shard: its ceilings (ruling 12) and the sizes of each org (ruling 11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShardSettings {
    /// `shard.maxOrgs`: the most orgs that are open at one time; one more open is `shard_full`.
    pub max_orgs: usize,
    /// `shard.maxKeptRuntimes`: the most kept runtimes of all orgs; past it the shard closes each org and exits 70.
    pub max_kept_runtimes: usize,
    /// `shard.memoryMb`: the memory limits of the server code of all orgs, in MiB; an open past it is `shard_full`.
    pub memory_mb: u64,
    /// `shard.org.*`: the sizes of each org.
    pub org: OrgSizes,
}

impl Default for ShardSettings {
    fn default() -> Self {
        ShardSettings {
            max_orgs: DEFAULT_MAX_ORGS,
            max_kept_runtimes: DEFAULT_MAX_KEPT_RUNTIMES,
            memory_mb: DEFAULT_MEMORY_MB,
            org: OrgSizes::default(),
        }
    }
}

impl ShardSettings {
    /// The settings from the layers of the shard: a key that no layer gives has its default.
    ///
    /// # Errors
    /// A value that is not a whole number in the range of its key, or a shared thread memory below the memory of a
    /// call; the message names the key and its source.
    pub fn resolve(layers: &Layers, registry: &Registry) -> anyhow::Result<ShardSettings> {
        let defaults = ShardSettings::default();
        let number = |key: &str, max: u64, default: u64| -> anyhow::Result<u64> {
            Ok(serve_settings::whole(layers, registry, key, 1, max)?.map_or(default, |(value, _)| value))
        };
        let size = |key: &str, max: usize, default: usize| -> anyhow::Result<usize> {
            let value = number(key, u64::try_from(max).unwrap_or(u64::MAX), u64::try_from(default).unwrap_or(u64::MAX))?;
            usize::try_from(value).with_context(|| format!("the setting {key} does not fit this machine"))
        };
        let org = OrgSizes {
            write_runtimes: size("shard.org.writeRuntimes", crate::server_code_settings::MAX_WRITE_RUNTIMES, defaults.org.write_runtimes)?,
            shared_threads: size("shard.org.sharedThreads", crate::server_code_settings::MAX_SHARED_THREADS, defaults.org.shared_threads)?,
            runtime_memory_mb: size("shard.org.runtimeMemoryMb", usize::MAX, defaults.org.runtime_memory_mb)?,
            shared_call_memory_mb: size("shard.org.sharedCallMemoryMb", usize::MAX, defaults.org.shared_call_memory_mb)?,
            shared_thread_memory_mb: size("shard.org.sharedThreadMemoryMb", usize::MAX, defaults.org.shared_thread_memory_mb)?,
            readers: size("shard.org.readers", usize::try_from(serve_settings::MAX_READERS).unwrap_or(usize::MAX), defaults.org.readers)?,
        };
        if org.shared_thread_memory_mb < org.shared_call_memory_mb {
            bail!(
                "the setting shard.org.sharedThreadMemoryMb ({}) is below shard.org.sharedCallMemoryMb ({}): a shared thread of an org would have no place for a call",
                org.shared_thread_memory_mb,
                org.shared_call_memory_mb
            );
        }
        Ok(ShardSettings {
            max_orgs: size("shard.maxOrgs", usize::try_from(MAX_ORGS).unwrap_or(usize::MAX), defaults.max_orgs)?,
            max_kept_runtimes: size("shard.maxKeptRuntimes", usize::MAX, defaults.max_kept_runtimes)?,
            memory_mb: number("shard.memoryMb", u64::MAX, defaults.memory_mb)?,
            org,
        })
    }
}

/// The settings that the supervisor gives to one org of a shard (ruling 7), in the place of the flags and of the
/// environment of the process.
#[derive(Clone, PartialEq, Eq)]
pub struct OrgLayers {
    /// The settings of the supervisor, by key: above each other layer. They may hold keys of the shard (the shard puts
    /// the sizes of [`OrgSizes`] here), and no secret.
    pub set: BTreeMap<String, String>,
    /// The env file of the supervisor (a file of mode 0600 with `NAME=value` lines): the secrets of the org, such as
    /// the master key and the Sentry DSN. It is read in the place of the environment of the process.
    pub env_file: PathBuf,
}

/// The keys and the path only: `set` can hold a value that must not be in a log.
impl std::fmt::Debug for OrgLayers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrgLayers").field("set", &self.set.keys().collect::<Vec<_>>()).field("env_file", &self.env_file).finish()
    }
}

impl OrgLayers {
    /// The layers of the supervisor: `set` and the env file at `env_file`.
    #[must_use]
    pub fn new(set: BTreeMap<String, String>, env_file: PathBuf) -> OrgLayers {
        OrgLayers { set, env_file }
    }

    /// The same layers, with the keys of `sizes` in `set` (in the place of a value that `set` had for them).
    #[must_use]
    pub fn with_sizes(mut self, sizes: &OrgSizes) -> OrgLayers {
        self.set.extend(sizes.set_entries());
        self
    }

    /// The layers of the org on `data` with the app `app`: `set`, the env file of the supervisor, `<data>/.env`,
    /// `<data>/ferrobase.toml` and the `package.json` of `app`. The environment of the process is not read.
    ///
    /// # Errors
    /// An env file that the checks of a `.env` file refuse (its mode, its owner, its lines), a configuration file that
    /// its checks refuse, or a `package.json` that cannot be read or is not JSON.
    pub(crate) fn layers(&self, data: &Path, app: &Path, prebuilt: Option<&Path>) -> anyhow::Result<Layers> {
        let read = |path: &Path| ferrobase_auth::envfile::read_with(path, Some(app), prebuilt).map_err(|error| anyhow!(error.message));
        let supervisor = read(&self.env_file)?;
        let data_env = data.join(".env");
        let file = if std::fs::symlink_metadata(&data_env).is_ok() { read(&data_env)? } else { BTreeMap::new() };
        Ok(Layers {
            set_flags: self.set.iter().map(|(key, value)| (key.clone(), value.clone())).collect(),
            set_by_supervisor: true,
            env: EnvValues::supervised(supervisor, file),
            file: ConfigFile::find(data, None).map_err(anyhow::Error::new)?,
            package_json: serve_settings::package_json(app)?,
            ..Layers::default()
        })
    }
}

/// What a supervised open starts with: its settings, and the keys that an admin write must not change.
pub(crate) struct OrgStart {
    /// The settings of the org, from its layers.
    pub(crate) settings: Settings,
    /// Each key of the shard, each key of `set` and each secret key that the env file of the supervisor gives.
    pub(crate) held: BTreeSet<String>,
}

/// The settings of an org of a shard: the layers of `org` on `data`, checked, then each section of keys resolved from
/// them. The parts of `base` that are not keys stay (the delivery of the log, the native bundles, the times of the sync
/// server that have no key, the seams of the tests); its sections of keys are replaced.
///
/// # Errors
/// `shard_level_key` for a key of the shard in a file of the org (the `.env`, `ferrobase.toml`, `package.json`), a
/// refusal of the checks of the layers, or a value that does not fit its key.
pub(crate) fn org_start(org: &OrgLayers, data: &Path, app: &Path, prebuilt: Option<&Path>, base: Settings) -> anyhow::Result<OrgStart> {
    let registry = base.registry_or_default()?;
    let layers = org.layers(data, app, prebuilt)?;
    layers.check_org_files(&registry).map_err(|error| anyhow!(error.message))?;
    serve_settings::check(&layers, &registry)?;
    let given = serve_settings::ServeGiven { prebuilt: prebuilt.is_some(), ..serve_settings::ServeGiven::default() };
    let values = serve_settings::resolve(&given, &layers, &registry)?;
    let mut flags = ServerCodeFlags::default();
    let filled = flags.fill_from(&layers, &registry)?;
    let server_code: ServerCodeSettings = flags.settings_with_sources(&filled)?;
    let held = held_keys(org, &layers, &registry);
    let sync = crate::SyncSettings {
        max_connections: values.max_connections,
        max_connections_per_user: values.max_connections_per_user,
        max_closing_sockets: values.max_closing_sockets,
        max_calls_in_flight: values.max_calls_in_flight,
        allowed_origins: values.allowed_origins,
        ..base.sync.clone()
    };
    let settings = Settings {
        retention: values.retention,
        sync,
        storage: values.storage,
        server_code,
        files: FileSettings::resolve(&layers, &registry)?,
        mail: MailSettings::resolve(&layers, &registry)?,
        push: PushSettings::resolve(&layers, &registry)?,
        log: LogSettings::resolve(&layers, &registry)?,
        backup: BackupSettings::resolve(&layers, &registry, data)?,
        tls: TlsSettings::resolve(&layers, &registry)?,
        auth: crate::AuthStart::default(),
        registry: Some(registry),
        layers: Some(layers),
        ..base
    };
    Ok(OrgStart { settings, held })
}

/// The keys that an admin write of an org of a shard must not change (ruling 3): each key of the shard, each key of
/// `set`, and each secret key whose env name the env file of the supervisor gives.
fn held_keys(org: &OrgLayers, layers: &Layers, registry: &Registry) -> BTreeSet<String> {
    let shard = registry.keys().filter(|spec| spec.level == Level::Shard).map(|spec| spec.key.to_string());
    let supervisor_env = layers
        .env
        .names()
        .filter(|(_, from)| *from == EnvSource::Supervisor)
        .filter_map(|(name, _)| registry.by_env_name(name).map(|spec| spec.key.to_string()));
    shard.chain(org.set.keys().cloned()).chain(supervisor_env).collect()
}
