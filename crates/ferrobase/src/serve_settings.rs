//! The settings of `serve` as keys of the configuration file (spec section 5): the registry of all the keys, the layers
//! of one start, and the values of the keys of `serve` that have a flag.
//!
//! A flag that the command line gives wins (spec 5.2, source 1); [`ServeGiven`] holds those. Each other value comes
//! from the layers: the process env, the `.env` file, the configuration file, then the default.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, anyhow, bail};
use ferrobase_auth::settings::{AuthSettings, PROVIDER_SECRET_PREFIX, PROVIDER_SECRET_SUFFIX};
use ferrobase_config::{ConfigError, ConfigFile, EnvValues, KeySpec, Layers, Level, Place, Raw, Registry, Source};
use ferrobase_sync::limits::AllowedOrigin;

use crate::{
    AuthStart, Retention, ServerCodeSettings, StorageSettings,
    backup_settings::{BACKUP_KEY_ENV, BackupSettings},
    file_settings::FileSettings,
    listener_settings,
    log_settings::LogSettings,
    mail_settings::MailSettings,
    push_settings::PushSettings,
    stored_settings::{CheckReason, key_fault},
    tls_settings::TlsSettings,
};

/// A key of `serve` of the org.
const fn key(key: &'static str) -> KeySpec {
    KeySpec { key, place: Place::Deployment, repeat: false, level: Level::Org }
}

/// A key of `serve` of the shard (plan 9-1, ruling 8): the port and the disk of the process.
const fn shard_key(key: &'static str) -> KeySpec {
    KeySpec { key, place: Place::Deployment, repeat: false, level: Level::Shard }
}

/// The key of the database readers that the open makes (`Options::readers`, plan 9-1, ruling 11).
pub const READERS_KEY: &str = "storage.readers";

/// The key of the most idle database readers that the pool of readers keeps (`Options::readers`).
pub const MAX_IDLE_READERS_KEY: &str = "storage.maxIdleReaders";

/// The most database readers that [`READERS_KEY`] and [`MAX_IDLE_READERS_KEY`] take.
pub const MAX_READERS: u64 = 256;

/// The name that the DNS proof of a custom name of the org points to (plan 9-3, Q9): only the supervisor of a shard sets
/// it, in the `set` of the open, and a Rust package reads it with `PackageContext::verify_name`.
pub const VERIFY_NAME_KEY: &str = "supervisor.verifyName";

/// The keys of `serve` that are not server code and not auth, each one a deployment value (env, flag or file).
pub const SERVE_KEYS: &[KeySpec] = &[
    key(VERIFY_NAME_KEY),
    shard_key("http.port"),
    key("http.sourceMaps"),
    KeySpec { key: "http.allowOrigin", place: Place::Deployment, repeat: true, level: Level::Org },
    key("sync.maxConnections"),
    key("sync.maxConnectionsPerUser"),
    key("sync.maxClosingSockets"),
    key("retention.tombstoneDays"),
    key("retention.writeKeyDays"),
    shard_key("storage.walCeilingMb"),
    shard_key(READERS_KEY),
    shard_key(MAX_IDLE_READERS_KEY),
    key("rpc.maxInFlight"),
];

/// The default of `rpc.maxInFlight`: the calls that one connection may run at once (spec 2d section 8.2).
pub const DEFAULT_MAX_CALLS_IN_FLIGHT: usize = ferrobase_sync::limits::MAX_CALLS_IN_FLIGHT;

/// The most that `rpc.maxInFlight` may be.
pub const MAX_CALLS_IN_FLIGHT_LIMIT: u64 = 1_000;

