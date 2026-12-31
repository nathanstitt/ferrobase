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
    ServerCodeFlags, ServerCodeSettings, Settings, StartRefusal, backup_settings::BackupSettings, file_settings::FileSettings,
    log_settings::LogSettings, mail_settings::MailSettings, push_settings::PushSettings, serve_settings, tls_settings::TlsSettings,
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
    shard_key("shard.org.loadedMemoryMaxMb"),
    shard_key("shard.org.readers"),
];

/// The default of `shard.org.loadedMemoryMaxMb`: the largest size whose call place (60 + 16 + 4 MiB) fits the default
/// shared thread of an org, 80 MiB, with calls of 16 MiB (G148). The default of a server with one app is larger
/// (`DEFAULT_LOADED_MEMORY_MAX_MB`).
pub const DEFAULT_ORG_LOADED_MEMORY_MAX_MB: usize = 60;

/// The default of `shard.maxOrgs`, from the measurement of Task 11 of plan 9-1 (`tests/shard_measure.rs`, macOS, a
/// release build): an org of the example app adds about 10.6 MiB of resident memory and 10 threads to a shard, so the
/// resident size reaches 75% of the default `shard.memoryMb` (6144 MiB) at about 556 orgs, rounded down to a multiple
/// of 10. With the default sizes of an org (360 MiB of loaded sizes, limits and growth caps; its shared thread keeps one
/// runtime), the memory check of `shard.memoryMb` stops the opens first, at 22 orgs: this cap binds only when an operator sets a higher
/// `shard.memoryMb` or smaller sizes.
pub const DEFAULT_MAX_ORGS: usize = 550;

/// The default of `shard.maxKeptRuntimes`: the sum of the kept runtimes of all orgs (ruling 12).
pub const DEFAULT_MAX_KEPT_RUNTIMES: usize = 32;

/// The default of `shard.memoryMb`: the memory of the server code of all orgs, in MiB, that the check at an open counts.
pub const DEFAULT_MEMORY_MB: u64 = 8192;

/// The most orgs that `shard.maxOrgs` takes: the bound of the protocol, which the router reads too.
const MAX_ORGS: u64 = ferrobase_shard_protocol::MAX_ORGS;

/// The sizes of the server code and of the database readers of each org of a shard (ruling 11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrgSizes {
    /// `shard.org.writeRuntimes`: `serverCode.writeRuntimes` of each org, 2. One write runtime gives no server session
    /// (one must stay free for the writes of clients), and the pool refuses an app with jobs or `after` hooks with no
    /// server session; 2 gives one.
    pub write_runtimes: usize,
    /// `shard.org.sharedThreads`: `serverCode.sharedThreads` of each org, 1.
    pub shared_threads: usize,
    /// `shard.org.runtimeMemoryMb`: `serverCode.runtimeMemoryMb` of each org, 64.
    pub runtime_memory_mb: usize,
    /// `shard.org.sharedCallMemoryMb`: `serverCode.sharedCallMemoryMb` of each org, 16.
    pub shared_call_memory_mb: usize,
    /// `shard.org.sharedThreadMemoryMb`: `serverCode.sharedThreadMemoryMb` of each org, 80 (4 places).
    pub shared_thread_memory_mb: usize,
    /// `shard.org.loadedMemoryMaxMb`: `serverCode.loadedMemoryMaxMb` of each org,
    /// [`DEFAULT_ORG_LOADED_MEMORY_MAX_MB`].
    pub loaded_memory_max_mb: usize,
    /// `shard.org.readers`: the database readers of each org at the open, and the most idle ones, 2.
    pub readers: usize,
}

impl Default for OrgSizes {
    /// The sizes of ruling 11, with 2 write runtimes (the ruling of Task 3, concern 1: an app with jobs must open).
    fn default() -> Self {
        OrgSizes {
            write_runtimes: 2,
            shared_threads: 1,
            runtime_memory_mb: 64,
            shared_call_memory_mb: 16,
            shared_thread_memory_mb: 80,
            loaded_memory_max_mb: DEFAULT_ORG_LOADED_MEMORY_MAX_MB,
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
            ("serverCode.loadedMemoryMaxMb", self.loaded_memory_max_mb),
            (serve_settings::READERS_KEY, self.readers),
            (serve_settings::MAX_IDLE_READERS_KEY, self.readers),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
    }
}

/// The settings of a shard: its ceilings (ruling 12), the sizes of each org (ruling 11) and its convert service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShardSettings {
    /// `shard.maxOrgs`: the most orgs that are open at one time; one more open is `shard_full`.
    pub max_orgs: usize,
    /// `shard.maxKeptRuntimes`: the most kept runtimes of all orgs; past it the shard closes each org and exits 70.
    pub max_kept_runtimes: usize,
    /// `shard.memoryMb`: the memory limits of the server code of all orgs, in MiB; an open past it is `memory_full`.
    pub memory_mb: u64,
    /// `shard.org.*`: the sizes of each org.
    pub org: OrgSizes,
    /// `convert.*`: the one convert service of the shard. Each org converts with it, so its places are for all orgs
    /// together.
    pub convert: ferrobase_convert::service::ConvertSettings,
}