/// The flag of each key of [`SERVE_KEYS`] that has one.
const SERVE_FLAGS: &[(&str, &str)] = &[
    ("http.port", "--port"),
    ("http.sourceMaps", "--source-maps"),
    ("http.allowOrigin", "--allow-origin"),
    ("sync.maxConnections", "--max-connections"),
    ("sync.maxConnectionsPerUser", "--max-connections-per-user"),
    ("sync.maxClosingSockets", "--max-closing-sockets"),
    ("retention.tombstoneDays", "--tombstone-retention-days"),
    ("retention.writeKeyDays", "--write-key-retention-days"),
    ("storage.walCeilingMb", "--wal-ceiling-mb"),
    ("rpc.maxInFlight", "--rpc-max-in-flight"),
];

/// The keys of `serve` apart from auth: the list of each module, in the order of the module names. A new module adds one
/// line in its place, so two changes that each add a module change different lines. The registry sorts the keys.
const SERVE_KEY_GROUPS: &[&[KeySpec]] = &[
    crate::audit_settings::KEYS,
    BackupSettings::KEYS,
    crate::channel_settings::KEYS,
    crate::convert_settings::KEYS,
    FileSettings::KEYS,
    listener_settings::KEYS,
    listener_settings::LIMIT_KEYS,
    LogSettings::KEYS,
    MailSettings::KEYS,
    crate::npm_settings::KEYS,
    PushSettings::KEYS,
    crate::seed_settings::KEYS,
    SERVE_KEYS,
    ServerCodeSettings::KEYS,
    crate::shard_settings::KEYS,
    TlsSettings::KEYS,
    crate::upgrade_settings::KEYS,
    crate::yjs_settings::KEYS,
];

/// The groups of [`SERVE_KEY_GROUPS`] that `dev` reads too (plan 4b, ruling 24; plan 3c-2, ruling 4; plan 4d, rulings 13,
/// 18, 46): `dev` binds the listeners of its active Rust packages and of its bundle, and `dev --seed` and `ferrobase seed`
/// read the keys `seed.*`. It reads one key of server code, `serverCode.loadedMemoryMaxMb` (G148). It reads the keys
/// `upgrades.*` to check them and to warn: it runs no schedule.
const DEV_KEY_GROUPS: &[&[KeySpec]] = &[
    listener_settings::KEYS,
    listener_settings::LIMIT_KEYS,
    crate::seed_settings::KEYS,
    crate::server_code_settings::DEV_KEYS,
    crate::upgrade_settings::KEYS,
];

/// The flags of the keys of `serve` that a module gives as a table, in the order of the module names.
const FLAG_GROUPS: &[&[(&str, &str)]] =
    &[crate::channel_settings::FLAGS, crate::convert_settings::FLAGS, listener_settings::FLAGS, SERVE_FLAGS, crate::yjs_settings::FLAGS];

/// Each key of `groups`.
fn keys_of(groups: &'static [&'static [KeySpec]]) -> impl Iterator<Item = KeySpec> {
    groups.iter().flat_map(|group| group.iter().copied())
}

/// The registry of the keys of the binary: `serve`, server code and auth, with the family of the provider secrets.
///
/// # Errors
/// A `ConfigError` when two keys clash; the keys are constants, so it is a defect of the binary.
pub fn registry() -> Result<Registry, ConfigError> {
    registry_with(None)
}

/// [`registry`] and the keys `extra` (the test binary's).
///
/// # Errors
/// As [`registry`].
pub fn registry_with(extra: impl IntoIterator<Item = KeySpec>) -> Result<Registry, ConfigError> {
    let keys = keys_of(SERVE_KEY_GROUPS).chain(AuthSettings::key_specs()).chain(extra);
    let mut registry = Registry::new(keys)?;
    registry.allow_env_family(PROVIDER_SECRET_PREFIX, PROVIDER_SECRET_SUFFIX);
    // The backup key is an env name, not a key (1e-6 ruling 3): the section `backup` must not refuse it.
    registry.allow_env_name(BACKUP_KEY_ENV);
    Ok(registry)
}

/// The registry of `dev` (spec ruling 12): the keys of auth only. `dev` refuses a `--set` of a key that it does not use.
///
/// # Errors
/// As [`registry`].
pub fn dev_registry() -> Result<Registry, ConfigError> {
    let mut registry = Registry::new(AuthSettings::key_specs().chain(keys_of(DEV_KEY_GROUPS)))?;
    registry.allow_env_family(PROVIDER_SECRET_PREFIX, PROVIDER_SECRET_SUFFIX);
    registry.allow_env_name(BACKUP_KEY_ENV);
    // A shell that is set up for `serve` has these names: `dev` does not read them, and does not stop for them.
    let not_read: Vec<&str> = keys_of(SERVE_KEY_GROUPS).map(|spec| spec.key).filter(|key| registry.spec(key).is_none()).collect();
    registry.ignore_env_of(not_read);
    Ok(registry)
}

/// The checks of a start before anything reads a value: the 1c refusal of a secret in a flag, `--set` or the file (also
/// below an unknown key), then the checks of the layers.
///
/// # Errors
/// A secret key in a source that must not hold it, or a refusal of [`Layers::check`].
pub fn check(layers: &Layers, registry: &Registry) -> anyhow::Result<()> {
    ferrobase_auth::settings::check_secret_names(layers).map_err(|error| anyhow!(error.message))?;
    layers.check(registry).map_err(anyhow::Error::new)
}

/// The server code settings of the layers, with `code` as the flags of the command: the one read of the keys
/// `serverCode.*`, for each command that starts server code.
///
/// # Errors
/// A value that does not fit its key, or a count that is out of range (the message names the key and its source).
pub fn server_code_of(mut code: crate::ServerCodeFlags, layers: &Layers, registry: &Registry) -> anyhow::Result<ServerCodeSettings> {
    let filled = code.fill_from(layers, registry)?;
    code.settings_with_sources(&filled)
}

/// `serverCode.loadedMemoryMaxMb` of the layers, or its default (G148), for a command that loads server code and takes
/// no other key of server code from the layers (`dev`, `migrate down`, `test e2e` and the test commands of the seeds).
///
/// # Errors
/// A value of a key of server code that does not fit its key.
pub(crate) fn loaded_memory_max_mb_of(layers: &Layers, registry: &Registry) -> anyhow::Result<usize> {
    let mut code = crate::ServerCodeFlags::default();
    code.fill_from(layers, registry)?;
    Ok(code.loaded_memory_max_mb.unwrap_or(crate::server_code_settings::DEFAULT_LOADED_MEMORY_MAX_MB))
}

/// What [`read`] gives: the settings of a start, and the two values that `serve` takes apart from them.
pub struct StartRead {
    /// The settings, with the layers and the registry that made them. The caller sets its own fields over them (the
    /// delivery, the native parts, the test seams).
    pub settings: crate::Settings,
    /// `http.port`.
    pub port: u16,
    /// `http.sourceMaps`.
    pub source_maps: bool,
}