impl Default for ShardSettings {
    fn default() -> Self {
        ShardSettings {
            max_orgs: DEFAULT_MAX_ORGS,
            max_kept_runtimes: DEFAULT_MAX_KEPT_RUNTIMES,
            memory_mb: DEFAULT_MEMORY_MB,
            org: OrgSizes::default(),
            convert: ferrobase_convert::service::ConvertSettings::default(),
        }
    }
}

impl ShardSettings {
    /// The settings from the layers of the shard: a key that no layer gives has its default.
    ///
    /// # Errors
    /// A value that is not a whole number in the range of its key, or a shared thread memory below the memory of a
    /// call or below one place at `shard.org.loadedMemoryMaxMb`; the message names the key and its source.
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
            loaded_memory_max_mb: size("shard.org.loadedMemoryMaxMb", usize::MAX, defaults.org.loaded_memory_max_mb)?,
            readers: size("shard.org.readers", usize::try_from(serve_settings::MAX_READERS).unwrap_or(usize::MAX), defaults.org.readers)?,
        };
        if org.shared_thread_memory_mb < org.shared_call_memory_mb {
            bail!(
                "the setting shard.org.sharedThreadMemoryMb ({}) is below shard.org.sharedCallMemoryMb ({}): a shared thread of an org would have no place for a call",
                org.shared_thread_memory_mb,
                org.shared_call_memory_mb
            );
        }
        let place = crate::server_code_settings::place_mb(org.loaded_memory_max_mb, org.shared_call_memory_mb);
        if org.shared_thread_memory_mb < place {
            bail!(
                "the setting shard.org.sharedThreadMemoryMb ({}) is below the {place} MiB of one call place: shard.org.loadedMemoryMaxMb ({}) and a call of shard.org.sharedCallMemoryMb ({}) with a quarter of it; raise shard.org.sharedThreadMemoryMb or lower shard.org.loadedMemoryMaxMb",
                org.shared_thread_memory_mb,
                org.loaded_memory_max_mb,
                org.shared_call_memory_mb
            );
        }
        Ok(ShardSettings {
            max_orgs: size("shard.maxOrgs", usize::try_from(MAX_ORGS).unwrap_or(usize::MAX), defaults.max_orgs)?,
            max_kept_runtimes: size("shard.maxKeptRuntimes", usize::MAX, defaults.max_kept_runtimes)?,
            memory_mb: number("shard.memoryMb", u64::MAX, defaults.memory_mb)?,
            org,
            convert: crate::convert_settings::resolve(&crate::convert_settings::ConvertGiven::default(), layers, registry)?,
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

    /// The sources of the org on `data` with the app `app`: the env file of the supervisor, `<data>/.env`,
    /// `<data>/ferrobase.toml` and the `package.json` of `app`. The environment of the process is not read.
    ///
    /// # Errors
    /// An env file that the checks of a `.env` file refuse (its mode, its owner, its lines), a configuration file that
    /// its checks refuse, or a `package.json` that cannot be read or is not JSON.
    fn read(&self, data: &Path, app: &Path, prebuilt: Option<&Path>) -> anyhow::Result<Sources> {
        read_sources(Some(&self.env_file), data, app, prebuilt)
    }
}

/// The sources of an org on `data` with the app `app`: the env file `env_file` of the supervisor (none: no values),
/// `<data>/.env`, `<data>/ferrobase.toml` and the `package.json` of `app`. The environment of the process is not read.
///
/// # Errors
/// As [`OrgLayers::read`].
fn read_sources(env_file: Option<&Path>, data: &Path, app: &Path, prebuilt: Option<&Path>) -> anyhow::Result<Sources> {
    let read = |path: &Path| ferrobase_auth::envfile::read_with(path, Some(app), prebuilt).map_err(|error| anyhow!(error.message));
    let supervisor_env = match env_file {
        Some(path) => read(path)?,
        None => BTreeMap::new(),
    };
    let data_env_path = data.join(".env");
    let data_env = if std::fs::symlink_metadata(&data_env_path).is_ok() { read(&data_env_path)? } else { BTreeMap::new() };
    Ok(Sources {
        supervisor_env,
        data_env,
        file: ConfigFile::find(data, None).map_err(anyhow::Error::new)?,
        package_json: serve_settings::package_json(app)?,
    })
}

/// The layers of the org on `data` for `ferrobase build --data` (plan 9-1, Task 9): the layers that the open of the org
/// reads ([`org_start`]), from the supervisor's `set` and its env file `env_file` (none: no values), with the same checks.
/// The environment of the process is not read, so the manager roles and the public env values of the build are the org's.
/// `out` is the output of the build: an env file inside it is refused, as one inside the prebuilt directory of an open.
///
/// # Errors
/// As [`org_start`].
pub(crate) fn build_layers(
    set: &BTreeMap<String, String>,
    env_file: Option<&Path>,
    data: &Path,
    app: &Path,
    out: &Path,
) -> anyhow::Result<(Layers, Registry)> {
    let registry = serve_settings::registry().map_err(anyhow::Error::new)?;
    let mut all = OrgSizes::default().set_entries();
    all.extend(set.iter().map(|(key, value)| (key.clone(), value.clone())));
    let sources = read_sources(env_file, data, app, Some(out))?;
    let layers = checked_layers(&sources, &all, &registry)?;
    Ok((layers, registry))
}

/// The layers of an org from its `sources` under the supervisor's `set`, checked as an open checks them.
///
/// # Errors
/// `shard_level_key`, `private_target`, or a refusal of the checks of the layers.
fn checked_layers(sources: &Sources, set: &BTreeMap<String, String>, registry: &Registry) -> anyhow::Result<Layers> {
    // Each error of `check_org_files` is a key of the shard in a file of the org; its text starts with the code.
    sources.layers(set, &[]).check_org_files(registry, &[FETCH_ALLOW_CIDR]).map_err(|error| {
        let message = error.message.strip_prefix(SHARD_LEVEL_KEY_PREFIX).unwrap_or(&error.message).to_string();
        StartRefusal::new("shard_level_key", message)
    })?;
    // An org may narrow the ranges of the supervisor: each of its ranges must be inside one of the supervisor's. Its list
    // then replaces the supervisor's, so the supervisor's is taken out of the upper layers.
    let narrowed = narrow_fetch(sources, set, registry)?;
    let dropped: &[&str] = if narrowed { &[FETCH_ALLOW_CIDR] } else { &[] };
    let layers = sources.layers(set, dropped);
    refuse_private_targets(&layers, registry)?;
    serve_settings::check(&layers, registry)?;
    Ok(layers)
}

/// The sources of an org that [`OrgLayers::read`] read.
struct Sources {
    supervisor_env: BTreeMap<String, String>,
    data_env: BTreeMap<String, String>,
    file: Option<ConfigFile>,
    package_json: serde_json::Value,
}

impl Sources {
    /// All the layers of the org: `set`, the env file of the supervisor, then the files of the org. The keys of `dropped`
    /// are taken out of `set` and of the env file of the supervisor: the files of the org give them.
    fn layers(&self, set: &BTreeMap<String, String>, dropped: &[&str]) -> Layers {
        let names: Vec<String> = dropped.iter().map(|key| Registry::env_name(key)).collect();
        let supervisor =
            self.supervisor_env.iter().filter(|(name, _)| !names.contains(name)).map(|(name, value)| (name.clone(), value.clone()));
        Layers {
            set_flags: set
                .iter()
                .filter(|(key, _)| !dropped.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            set_by_supervisor: true,
            env: EnvValues::supervised(supervisor.collect(), self.data_env.clone()),
            file: self.file.clone(),
            package_json: self.package_json.clone(),
            ..Layers::default()
        }
    }

    /// The layers of the supervisor only: `set` and its env file.
    fn supervisor_layers(&self, set: &BTreeMap<String, String>) -> Layers {
        Layers {
            set_flags: set.iter().map(|(key, value)| (key.clone(), value.clone())).collect(),
            set_by_supervisor: true,
            env: EnvValues::supervised(self.supervisor_env.clone(), BTreeMap::new()),
            ..Layers::default()
        }
    }

    /// The layers of the files of the org only: `<data>/.env`, `ferrobase.toml` and `package.json`.
    fn org_layers(&self) -> Layers {
        Layers {
            env: EnvValues::new(BTreeMap::new(), self.data_env.clone()),
            file: self.file.clone(),
            package_json: self.package_json.clone(),
            ..Layers::default()
        }
    }
}

/// The start of the text of each error of `Layers::check_org_files`: the code, which the refusal carries apart.
const SHARD_LEVEL_KEY_PREFIX: &str = "shard_level_key: ";

/// The key that an org may give in its files when it narrows the value of the supervisor (the Task 3 ruling).
const FETCH_ALLOW_CIDR: &str = "fetch.allowCidr";

/// The keys of an egress target that an org file must not point at a loopback or private host (`private_target`).
const TARGET_KEYS: [&str; 3] = ["files.s3.endpoint", "backup.s3.endpoint", "mail.smtp.host"];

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
/// The sizes of [`OrgSizes::default`] are under `set`: a size that `set` does not give has its default of ruling 11.
///
/// # Errors
/// `shard_level_key` for a key of the shard in a file of the org (the `.env`, `ferrobase.toml`, `package.json`) or a
/// `fetch.allowCidr` of the org that widens the one of the supervisor; `private_target` for an egress target of an org
/// file on a loopback or private host; a refusal of the checks of the layers, or a value that does not fit its key.
/// `shard_level_key` also for a key `convert.*` in `set` or in the env file of the supervisor (`check_convert_keys`).
pub(crate) fn org_start(org: &OrgLayers, data: &Path, app: &Path, prebuilt: Option<&Path>, base: Settings) -> anyhow::Result<OrgStart> {
    let registry = base.registry_or_default()?;
    let mut set = OrgSizes::default().set_entries();
    set.extend(org.set.iter().map(|(key, value)| (key.clone(), value.clone())));
    let sources = org.read(data, app, prebuilt)?;
    check_convert_keys(&org.set, &sources, &registry)?;
    let layers = checked_layers(&sources, &set, &registry)?;
    let given = serve_settings::ServeGiven { prebuilt: prebuilt.is_some(), ..serve_settings::ServeGiven::default() };
    let values = serve_settings::resolve(&given, &layers, &registry)?;
    let mut flags = ServerCodeFlags::default();
    let filled = flags.fill_from(&layers, &registry)?;
    let server_code: ServerCodeSettings = flags.settings_with_sources(&filled)?;
    let held = held_keys(&set, &sources, &registry);
    let sync = crate::SyncSettings {
        max_connections: values.max_connections,
        max_connections_per_user: values.max_connections_per_user,
        max_closing_sockets: values.max_closing_sockets,
        max_calls_in_flight: values.max_calls_in_flight,
        // The keys `channels.*` and `yjs.*` are keys of the org: the values of its own layers, not of the supervisor.
        channels: values.channels,
        yjs: values.yjs,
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

/// Refuses a key `convert.*` that the supervisor gives for one org: in `set`, or as its env name in the env file of the
/// supervisor. The shard has one convert service, made from the settings of the shard command, so a value of one org
/// would have no effect. A key `convert.*` in a file of the org is a key of the shard there (`checked_layers`).
///
/// # Errors
/// `shard_level_key`, with the key and where it came from.
fn check_convert_keys(set: &BTreeMap<String, String>, sources: &Sources, registry: &Registry) -> anyhow::Result<()> {
    let in_set = set.keys().find(|key| crate::convert_settings::is_key(key)).map(|key| (key.clone(), "the set of the open"));
    let in_env = || {
        sources.supervisor_env.keys().find_map(|name| {
            registry
                .by_env_name(name)
                .filter(|spec| crate::convert_settings::is_key(spec.key))
                .map(|spec| (spec.key.to_string(), "the env file"))
        })
    };
    match in_set.or_else(in_env) {
        Some((key, source)) => {
            let message = format!(
                "the key {key} in {source} is of the shard command only (--set {key}=...): the shard has one convert service for all orgs"
            );
            Err(StartRefusal::new("shard_level_key", message).into())
        }
        None => Ok(()),
    }
}

/// The keys that an admin write of an org of a shard must not change (ruling 3): each key of the shard, each key of
/// `set`, and each key whose env name the env file of the supervisor gives. Each env name of the env file is held too,
/// for the keys of a package (`FERROBASE_PKG_…`), which the registry of the start does not hold yet.
fn held_keys(set: &BTreeMap<String, String>, sources: &Sources, registry: &Registry) -> BTreeSet<String> {
    let shard = registry.keys().filter(|spec| spec.level == Level::Shard).map(|spec| spec.key.to_string());
    let supervisor_keys = sources.supervisor_env.keys().filter_map(|name| registry.by_env_name(name).map(|spec| spec.key.to_string()));
    let supervisor_names = sources.supervisor_env.keys().filter(|name| name.starts_with("FERROBASE_")).cloned();
    shard.chain(set.keys().cloned()).chain(supervisor_keys).chain(supervisor_names).collect()
}

/// Judges the `fetch.allowCidr` of the files of the org: true when the org gives one and each of its ranges is inside a
/// range of the supervisor.
///
/// # Errors
/// `shard_level_key` when a range of the org is inside no range of the supervisor (the supervisor gives none, or the
/// range is wider); a range that does not parse.
fn narrow_fetch(sources: &Sources, set: &BTreeMap<String, String>, registry: &Registry) -> anyhow::Result<bool> {
    let Some((ranges, source)) = crate::server_code_settings::ranges_from(&sources.org_layers(), registry, FETCH_ALLOW_CIDR)? else {
        return Ok(false);
    };
    let shard = crate::server_code_settings::ranges_from(&sources.supervisor_layers(set), registry, FETCH_ALLOW_CIDR)?
        .map_or_default(|(ranges, _)| ranges);
    if let Some(wider) = ranges.iter().find(|range| !shard.iter().any(|outer| outer.contains(*range))) {
        let message = format!(
            "the key {FETCH_ALLOW_CIDR} in {} gives {wider}, which is in no range that the supervisor gives: an org may only narrow the ranges of the shard",
            source.describe(FETCH_ALLOW_CIDR)
        );
        return Err(StartRefusal::new("shard_level_key", message).into());
    }
    Ok(true)
}

/// Refuses an egress target of a file of the org on a loopback or private host (the Task 3 ruling): the server would
/// connect to a service of the shard host. The supervisor (`set`, its env file) may give any value. A DNS name that
/// resolves to such an address is not checked here.
///
/// # Errors
/// `private_target`, with the key and its source, never the value.
fn refuse_private_targets(layers: &Layers, registry: &Registry) -> anyhow::Result<()> {
    for key in TARGET_KEYS {
        let Some((text, source)) = serve_settings::scalar(layers, registry, key)? else { continue };
        let of_org = match &source {
            ferrobase_config::Source::Env(_, from) => *from == EnvSource::File,
            ferrobase_config::Source::File(_) | ferrobase_config::Source::Stored | ferrobase_config::Source::Package => true,
            _ => false,
        };
        if of_org && is_private_host(&target_host(key, &text)) {
            let message = format!(
                "the key {key} in {} names a loopback or private host: an org of a shard must not reach the hosts of the shard",
                source.describe(key)
            );
            return Err(StartRefusal::new("private_target", message).into());
        }
    }
    Ok(())
}

/// The host of the value of `key`: the host of the URL of an endpoint, or the text of `mail.smtp.host`.
fn target_host(key: &str, text: &str) -> String {
    let text = text.trim();
    if key == "mail.smtp.host" {
        return text.trim_start_matches('[').trim_end_matches(']').to_string();
    }
    match url::Url::parse(text) {
        Ok(url) => match url.host() {
            Some(url::Host::Ipv6(address)) => address.to_string(),
            Some(host) => host.to_string(),
            None => String::new(),
        },
        Err(_) => text.to_string(),
    }
}

/// True for `localhost` (and a name below it), and for a literal address that is loopback, private, link-local, shared
/// (100.64.0.0/10) or in 0.0.0.0/8, in IPv4 or IPv6. An IPv4 address is parsed with the WHATWG rules (`url::Host`), as
/// the resolver of the system reads it too: the shorthand forms `127.1`, `2130706433`, `0x7f.1` and `0` are addresses.
/// An IPv6 address that holds an IPv4 address (mapped `::ffff:a.b.c.d`, compatible `::a.b.c.d`, NAT64 `64:ff9b::/96`)
/// is judged by its IPv4 address.
fn is_private_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    if let Ok(address) = host.parse::<std::net::Ipv6Addr>() {
        return is_private_v6(address);
    }
    match url::Host::parse(&host) {
        Ok(url::Host::Ipv4(address)) => is_private_v4(address),
        Ok(url::Host::Ipv6(address)) => is_private_v6(address),
        Ok(url::Host::Domain(_)) | Err(_) => false,
    }
}

/// True for an IPv6 address that is loopback, unspecified, link-local (fe80::/10) or unique local (fc00::/7), or that
/// holds a private IPv4 address (mapped, compatible or NAT64).
fn is_private_v6(address: std::net::Ipv6Addr) -> bool {
    if address.is_loopback() || address.is_unspecified() {
        return true;
    }
    let segments = address.segments();
    let [.., a, b, c, d] = address.octets();
    let embedded = std::net::Ipv4Addr::new(a, b, c, d);
    let mapped = segments[..5] == [0; 5] && segments[5] == 0xffff;
    let compatible = segments[..6] == [0; 6];
    let nat64 = segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0];
    if mapped || compatible || nat64 {
        return is_private_v4(embedded);
    }
    let first = segments[0];
    (first & 0xffc0) == 0xfe80 || (first & 0xfe00) == 0xfc00
}

/// True for an IPv4 address that is loopback, private, link-local, shared (100.64.0.0/10) or in 0.0.0.0/8.
fn is_private_v4(address: std::net::Ipv4Addr) -> bool {
    let [first, second, ..] = address.octets();
    address.is_loopback() || address.is_private() || address.is_link_local() || first == 0 || (first == 100 && (64..128).contains(&second))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    /// Writes `text` to `path` with mode 0600.
    fn private_file(path: &Path, text: &str) {
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    /// The `OrgStart` of an org whose `ferrobase.toml` is `toml` (no file when it is empty), under the supervisor's `set`
    /// (with the public URL). The app has no `package.json`; the env file of the supervisor is empty.
    fn org_start_of(toml: &str, set: &[(&str, &str)]) -> anyhow::Result<OrgStart> {
        let (app, data, supervisor) =
            (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
        if !toml.is_empty() {
            private_file(&data.path().join("ferrobase.toml"), toml);
        }
        let env_file = supervisor.path().join("supervisor.env");
        private_file(&env_file, "");
        let mut entries: BTreeMap<String, String> = [("http.publicUrl".to_string(), "https://acme.example.com".to_string())].into();
        entries.extend(set.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())));
        org_start(&OrgLayers::new(entries, env_file), data.path(), app.path(), None, Settings::default())
    }

    /// The refusal code of `result`, which must be an error.
    fn code_of(result: anyhow::Result<OrgStart>) -> (Option<&'static str>, String) {
        let error = result.err().expect("the start is refused");
        let code = error.chain().find_map(|cause| cause.downcast_ref::<StartRefusal>()).map(|refusal| refusal.code);
        (code, format!("{error:#}"))
    }

    /// Review I2 of plan 2d-3 Task 8: the keys `yjs.*` and `channels.*` are keys of the org. The values of its files reach
    /// the settings of its hub; a value of the supervisor's `set` still applies; an org value of `yjs.maxStateBytes` past
    /// the decode limit (ruling 25) refuses the org start with `invalid_config`, and the limit itself starts.
    #[test]
    fn org_files_give_the_yjs_and_channel_keys() {
        let defaults = org_start_of("", &[]).unwrap().settings.sync;
        assert_eq!((defaults.yjs.limits.chunk_window, defaults.channels.max_subscriptions), (8, 64), "the defaults");

        let start = org_start_of("[yjs]\nchunkWindow = 7\n\n[channels]\nmaxSubscriptions = 9\n", &[]).unwrap();
        let sync = start.settings.sync;
        assert_eq!((sync.yjs.limits.chunk_window, sync.channels.max_subscriptions), (7, 9), "the values of the org file");

        let sync = org_start_of("", &[("yjs.chunkWindow", "5"), ("channels.maxSubscriptions", "6")]).unwrap().settings.sync;
        assert_eq!((sync.yjs.limits.chunk_window, sync.channels.max_subscriptions), (5, 6), "the values of the supervisor");

        let (code, text) = code_of(org_start_of("[yjs]\nmaxStateBytes = 134217729\n", &[]));
        assert_eq!(code, Some("invalid_config"), "{text}");
        assert!(text.contains("yjs.maxStateBytes") && text.contains("134217728"), "{text}");
        let at_the_limit = org_start_of("[yjs]\nmaxStateBytes = 134217728\n", &[]).unwrap();
        assert_eq!(at_the_limit.settings.sync.yjs.limits.max_state_bytes, 134_217_728, "the twin at the limit");
    }
}