/// The one read of the settings of `serve` and `ferrobase-test serve`: the layers of `start`, the checks of
/// [`check`], and each `resolve` and `fill_from` of the groups of keys (`http`, `sync`, `channels`, `retention`,
/// `storage`, server code with the limits of the JS listeners, `files`, `mail`, `push`, `log`, `backup`, `audit`,
/// `tls`, `upgrades`). A key that no group reads is refused here, so a binary that calls this never starts with a dropped value.
/// `sync` holds the limits that a flag or a test sets (the ping, the idle time, the aggregate interval and the row
/// limits); the keys of `sync.*` and `http.allowOrigin` are set over it.
///
/// # Errors
/// A refusal of the layers, of a value, of the TLS port, or of a count of server code.
pub fn read(
    given: &ServeGiven,
    code: crate::ServerCodeFlags,
    start: AuthStart,
    paths: (&Path, &Path, Option<&Path>),
    registry: Registry,
    sync: crate::SyncSettings,
) -> anyhow::Result<StartRead> {
    let (data, app, prebuilt) = paths;
    let mut layers = layers(data, Some(app), prebuilt, &start)?;
    check(&layers, &registry)?;
    // A stored value that stops a check of the start is dropped. The public host is not known yet, so the start of the
    // instance checks the SMTP config again.
    crate::stored_settings::fall_back_core(&mut layers, &registry, data, None);
    let values = resolve(given, &layers, &registry)?;
    let tls = TlsSettings::resolve(&layers, &registry)?;
    tls.check_http_port(values.port)?;
    let sync = crate::SyncSettings {
        max_connections: values.max_connections,
        max_connections_per_user: values.max_connections_per_user,
        max_closing_sockets: values.max_closing_sockets,
        max_calls_in_flight: values.max_calls_in_flight,
        channels: values.channels,
        yjs: values.yjs,
        allowed_origins: values.allowed_origins,
        local_origins: true,
        ..sync
    };
    let mut server_code = server_code_of(code, &layers, &registry)?;
    server_code.listeners = crate::listener_settings::ListenerSettings::resolve(&layers, &registry, server_code.places())?;
    let upgrades = crate::upgrade_settings::UpgradeSettings::resolve(&layers, &registry)?;
    upgrades.warn_at_start(&layers, &registry);
    let settings = crate::Settings {
        upgrades,
        convert: values.convert,
        retention: values.retention,
        sync,
        storage: values.storage,
        server_code,
        files: FileSettings::resolve(&layers, &registry)?,
        mail: MailSettings::resolve(&layers, &registry)?,
        push: PushSettings::resolve(&layers, &registry)?,
        log: LogSettings::resolve(&layers, &registry)?,
        backup: BackupSettings::resolve(&layers, &registry, data)?,
        audit: crate::audit_settings::AuditSettings::resolve(&layers, &registry)?,
        tls,
        auth: start,
        registry: Some(registry),
        layers: Some(layers),
        ..crate::Settings::default()
    };
    Ok(StartRead { settings, port: values.port, source_maps: values.source_maps })
}

impl ServeGiven {
    /// The key of each flag that is given.
    fn given_keys(&self) -> Vec<&'static str> {
        let given = [
            (self.port.is_some(), "http.port"),
            (self.source_maps, "http.sourceMaps"),
            (!self.allow_origin.is_empty(), "http.allowOrigin"),
            (self.max_connections.is_some(), "sync.maxConnections"),
            (self.max_connections_per_user.is_some(), "sync.maxConnectionsPerUser"),
            (self.max_closing_sockets.is_some(), "sync.maxClosingSockets"),
            (self.tombstone_retention_days.is_some(), "retention.tombstoneDays"),
            (self.write_key_retention_days.is_some(), "retention.writeKeyDays"),
            (self.wal_ceiling_mb.is_some(), "storage.walCeilingMb"),
            (self.rpc_max_in_flight.is_some(), "rpc.maxInFlight"),
        ];
        let serve = given.into_iter().filter_map(|(is_given, key)| is_given.then_some(key));
        serve.chain(self.channels.given_keys()).chain(self.convert.given_keys()).chain(self.yjs.given_keys()).collect()
    }
}

/// Refuses a `--set <key>` when the named flag of the same key is given too (ruling 40). [`Layers::check`] counts the
/// named flags that are in its `flags`; the flags of `serve` and of server code are held apart, so this counts them.
///
/// # Errors
/// A message that names the key, the flag and `--set`.
pub fn refuse_doubled(given: &ServeGiven, code: &crate::ServerCodeFlags, set: &[(String, String)]) -> anyhow::Result<()> {
    let names = flag_names();
    for key in given.given_keys().into_iter().chain(code.given_keys()) {
        if set.iter().any(|(name, _)| name == key) {
            let flag = names.get(key).map_or("a flag", String::as_str);
            bail!("the key {key} is given more than one time on the command line ({flag} and --set {key})");
        }
    }
    Ok(())
}

/// The number of times [`layers`] read the sources of `data` in this process.
#[cfg(feature = "test-support")]
#[must_use]
pub fn layer_reads(data: &Path) -> usize {
    READS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(data).copied().unwrap_or(0)
}

#[cfg(feature = "test-support")]
static READS: std::sync::Mutex<BTreeMap<PathBuf, usize>> = std::sync::Mutex::new(BTreeMap::new());

/// What the command line gives to `serve` for the keys of [`SERVE_KEYS`]: a flag that is not given is `None`, `false`
/// or empty, and the layers decide.
#[derive(Debug, Clone, Default)]
pub struct ServeGiven {
    /// `--port`.
    pub port: Option<u16>,
    /// The port when no flag and no layer give `http.port`: `None` is 8080, the default of `serve`. `ferrobase-test
    /// serve` gives `Some(0)` (a free port), so the check of the TLS ports sees the port that the server binds.
    pub default_port: Option<u16>,
    /// `--source-maps`: given means true.
    pub source_maps: bool,
    /// `--prebuilt` is given.
    pub prebuilt: bool,
    /// Each `--allow-origin`.
    pub allow_origin: Vec<String>,
    /// `--max-connections`.
    pub max_connections: Option<u32>,
    /// `--max-connections-per-user`.
    pub max_connections_per_user: Option<u32>,
    /// `--max-closing-sockets`.
    pub max_closing_sockets: Option<u32>,
    /// `--tombstone-retention-days`.
    pub tombstone_retention_days: Option<u32>,
    /// `--write-key-retention-days`.
    pub write_key_retention_days: Option<u32>,
    /// `--wal-ceiling-mb`.
    pub wal_ceiling_mb: Option<u64>,
    /// `--rpc-max-in-flight`.
    pub rpc_max_in_flight: Option<u32>,
    /// The flags of the keys `channels.*`.
    pub channels: crate::channel_settings::ChannelFlags,
    /// The flags of the convert service (`--convert-*`).
    pub convert: crate::convert_settings::ConvertGiven,
    /// The flags of the keys `yjs.*`.
    pub yjs: crate::yjs_settings::YjsFlags,
}

/// The values of the keys of [`SERVE_KEYS`].
#[derive(Debug, Clone)]
pub struct ServeValues {
    /// `http.port`.
    pub port: u16,
    /// `http.sourceMaps`.
    pub source_maps: bool,
    /// `http.allowOrigin`.
    pub allowed_origins: Vec<AllowedOrigin>,
    /// `sync.maxConnections`.
    pub max_connections: usize,
    /// `sync.maxConnectionsPerUser`.
    pub max_connections_per_user: usize,
    /// `sync.maxClosingSockets`.
    pub max_closing_sockets: usize,
    /// `retention.tombstoneDays` and `retention.writeKeyDays`.
    pub retention: Retention,
    /// `storage.walCeilingMb`.
    pub storage: StorageSettings,
    /// `rpc.maxInFlight`.
    pub max_calls_in_flight: usize,
    /// The keys `channels.*`.
    pub channels: crate::channel_settings::ChannelSettings,
    /// The `convert.*` keys.
    pub convert: ferrobase_convert::service::ConvertSettings,
    /// The keys `yjs.*`.
    pub yjs: crate::yjs_settings::YjsSettings,
}

/// The one text of a value that the layers give, or an error that names the key and the source.
pub(crate) fn one_text(key: &str, raw: &Raw, source: &Source) -> anyhow::Result<String> {
    match raw {
        Raw::Texts(texts) if texts.len() == 1 => Ok(texts[0].clone()),
        Raw::Texts(_) => Err(not_valid(key, format!("the setting {key} ({}): takes one value, not a list", source.describe(key)))),
        Raw::Json(_) => {
            Err(not_valid(key, format!("the setting {key} ({}): must be a text, a number or true or false", source.describe(key))))
        }
    }
}

fn not_valid(key: &str, message: String) -> anyhow::Error {
    key_fault(key, CheckReason::NotValid, message)
}

/// The one text of a key that takes one value, with its source; `None` when no layer has the key. A TOML list in the
/// file is refused also when it holds one item (`raw` cannot tell a list of one from a text).
pub(crate) fn scalar(layers: &Layers, registry: &Registry, key: &str) -> anyhow::Result<Option<(String, Source)>> {
    let Some((raw, source)) = layers.raw(registry, key) else { return Ok(None) };
    let in_file_list = matches!(&source, Source::File(_))
        && layers.file.as_ref().is_some_and(|file| matches!(file.entries().get(key), Some(ferrobase_config::FileValue::List(_))));
    if in_file_list {
        return Err(not_valid(key, format!("the setting {key} ({}): takes one value, not a list", source.describe(key))));
    }
    let text = one_text(key, &raw, &source)?;
    Ok(Some((text, source)))
}

/// A whole number of `key` from `min` to `max`, from the layers; `None` when no layer has the key.
pub(crate) fn whole(layers: &Layers, registry: &Registry, key: &str, min: u64, max: u64) -> anyhow::Result<Option<(u64, Source)>> {
    let Some((text, source)) = scalar(layers, registry, key)? else { return Ok(None) };
    let wrong = || not_valid(key, format!("the setting {key} ({}): must be a whole number from {min} to {max}", source.describe(key)));
    let value: u64 = text.trim().parse().map_err(|_| wrong())?;
    if value < min || value > max {
        return Err(wrong());
    }
    Ok(Some((value, source)))
}

pub(crate) fn boolean(layers: &Layers, registry: &Registry, key: &str) -> anyhow::Result<Option<(bool, Source)>> {
    let Some((text, source)) = scalar(layers, registry, key)? else { return Ok(None) };
    match text.as_str() {
        "true" => Ok(Some((true, source))),
        "false" => Ok(Some((false, source))),
        _ => Err(not_valid(key, format!("the setting {key} ({}): must be true or false", source.describe(key)))),
    }
}

fn days(count: u64) -> Duration {
    Duration::from_secs(count.saturating_mul(24 * 3600))
}

/// The value of each key of [`SERVE_KEYS`]: the flag if given, else the layers, else the default.
///
/// # Errors
/// A value that does not fit its key (the message names the key and its source), `http.sourceMaps` true with
/// `--prebuilt`, or an origin that does not parse.
pub fn resolve(given: &ServeGiven, layers: &Layers, registry: &Registry) -> anyhow::Result<ServeValues> {
    let from = |key: &str, min: u64, max: u64, flag: Option<u64>, default: u64| -> anyhow::Result<u64> {
        match flag {
            Some(value) => Ok(value),
            None => Ok(whole(layers, registry, key, min, max)?.map_or(default, |(value, _)| value)),
        }
    };
    let default_port = u64::from(given.default_port.unwrap_or(8080));
    let port = from("http.port", 0, u64::from(u16::MAX), given.port.map(u64::from), default_port)?;
    let source_maps = match (given.source_maps, boolean(layers, registry, "http.sourceMaps")?) {
        (true, _) => true,
        (false, Some((true, source))) if given.prebuilt => {
            bail!(
                "http.sourceMaps is true ({}) and --prebuilt is given: the maps of a prebuilt directory are those that its build.json lists",
                source.describe("http.sourceMaps")
            )
        }
        (false, Some((value, _))) => value,
        (false, None) => false,
    };
    let limits = ferrobase_sync::limits::Limits::default();
    let count = |key: &str, flag: Option<u32>, default: usize| -> anyhow::Result<usize> {
        let default = u64::try_from(default).unwrap_or(u64::MAX);
        let value = from(key, 1, u64::from(u32::MAX), flag.map(u64::from), default)?;
        usize::try_from(value).with_context(|| format!("the setting {key} does not fit this machine"))
    };
    let tombstone_days = from("retention.tombstoneDays", 1, u64::from(u32::MAX), given.tombstone_retention_days.map(u64::from), 7)?;
    let write_key_days = from("retention.writeKeyDays", 1, u64::from(u32::MAX), given.write_key_retention_days.map(u64::from), 7)?;
    let wal_mb = from("storage.walCeilingMb", 1, u64::MAX, given.wal_ceiling_mb, 256)?;
    let max_calls = from(
        "rpc.maxInFlight",
        1,
        MAX_CALLS_IN_FLIGHT_LIMIT,
        given.rpc_max_in_flight.map(u64::from),
        u64::try_from(DEFAULT_MAX_CALLS_IN_FLIGHT).unwrap_or(u64::MAX),
    )?;
    Ok(ServeValues {
        port: u16::try_from(port).with_context(|| "the setting http.port is not a port")?,
        source_maps,
        allowed_origins: origins(given, layers, registry)?,
        max_connections: count("sync.maxConnections", given.max_connections, limits.max_connections)?,
        max_connections_per_user: count("sync.maxConnectionsPerUser", given.max_connections_per_user, limits.max_connections_per_user)?,
        max_closing_sockets: count("sync.maxClosingSockets", given.max_closing_sockets, limits.max_closing_sockets)?,
        retention: Retention { tombstones: days(tombstone_days), write_keys: days(write_key_days) },
        storage: StorageSettings { readers: readers(layers, registry)?, ..storage_settings(wal_mb) },
        max_calls_in_flight: usize::try_from(max_calls).with_context(|| "the setting rpc.maxInFlight does not fit this machine")?,
        channels: crate::channel_settings::ChannelSettings::resolve(&given.channels, layers, registry)?,
        convert: crate::convert_settings::resolve(&given.convert, layers, registry)?,
        yjs: crate::yjs_settings::YjsSettings::resolve(&given.yjs, layers, registry)?,
    })
}

/// The settings of the writer and the disk for a WAL ceiling of `wal_ceiling_mb` MiB, with the default readers.
#[must_use]
pub fn storage_settings(wal_ceiling_mb: u64) -> StorageSettings {
    StorageSettings { wal_ceiling: wal_ceiling_mb.saturating_mul(1024 * 1024), ..StorageSettings::default() }
}

/// The database readers of [`READERS_KEY`] and [`MAX_IDLE_READERS_KEY`]; a key that no layer gives has its default.
///
/// # Errors
/// A value that is not a whole number from 1 to [`MAX_READERS`], or idle readers fewer than the readers of the open.
fn readers(layers: &Layers, registry: &Registry) -> anyhow::Result<ferrobase_data::Readers> {
    let defaults = ferrobase_data::Readers::default();
    let of = |key: &str, default: usize| -> anyhow::Result<(usize, Option<Source>)> {
        match whole(layers, registry, key, 1, MAX_READERS)? {
            Some((value, source)) => {
                Ok((usize::try_from(value).with_context(|| format!("the setting {key} does not fit this machine"))?, Some(source)))
            }
            None => Ok((default, None)),
        }
    };
    let (open, open_source) = of(READERS_KEY, defaults.open)?;
    let (max_idle, idle_source) = of(MAX_IDLE_READERS_KEY, defaults.max_idle)?;
    if max_idle < open {
        let named = |key: &str, source: Option<Source>| {
            source.map_or_else(|| format!("{key} (the default)"), |source| format!("{key} ({})", source.describe(key)))
        };
        bail!(
            "the setting {} is {max_idle}, below {} {open}: the pool would close readers that the open made",
            named(MAX_IDLE_READERS_KEY, idle_source),
            named(READERS_KEY, open_source)
        );
    }
    Ok(ferrobase_data::Readers { open, max_idle })
}

/// The allowed origins: each `--allow-origin` if one is given, else the list of the layers.
fn origins(given: &ServeGiven, layers: &Layers, registry: &Registry) -> anyhow::Result<Vec<AllowedOrigin>> {
    let key = "http.allowOrigin";
    let (texts, source) = if given.allow_origin.is_empty() {
        match layers.raw(registry, key) {
            Some((Raw::Texts(texts), source)) => {
                (texts.iter().flat_map(|text| text.split(',')).map(|item| item.trim().to_string()).collect(), Some(source))
            }
            Some((Raw::Json(_), source)) => bail!("the setting {key} ({}): must be a list of texts", source.describe(key)),
            None => (Vec::new(), None),
        }
    } else {
        (given.allow_origin.clone(), None)
    };
    let place = source.map_or_else(|| "--allow-origin".to_string(), |source| source.describe(key));
    texts
        .iter()
        .filter(|text| !text.is_empty())
        .map(|text| AllowedOrigin::parse(text).map_err(|failure| anyhow!("the setting {key} ({place}): {failure}")))
        .collect()
}

/// The named flag of each key that has one, by key, for the messages of the layers.
fn flag_names() -> BTreeMap<String, String> {
    let tables = FLAG_GROUPS.iter().flat_map(|group| group.iter()).map(|(key, flag)| ((*key).to_string(), (*flag).to_string()));
    tables.chain(AuthSettings::flag_names()).chain(ServerCodeSettings::flag_names()).collect()
}

/// The layers of one start: the flags of `start`, the process env, the `.env` file, the configuration file, the stored
/// values of the database of `data` and the `package.json` of `app`.
///
/// # Errors
/// A `FERROBASE_` variable that is not UTF-8, an `.env` file or a configuration file that the checks refuse, and a
/// `package.json` that cannot be read or is not JSON.
pub fn layers(data: &Path, app: Option<&Path>, prebuilt: Option<&Path>, start: &AuthStart) -> anyhow::Result<Layers> {
    #[cfg(feature = "test-support")]
    {
        *READS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).entry(data.to_path_buf()).or_default() += 1;
    }
    let process = crate::ferrobase_environment()?;
    let default_file = data.join(".env");
    let env_file: Option<PathBuf> = match &start.env_file {
        Some(path) => Some(path.clone()),
        None => std::fs::symlink_metadata(&default_file).is_ok().then_some(default_file),
    };
    let file = match env_file {
        Some(path) => ferrobase_auth::envfile::read_with(&path, app, prebuilt).map_err(|error| anyhow!(error.message))?,
        None => BTreeMap::new(),
    };
    let package_json = match app {
        None => serde_json::Value::Null,
        Some(app) => package_json(app)?,
    };
    let (stored, stored_ignored) = crate::stored_settings::layer(data);
    Ok(Layers {
        flags: start.flags.clone(),
        flag_names: flag_names(),
        set_flags: start.set.clone(),
        set_by_supervisor: false,
        env: EnvValues::new(process, file),
        file: if start.no_config { None } else { ConfigFile::find(data, start.config.as_deref()).map_err(anyhow::Error::new)? },
        stored,
        stored_ignored,
        package_json,
    })
}

/// The `package.json` of `app`, or JSON `null` when it has none.
///
/// # Errors
/// A `package.json` that cannot be read or is not JSON.
pub(crate) fn package_json(app: &Path) -> anyhow::Result<serde_json::Value> {
    let package_path = app.join("package.json");
    match std::fs::read_to_string(&package_path) {
        Ok(text) => ferrobase_json::from_str(&text).with_context(|| format!("{} is not valid JSON", package_path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::Value::Null),
        Err(error) => Err(anyhow::Error::new(error).context(format!("cannot read {}", package_path.display()))),
    }
}
