//! The logic of the `ferrobase` command: [`build_command`] builds an app, [`build_native_command`] builds
//! its React Native bundle, [`fingerprint_command`] prints the runtime fingerprint of its native binary,
//! `serve` builds, migrates and serves it, and [`migrate`] holds the commands that write, check, list and
//! reverse migrations and print schemas. [`dev`] holds the parts of `ferrobase dev`.
//! The binary parses the arguments, sets up the log and turns an error into the exit code.
pub mod app;
mod app_users;
pub mod audit_settings;
pub mod audit_trim;
pub mod auth_command;
pub mod auth_delete_service;
pub mod auth_events_service;
mod backend;
pub mod backup_command;
pub mod backup_service;
pub mod backup_settings;
pub mod blob_source;
pub mod build_command;
pub mod build_native_command;
pub mod calls_service;
pub mod channel_service;
pub mod channel_settings;
mod claims;
pub mod config_command;
pub mod config_view;
pub mod convert_bridge;
pub mod convert_settings;
pub mod core_package;
pub mod data_command;
pub mod data_http;
pub mod dev;
pub mod file_settings;
pub mod files_command;
pub mod files_http;
pub mod fingerprint_command;
pub mod grants_command;
pub mod help_values;
pub mod hermesc;
mod http;
mod instance;
pub mod listen_throttle;
pub mod listener_service;
pub mod listener_settings;
pub(crate) mod live;
pub mod log_format;
pub mod log_service;
pub mod log_settings;
pub mod logs_command;
pub mod mail_service;
pub mod mail_settings;
pub mod manifest;
pub mod memory;
pub mod migrate;
pub mod npm_settings;
pub mod npm_source;
mod offboard;
pub mod operation;
pub mod operator_http;
pub mod ota;
pub mod ota_command;
mod outer_route;
pub mod package_command;
mod package_secrets;
pub mod package_sessions_service;
pub mod package_settings;
pub mod page_frames;
mod prebuilt_inputs;
mod private_temp;
pub mod push_command;
pub mod push_http;
pub mod push_service;
pub mod push_settings;
pub mod rate_window;
mod reload;
pub mod routes_http;
pub mod rust_packages;
pub mod rust_runtime;
mod schema;
pub mod schema_version;
mod seat_code;
pub mod seed_command;
pub mod seed_run;
pub mod seed_settings;
pub mod seed_snapshot;
pub mod serve_settings;
mod server_code_settings;
pub mod server_ops;
pub mod shard;
pub mod shard_settings;
mod static_files;
pub mod store_service;
pub mod stored_settings;
#[cfg(unix)]
pub mod test_e2e_command;
#[cfg(feature = "test-support")]
pub mod test_hooks;
#[cfg(feature = "test-support")]
pub mod test_log;
pub mod test_server;
mod thumbs_bridge;
pub mod thumbs_http;
pub mod tls_http;
pub mod tls_service;
pub mod tls_settings;
pub mod types_command;
pub mod upgrade_settings;
pub mod upgrades;
pub mod utc_zone;
pub mod yjs_service;
pub mod yjs_settings;
pub mod yjs_triggers;

use std::{
    collections::BTreeMap,
    future::Future,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use anyhow::{Context, bail};
use app::App;
pub use backend::StopError;
use backend::{AuthInputs, BackendInputs, StartFailure};
use ferrobase_auth::{Auth, http::HttpState, secrets::EnvValues, settings::AuthSettings};
use ferrobase_build::{BuildOptions, SourceMaps};
use ferrobase_config::{Layers, Registry};
use ferrobase_data::{Database, HookTimer, SystemTimer};
use ferrobase_js::{Bundle, Cron, Jobs};
use ferrobase_sync::{
    limits::{AllowedOrigin, Limits},
    server::Hub,
    time::Timer,
};
pub use http::{CORE_API_SEGMENTS, CORE_PATH_PREFIXES};
pub use instance::{Embedding, Instance, InstanceSpec, Opened, ReadOnlyHandle};
pub use schema::load_schema;
pub use server_code_settings::{
    FilledFrom, LogFormat, MAX_AFTER_HOOK_BACKLOG, MAX_AFTER_HOOK_CONCURRENCY, MAX_FETCH_CALLS, MAX_FETCH_CONNECTIONS, MAX_IDLE_RUNTIMES,
    MAX_JOB_CONCURRENCY, MAX_ROUTE_BODY_LIMIT_MB, MAX_ROUTE_CALLS, MAX_ROUTE_STREAM_GRACE_MS, MAX_ROUTE_STREAM_LIMIT_MB,
    MAX_ROUTE_STREAM_LIMIT_MS, MAX_ROUTE_STREAM_MIN_RATE, MAX_ROUTE_WAIT_MS, MAX_RUNTIME_QUEUE_LIMIT, MAX_SHARED_THREADS,
    MAX_WRITE_RUNTIMES, RouteFlags, ServerCodeFlags, ServerCodeSettings,
};
use sha2::Digest;
use static_files::StaticSite;

/// A refusal of a start with a code that a supervisor reads (plan 9-1, Task 5): `data_dir_locked`, `shard_level_key`,
/// `prebuilt_required`, `private_target`, `invalid_config`. The text is `<code>: <message>`. A shard finds the code by
/// the type of a cause of the error, never by its text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {message}")]
pub struct StartRefusal {
    /// The code.
    pub code: &'static str,
    /// The text after the code.
    pub message: String,
}

impl StartRefusal {
    /// The refusal `code` with `message`.
    #[must_use]
    pub fn new(code: &'static str, message: impl Into<String>) -> StartRefusal {
        StartRefusal { code, message: message.into() }
    }
}

/// An `invalid_config` [`StartRefusal`] with `message`, as an error.
pub(crate) fn invalid_config(message: impl Into<String>) -> anyhow::Error {
    StartRefusal::new("invalid_config", message).into()
}

/// How long the database keeps tombstones and write keys (`--tombstone-retention-days`,
/// `--write-key-retention-days`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    /// How long a tombstone is kept: a client that was away longer takes snapshots.
    pub tombstones: Duration,
    /// How long a write key is kept: a write sent again after it runs again.
    pub write_keys: Duration,
}

impl Default for Retention {
    fn default() -> Self {
        Retention { tombstones: ferrobase_data::DEFAULT_TOMBSTONE_RETENTION, write_keys: ferrobase_data::DEFAULT_WRITE_KEY_RETENTION }
    }
}

/// What `serve` takes for the sync server: the connection limits and the allowed origins
/// (`--max-connections`, `--max-connections-per-user`, `--max-closing-sockets`, `--allow-origin`), and the
/// three times that only a test changes.
#[derive(Debug, Clone)]
pub struct SyncSettings {
    /// The most connections in all; an upgrade beyond it gets HTTP 503.
    pub max_connections: usize,
    /// The most connections of one user; a `hello` beyond it gets `too_many_connections` and close 1013.
    pub max_connections_per_user: usize,
    /// The most sockets that the server closes at once (close frame or drain); one past it is dropped at once.
    pub max_closing_sockets: usize,
    /// The most calls of one connection that have no answer yet (`rpc.maxInFlight`).
    pub max_calls_in_flight: usize,
    /// The keys `channels.*`: the channel subscriptions of a connection, the size of a message, the publish rate and the
    /// queue of a connection.
    pub channels: channel_settings::ChannelSettings,
    /// The keys `yjs.*`: the bounds of Yjs documents (`Limits::yjs`).
    pub yjs: yjs_settings::YjsSettings,
    /// The origins that may open a socket, in addition to the local ones when `local_origins` is true.
    pub allowed_origins: Vec<AllowedOrigin>,
    /// Whether `localhost`, `127.0.0.1` and `[::1]` with any port may open a socket (true by default; `ferrobase dev`
    /// lists the origins of its listener in `allowed_origins` and turns this off).
    pub local_origins: bool,
    /// The time between the WebSocket pings of the server. A test setting (`--ping-interval-ms`).
    pub ping_interval: Duration,
    /// The silence after which a connection closes. A test setting (`--idle-timeout-ms`).
    pub idle_timeout: Duration,
    /// The least time between two queries of one live aggregate. A test setting (`--aggregate-interval-ms`).
    pub aggregate_interval: Duration,
    /// The most rows of a snapshot and the most entries of a delta, for the hub (`ready`) and the database alike. A test
    /// setting (`--row-limit`).
    pub row_limits: ferrobase_data::RowLimits,
}

impl Default for SyncSettings {
    fn default() -> Self {
        let limits = Limits::default();
        SyncSettings {
            max_connections: limits.max_connections,
            max_connections_per_user: limits.max_connections_per_user,
            max_closing_sockets: limits.max_closing_sockets,
            max_calls_in_flight: limits.max_calls_in_flight,
            channels: channel_settings::ChannelSettings::default(),
            yjs: yjs_settings::YjsSettings::default(),
            allowed_origins: Vec::new(),
            local_origins: true,
            ping_interval: limits.ping_interval,
            idle_timeout: limits.idle_timeout,
            aggregate_interval: limits.aggregate_interval,
            row_limits: limits.row_limits(),
        }
    }
}

/// The settings of the writer and the disk (`--wal-ceiling-mb`; spec section 8.10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StorageSettings {
    /// `Options::wal_ceiling`: the size of the WAL file above which the writer stops the reads that run. The default
    /// is [`ferrobase_data::DEFAULT_WAL_CEILING`].
    pub wal_ceiling: u64,
    /// `Options::readers`: the database readers of the open and the most idle ones (`storage.readers`,
    /// `storage.maxIdleReaders`; plan 9-1, ruling 11).
    pub readers: ferrobase_data::Readers,
}

impl Default for StorageSettings {
    fn default() -> Self {
        StorageSettings { wal_ceiling: ferrobase_data::DEFAULT_WAL_CEILING, readers: ferrobase_data::Readers::default() }
    }
}

/// The settings of `serve` that have a default: how long the database keeps its records, what the sync server
/// limits, the ceiling of the WAL, the limits of server code, and the inputs of the start-time settings of auth.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    /// Tombstones and write keys.
    pub retention: Retention,
    /// Connections, origins and times.
    pub sync: SyncSettings,
    /// The writer and the disk.
    pub storage: StorageSettings,
    /// The pool, the hooks and the jobs (spec section 13).
    pub server_code: ServerCodeSettings,
    /// The limits of files (`files.*`).
    pub files: file_settings::FileSettings,
    /// The mail transport and its limits (`mail.*`); `dev` and `test-server` keep the default (capture).
    pub mail: mail_settings::MailSettings,
    /// The push transport and its keys (`push.*`); `dev` and `test-server` keep the default (capture).
    pub push: push_settings::PushSettings,
    /// The log database and Sentry (`log.*`); `dev` and `test-server` keep the default.
    pub log: log_settings::LogSettings,
    /// The backups (`backup.*`). The `Default` takes no data directory, so its `dir` is empty; `serve` always resolves.
    pub backup: backup_settings::BackupSettings,
    /// TLS (`tls.*`); `dev` and `test-server` keep the default (off).
    pub tls: tls_settings::TlsSettings,
    /// The convert service (`convert.*`).
    pub convert: ferrobase_convert::service::ConvertSettings,
    /// The retention of the audit log (`audit.*`).
    pub audit: audit_settings::AuditSettings,
    /// The upgrades on a schedule (`upgrades.*`); `dev` reads them and runs no schedule.
    pub upgrades: upgrade_settings::UpgradeSettings,
    /// The delivery of log lines that `serve` starts with; `None` for each other start. Its layer is on the subscriber
    /// from the first step of `main`, with its filter off until the start opens the log database. A supervised instance
    /// puts its own delivery here, from the `log_routes` of its embedding (`Instance::open`, plan 9-1, ruling 16).
    pub delivery: Option<ferrobase_log::layer::Delivery>,
    /// The native bundles of `serve` and the update store.
    pub native: NativeServe,
    /// Set only by `ferrobase test-server`: the shifted clock of the writer, and the control routes (`test_server`).
    pub harness: Option<test_server::Harness>,
    /// True for `test-server` and `dev` (plan 3c-2, ruling 5): each JS listener of the bundle that no value of
    /// `listeners.bind` names is bound on 127.0.0.1 with a free port. `serve` binds only the values.
    pub js_listener_defaults: bool,
    /// The flags of the start-time settings and the `.env` file.
    pub auth: AuthStart,
    /// The registry of the keys that the start checks: the caller's, or [`serve_settings::registry`] when `None`.
    pub registry: Option<Registry>,
    /// The layers of the start, built one time by the caller (`serve`); auth takes them, so that the file and the env
    /// are read one time. `None`: the start builds them.
    pub layers: Option<ferrobase_config::Layers>,
    /// Start also when [`acl_paths`] finds an extended ACL (`--allow-acl`); without it such a start is refused.
    pub allow_acl: bool,
    /// The seed source of a fresh seed run (plan 4d, ruling 38; `pub` because `Settings` is built with
    /// `..Settings::default()` outside the crate). With it, the database gets the seed source and its clock, the job
    /// runner runs one job at a time after the `after` runs, and the backend starts no scheduler. `None` for each other
    /// start.
    pub seed: Option<Arc<ferrobase_data::seed::SeedSource>>,
    /// What a start seeds (plan 4d, ruling 38; `pub` as `seed`): an empty database gets the snapshot of the environment,
    /// and a database with data gets an in-place run on the first backend. `None` seeds nothing.
    pub seed_on_start: Option<seed_snapshot::SeedOnStart>,
    /// `serve --allow-downgrade <name>` (ruling 9 of plan 4c): a package of the data directory that is newer than the app is
    /// downgraded at start, from the ledger. Empty for each other start (`dev` and `test-server` have no such flag).
    pub allow_downgrade: Vec<String>,
    /// `serve --allow-uninstall <name>` (ruling 8 of plan 4c): a package of origin `app` that the app no longer has is
    /// uninstalled at start. Empty for each other start.
    pub allow_uninstall: Vec<String>,
    /// The seams of the tests (feature `test-support`).
    #[cfg(feature = "test-support")]
    pub test: TestSeams,
}

/// What the command line gives to the start-time settings (spec section 24): the flags as (key, value) pairs
/// (`--public-url`, `--trusted-proxy`, `--set`), `--env-file` and `--config`.
#[derive(Debug, Clone, Default)]
pub struct AuthStart {
    /// `http.publicUrl` from `--public-url` and `http.trustedProxy` from each `--trusted-proxy`: the named flags.
    pub flags: Vec<(String, String)>,
    /// Each `--set <key>=<value>`, apart from the named flags so that a message names the flag that was typed.
    pub set: Vec<(String, String)>,
    /// `--env-file`; else `<data>/.env` when it exists.
    pub env_file: Option<PathBuf>,
    /// `--config`; else `<data>/ferrobase.toml` when it exists.
    pub config: Option<PathBuf>,
    /// Read no configuration file, also not `<data>/ferrobase.toml` (`dev`, spec ruling 12).
    pub no_config: bool,
}

impl Settings {
    /// The registry of the caller, else the one of the binary.
    fn registry_or_default(&self) -> anyhow::Result<Registry> {
        match &self.registry {
            Some(registry) => Ok(registry.clone()),
            None => serve_settings::registry().map_err(anyhow::Error::new),
        }
    }
}

/// The public values of a web build (`FERROBASE_PUBLIC_*`) that `layers` give: of `serve`, the environment of the
/// process, then its `.env` file; of an org of a shard (and of `ferrobase build --data`), the env file of the supervisor,
/// then `<data>/.env`. The first source of a name wins, as for each key. The build also reads the `.env` files of the app.
pub(crate) fn public_env(layers: &ferrobase_config::Layers) -> ferrobase_build::BuildEnv {
    layers
        .env
        .names()
        .filter(|(name, _)| name.starts_with(ferrobase_build::PUBLIC_PREFIX))
        .filter_map(|(name, _)| layers.env.get(name).map(|(value, _)| (name.to_string(), value.to_string())))
        .collect()
}

/// The `FERROBASE_` variables of the process environment. A variable of another program is not read, also when it is
/// not UTF-8 (`std::env::vars` would panic on it).
///
/// # Errors
///
/// A `FERROBASE_` variable whose value is not UTF-8; the message names it and holds no value.
pub(crate) fn ferrobase_environment() -> anyhow::Result<BTreeMap<String, String>> {
    let mut values = BTreeMap::new();
    for (name, value) in std::env::vars_os() {
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with("FERROBASE_") {
            continue;
        }
        let Ok(value) = value.into_string() else {
            bail!("the environment variable {name} is not UTF-8 text; give its value as UTF-8");
        };
        values.insert(name.to_string(), value);
    }
    Ok(values)
}

/// Loads the start-time settings from `layers` (the flags, the process env, the `.env` file, the configuration file and
/// the app's `package.json`, spec section 24.1), and gives the `FERROBASE_` values of the env and the `.env` file (the
/// master key reads them). The layers are read by the caller, so that one start reads its sources one time.
fn load_auth_settings(layers: Layers, registry: &Registry) -> anyhow::Result<(AuthSettings, EnvValues)> {
    // The error keeps its code, so that the CLI can answer it (review 11, item 6).
    let settings = AuthSettings::load(&layers, registry).map_err(anyhow::Error::new)?;
    Ok((settings, layers.env))
}

/// As [`load_auth_settings`], and it reads the layers: for a command that may have no app directory (`ferrobase auth`
/// with no `--app`): then no `package.json` is read. The third value is `writes.maxChangeBytes`: the direct path writes,
/// and its transactions have the cap that the server has.
pub(crate) fn load_auth_settings_of(
    app: Option<&Path>,
    data: &Path,
    prebuilt: Option<&Path>,
    start: &AuthStart,
    registry: &Registry,
) -> anyhow::Result<(AuthSettings, EnvValues, u64)> {
    let layers = serve_settings::layers(data, app, prebuilt, start)?;
    let cap = serve_settings::server_code_of(ServerCodeFlags::default(), &layers, registry)?.max_change_bytes;
    let (settings, env) = load_auth_settings(layers, registry)?;
    Ok((settings, env, cap))
}

/// [`secure_data_dir_as`] for the effective user of this process. `serve`, `dev` and the direct path of `ferrobase
/// auth` call it before their first write.
///
/// # Errors
///
/// As [`secure_data_dir_as`].
pub fn secure_data_dir(data: &Path) -> anyhow::Result<()> {
    secure_data_dir_as(data, nix::unistd::geteuid().as_raw())
}

/// Makes the data directory private to the user `euid` (review 11, item 2): the database holds password hashes, and
/// the directory holds the key file. It sets the umask of the process to 077, so that each file and directory that
/// this process makes after it gets mode 0600 or 0700. A directory that does not exist is made with mode 0700. A
/// directory that another user owns stops the start, whatever its mode and also for root (review 12, item 7). A
/// directory whose mode lets the group or others in is set to 0700, with a warn line. Each file and directory below
/// it that `euid` owns loses its group and other bits (review 12, item 6), with one warn line; a link is not followed.
///
/// # Errors
///
/// A path that is not a directory; a directory that another user owns (its mode does not change); a directory or a
/// file that cannot be made, read or changed.
pub fn secure_data_dir_as(data: &Path, euid: u32) -> anyhow::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
    nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(0o077));
    let meta = match std::fs::metadata(data) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(data)
                .with_context(|| format!("cannot create the data directory {}", data.display()))?;
            return Ok(());
        }
        Err(error) => return Err(anyhow::Error::new(error).context(format!("cannot read the data directory {}", data.display()))),
    };
    if !meta.is_dir() {
        bail!("the data directory {} is not a directory", data.display());
    }
    let mode = meta.mode() & 0o777;
    if meta.uid() != euid {
        bail!(
            "the data directory {} belongs to the user {}, not to the user of this server ({euid}): give the directory to \
             this user with mode 0700",
            data.display(),
            meta.uid()
        );
    }
    if mode & 0o077 != 0 {
        std::fs::set_permissions(data, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("cannot set the mode of the data directory {}", data.display()))?;
        tracing::warn!(
            data = %data.display(),
            old_mode = %format!("{mode:03o}"),
            "set the mode of the data directory to 0700: it let other users in, and it holds password hashes and the key file"
        );
    }
    let changed = close_entries(data, euid)?;
    if changed > 0 {
        tracing::warn!(
            data = %data.display(),
            changed,
            "removed the group and other bits of files and directories in the data directory: they let other users in"
        );
    }
    Ok(())
}

/// The secret files of the data directory that keep their mode here: their own start checks refuse a mode that lets
/// another user read them (spec 10, spec 24.1). A secret that another user could read may have leaked, so the start
/// stops and says so; a silent fix would hide it.
const CHECKED_SECRET_FILES: [&str; 3] = [".env", ferrobase_auth::secrets::SECRET_KEY_FILE, ferrobase_auth::secrets::NEW_KEY_FILE];

/// Removes the group and other bits of each file and directory below `data` that `euid` owns, and returns how many
/// changed. A link is not followed; an entry of another user is left as it is, and so are the secret files of
/// [`CHECKED_SECRET_FILES`] at the top.
fn close_entries(data: &Path, euid: u32) -> anyhow::Result<usize> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let mut changed = 0;
    let mut todo = vec![data.to_path_buf()];
    while let Some(dir) = todo.pop() {
        let entries = std::fs::read_dir(&dir).with_context(|| format!("cannot read {}", dir.display()))?;
        for entry in entries {
            let entry = entry.with_context(|| format!("cannot read {}", dir.display()))?;
            let path = entry.path();
            if dir == data && entry.file_name().to_str().is_some_and(|name| CHECKED_SECRET_FILES.contains(&name)) {
                continue;
            }
            let meta = std::fs::symlink_metadata(&path).with_context(|| format!("cannot read {}", path.display()))?;
            if meta.file_type().is_symlink() || meta.uid() != euid {
                continue;
            }
            if meta.is_dir() {
                todo.push(path.clone());
            }
            let mode = meta.mode() & 0o7777;
            if mode & 0o077 != 0 {
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode & !0o077))
                    .with_context(|| format!("cannot set the mode of {}", path.display()))?;
                changed += 1;
            }
        }
    }
    Ok(changed)
}

/// What the ACL check found on one path (review 12, item 6; review 13, item 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AclFinding {
    /// The path has an extended ACL.
    Acl,
    /// The check could not run, or its lister failed: an ACL is not ruled out, so the path counts as one (fail closed).
    /// The text is the reason.
    Unchecked(String),
}

/// The paths among the data directory, `db/` and the key files that have an extended ACL, or whose check failed (review
/// 12, item 6; review 13, item 4). An ACL can let another user read what the modes keep private. macOS only: the
/// entries that `/bin/ls -led` prints (no crate is vendored for it, and the code has no `unsafe`). On other systems the
/// list is empty.
#[must_use]
pub fn acl_findings(data: &Path) -> Vec<(std::path::PathBuf, AclFinding)> {
    acl_findings_with(data, Path::new("/bin/ls"))
}

/// [`acl_findings`] with the lister `ls` in place of `/bin/ls`, so a test can give one that cannot run or that fails.
#[must_use]
pub fn acl_findings_with(data: &Path, ls: &Path) -> Vec<(std::path::PathBuf, AclFinding)> {
    let candidates = [
        data.to_path_buf(),
        data.join("db"),
        data.join(ferrobase_auth::secrets::SECRET_KEY_FILE),
        data.join(ferrobase_auth::secrets::NEW_KEY_FILE),
    ];
    candidates
        .into_iter()
        .filter(|path| path.symlink_metadata().is_ok())
        .filter_map(|path| {
            // The ACL that counts is the one on the real directory or file, at the end of each link on the way (review
            // 14, item 1). A path that does not resolve (a link to nothing) is checked as it is.
            let real = path.canonicalize().unwrap_or_else(|_| path.clone());
            acl_of(&real, ls).map(|finding| (path, finding))
        })
        .collect()
}

/// The paths of [`acl_findings`], with no reason.
#[must_use]
pub fn acl_paths(data: &Path) -> Vec<std::path::PathBuf> {
    acl_findings(data).into_iter().map(|(path, _)| path).collect()
}

/// The paths of `findings` for a person: a path whose check failed has its reason.
#[must_use]
pub fn describe_acl_findings(findings: &[(std::path::PathBuf, AclFinding)]) -> String {
    findings
        .iter()
        .map(|(path, finding)| match finding {
            AclFinding::Acl => path.display().to_string(),
            AclFinding::Unchecked(reason) => format!("{} (not checked: {reason})", path.display()),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(target_os = "macos")]
fn acl_of(path: &Path, ls: &Path) -> Option<AclFinding> {
    let output = match std::process::Command::new(ls).arg("-led").arg("--").arg(path).output() {
        Ok(output) => output,
        Err(error) => return Some(AclFinding::Unchecked(format!("cannot run {}: {error}", ls.display()))),
    };
    if !output.status.success() {
        return Some(AclFinding::Unchecked(format!("{} failed: {}", ls.display(), output.status)));
    }
    // `-e` prints each entry of an ACL on its own line after the line of the path: ` 0: group:everyone allow …`. (The
    // `+` after the mode is not reliable: `@` of extended attributes takes its place.)
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .skip(1)
        .any(|line| {
            let line = line.trim_start();
            let digits = line.bytes().take_while(u8::is_ascii_digit).count();
            digits > 0 && line.as_bytes().get(digits) == Some(&b':')
        })
        .then_some(AclFinding::Acl)
}

#[cfg(not(target_os = "macos"))]
fn acl_of(_path: &Path, _ls: &Path) -> Option<AclFinding> {
    None
}

/// The checks of the data directory before a start of `serve` or `dev` takes its lock: it is made private to this user
/// ([`secure_data_dir`]), and an extended ACL stops the start unless `allow_acl`.
///
/// # Errors
///
/// As [`secure_data_dir`], and an ACL with no `allow_acl`.
pub(crate) fn check_data_dir(data: &Path, allow_acl: bool) -> anyhow::Result<()> {
    // The data directory and each file in it are for this user only (review 11, item 2), from the first write on.
    secure_data_dir(data)?;
    let acl = acl_findings(data);
    if !acl.is_empty() {
        let names = describe_acl_findings(&acl);
        if !allow_acl {
            bail!(
                "an extended access control list is on {names}, or cannot be ruled out: it can let other users read the \
                 password hashes or the key file. Remove it (chmod -N <path>), or start with --allow-acl"
            );
        }
        tracing::warn!(paths = %names, "an extended access control list is on the data directory; --allow-acl lets the start go on");
    }
    Ok(())
}

/// The start-time settings of auth for a start of `serve` or `dev` under the lock of `data` (spec 24): the settings,
/// the `FERROBASE_` values, and the check of the master key source, before anything is built. The origin of the public
/// URL joins the origins that may open a socket (the owner's decision of 2026-12-10: React Native on Android sends the
/// endpoint's own origin).
///
/// # Errors
///
/// A temporary key file that cannot be removed, settings that do not load, a wrong source of the master key, and a
/// public URL whose origin does not parse.
pub(crate) fn auth_start(
    data: &Path,
    layers: Layers,
    registry: &Registry,
    timer: Arc<dyn Timer>,
    allowed_origins: &mut Vec<AllowedOrigin>,
) -> anyhow::Result<AuthInputs> {
    // Under the lock: no other start makes the key file now, so a temporary key file is what a crash left.
    let stale = ferrobase_auth::secrets::remove_stale_key_files(data).map_err(|error| anyhow::anyhow!(error.message))?;
    if stale > 0 {
        tracing::info!(count = stale, "removed temporary key files that an earlier start left");
    }
    // The start-time settings stop a wrong start before anything is built.
    let (auth_settings, env) = load_auth_settings(layers, registry)?;
    // The master key (spec 10): a wrong key source stops the start here, before anything is built. The first backend
    // takes it; a backend that `dev` starts again loads it again (`AuthInputs::master`).
    // The wrapped tables of the Rust packages before the key (ruling 5 of plan mail-1b): a sealed value of a package is
    // a keyed row, so a lost key file stops the start.
    let wrapped = rust_packages::wrapped_tables()?;
    let master = ferrobase_auth::secrets::MasterKey::load(data, &env, &wrapped).map_err(|error| anyhow::anyhow!(error.message))?;
    tracing::info!(source = ?master.1, "master key loaded");
    for range in auth_settings.open_trusted_proxies() {
        tracing::warn!(
            %range,
            "the trusted proxy range holds each address: each client can set its own address with X-Forwarded-For and \
             send a token over plain HTTP; give the range of the proxy only"
        );
    }
    let public_origin = auth_settings.public_origin();
    allowed_origins.push(
        AllowedOrigin::parse(&public_origin).map_err(|error| anyhow::anyhow!("the origin {public_origin} of the public URL: {error}"))?,
    );
    tracing::info!(public_url = %public_origin, "start-time settings loaded");
    Ok(AuthInputs::new(data, auth_settings, env, registry.secret_keys().map(String::from).collect(), master, wrapped, timer))
}

/// The native side of `serve`: the platforms whose bundles it builds and releases at start, their channel, prebuilt
/// bundle directories, and whether the update store takes plain JavaScript (a test setting).
#[derive(Debug, Clone, Default)]
pub struct NativeServe {
    /// The platforms of `--native`.
    pub platforms: Vec<ferrobase_build::Platform>,
    /// `--native-channel`; none is `production`.
    pub channel: Option<ota::Channel>,
    /// The directories of `--prebuilt-native`.
    pub prebuilt: Vec<PathBuf>,
    /// `--ota-allow-plain-js`: an update of plain JavaScript verifies (a phone runs bytecode).
    pub allow_plain_js: bool,
}

/// The seams of the tests of `serve` (feature `test-support`; a release build has none).
#[cfg(feature = "test-support")]
#[derive(Clone, Default)]
pub struct TestSeams {
    /// `--test-hold-start`: after the database opened, the start waits for a line on stdin (or its end), so that a
    /// test can send a signal while the start waits.
    pub hold_start: bool,
    /// `--test-kill-writer`: after the ready line, a line on stdin makes the writer thread panic.
    pub kill_writer: bool,
    /// `--test-hold-yjs-append`: the first Yjs append of the writer waits just before its commit for a line on stdin, and
    /// the `info` event `yjs_append_held` says so (plan 2d-3, Task 20: no ack before the commit).
    pub hold_yjs_append: bool,
    /// `--test-held-limits`: the pool and the writer get one frozen timer (`FrozenTimer`), so that no hook limit, call
    /// limit, turn limit or wait of the queue comes by real time, and a test of the server does not depend on the
    /// speed of the machine.
    pub held_limits: bool,
    /// The timer of the limits of the pool and of the writer, for a test that runs `serve_until` in its own process
    /// and moves the timer. It wins over `held_limits`.
    pub timer: Option<Arc<dyn HookTimer>>,
    /// `--test-hold-job-ends`: each job run stops after its call ended and its place was given back, before the end
    /// of its row (`Jobs::hold_ends_for_tests`); the `info` event `job_end_held` says so, and a line on stdin (or its
    /// end) lets the runs go on.
    pub hold_job_ends: bool,
    /// `--test-hold-after-guards`: after a line `arm` on stdin (the `info` event `guards_armed`), the next user's write
    /// whose guards ran waits after its guards and before the writer (`Database::hold_after_guards_for_tests`); the
    /// `info` event `guards_held` says so. Each other line lets the oldest held write go on, and the end of stdin lets
    /// each go on.
    pub hold_after_guards: bool,
    /// `--test-panic-at-stop`: at the stop signal, the main thread panics, as a defect of the stop would.
    pub panic_at_stop: bool,
    /// `--test-acme-root <path>`: the PEM roots of the ACME client, in place of the system roots (plan 1e-8, ruling 27).
    pub acme_root: Option<PathBuf>,
    /// `--test-without-rust-package <name>`: the binary behaves as if it lacked this Rust package (the test of
    /// `package_unavailable`).
    pub without_rust: Vec<String>,
    /// `--test-hold-seed`: a seed run of the control op `seed.run` logs `seed_run_held` after it took the lock of the run,
    /// and waits for a line on stdin (the test of `seed_running`).
    pub hold_seed: bool,
    /// `--test-listen-limit <n>`: the package listeners get a throttle of class L of their own with the limit `n`
    /// (`Throttle::with_rule`), so that a test reaches the limit with a few connections (mail-1a, Task 8).
    pub listen_limit: Option<u32>,
    /// The parts of the JS listener service that a test in the process reads (the auth throttle and the counts); the
    /// start fills it (plan 3c-2, Task 6).
    pub listeners: Option<Arc<listener_service::ListenerProbe>>,
}

#[cfg(feature = "test-support")]
impl std::fmt::Debug for TestSeams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestSeams")
            .field("hold_start", &self.hold_start)
            .field("kill_writer", &self.kill_writer)
            .field("hold_yjs_append", &self.hold_yjs_append)
            .field("held_limits", &self.held_limits)
            .field("timer", &self.timer.is_some())
            .field("hold_job_ends", &self.hold_job_ends)
            .field("hold_after_guards", &self.hold_after_guards)
            .field("panic_at_stop", &self.panic_at_stop)
            .field("acme_root", &self.acme_root)
            .field("without_rust", &self.without_rust)
            .field("hold_seed", &self.hold_seed)
            .field("listen_limit", &self.listen_limit)
            .field("listeners", &self.listeners.is_some())
            .finish()
    }
}

/// The web build of `serve` of the app in `app` (the web app and the server code of each package, into `out`), with the
/// React Compiler cache in `cache`. `server_fields_modules` is the text that `server/ferrobase-fields.ts` of each package
/// must have when its server code imports it, by package (no text: no check). The server code is built here, in the order of the base set,
/// so that a prebuilt build and a build of `serve` load the same packages in the same order. Each warning of the build is
/// one log line at `warn` and does not stop anything;
/// React Compiler gives at most one warning `react_compiler_restart` for a build, whose text tells the operator to
/// restart the server. A cache that the build refuses (`cache_dir_invalid`: a file at its place, or a place inside the
/// app's sources) does not stop the server: it is one log line at `warn` with the code and the reason, and the build
/// runs with no cache. The build refuses it before it writes anything. What React Compiler did is one log line at
/// `info`. `env` holds the public values of the build: [`public_env`] of the layers of the start (never the whole
/// environment of the process).
async fn build_web(
    app: &App,
    server_fields_modules: std::collections::BTreeMap<String, String>,
    out: &Path,
    minify: bool,
    source_maps: SourceMaps,
    cache: PathBuf,
    env: ferrobase_build::BuildEnv,
) -> anyhow::Result<()> {
    let app_argument = app.dir.to_string_lossy().into_owned();
    let (server, _) = backend::build_server_bundle(app, &server_fields_modules, &app_argument).await;
    // The client code gets the schema version of this server as a define: its `hello` sends it, and the server closes a
    // client of another version (protocol 7). A prebuilt directory (`ferrobase build`) has none: the build does not know
    // the manager roles of the server that will serve it.
    let schema_version =
        backend::schema_version_of(app).with_context(|| format!("the schema version of {} was not computed", app.dir.display()))?;
    let watch = ferrobase_build::CompileWatch::default();
    backend::set_watch_packages(&watch, app);
    let app = &app.dir;
    let server = server.with_context(|| format!("the web build of {} failed", app.display()))?;
    let mut options = BuildOptions {
        watch,
        minify,
        source_maps,
        env,
        server_fields_modules,
        app_argument,
        cache: Some(cache),
        server_bundle: Some(server),
        schema_version: Some(schema_version),
        ..Default::default()
    };
    let output = match ferrobase_build::build_web(app, out, &options).await {
        Err(error @ ferrobase_build::BuildError::CacheDir { .. }) => {
            // The text log format quotes and escapes each text field (`log_format.rs`).
            tracing::warn!(code = %error.code(), reason = %error, "the React Compiler cache is not used: the build runs with no cache");
            options.cache = None;
            ferrobase_build::build_web(app, out, &options).await
        }
        result => result,
    }
    .with_context(|| format!("the web build of {} failed", app.display()))?;
    for warning in output.warnings {
        tracing::warn!(diagnostic = %warning, code = %warning.code, "web build warning");
    }
    let report = &output.react_compiler;
    tracing::info!(
        state = %report.state,
        compiled_files = report.compiled_files,
        skipped_functions = report.skipped_functions,
        failed_files = report.failed_files,
        cache_hits = report.cache_hits,
        cache_misses = report.cache_misses,
        "react compiler"
    );
    Ok(())
}

/// True when the build failed because server code imports a field module that is not current (also when the web
/// bundle failed too).
fn needs_fields_module(error: &anyhow::Error) -> bool {
    fn stale(error: &ferrobase_build::BuildError) -> bool {
        match error {
            ferrobase_build::BuildError::ServerFieldsStale { .. } => true,
            ferrobase_build::BuildError::WebAndServer { server, .. } => stale(server),
            _ => false,
        }
    }
    error.chain().filter_map(|cause| cause.downcast_ref::<ferrobase_build::BuildError>()).any(stale)
}

/// Takes an exclusive lock on `<data>/lock`, so that a second server cannot run on the same data
/// directory: two writers would make two change feeds of one database, and the second start would
/// clear the web files of the first. The OS drops the lock when the process ends, also on a crash.
///
/// It also refuses a data directory whose restore was cut in the middle of its switch (the marker of
/// [`ferrobase_data::restore_marker`]), so that the message comes before any other work of the command. This is a second
/// check: the gate that no command can skip is `Database::open`, which refuses the same marker. Only the restore command
/// itself goes past this one (`lock_data_dir_checked(data, false)`).
pub(crate) fn lock_data_dir(data: &Path) -> anyhow::Result<DataDirLock> {
    lock_data_dir_checked(data, true)
}

/// The lock of a data directory from [`lock_data_dir`]: an exclusive flock(2) of `<data>/lock`, which its drop unlocks
/// before the close ([`ferrobase_log::spawn::FileLock`] says why a close alone is not sufficient).
#[derive(Debug)]
pub(crate) struct DataDirLock {
    #[cfg_attr(not(test), expect(dead_code, reason = "a guard: only its drop uses it; a test reads it to copy the descriptor"))]
    file: ferrobase_log::spawn::FileLock,
}

/// [`lock_data_dir`], with the check of the marker of a cut restore as a choice.
pub(crate) fn lock_data_dir_checked(data: &Path, refuse_cut_restore: bool) -> anyhow::Result<DataDirLock> {
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
    // Some commands that take this lock never run the check of the data directory (`secure_data_dir`, which sets the
    // same umask): the files that they make (an offline grant, a migration, `data new-id` and `reindex`, the direct path
    // of `seed`) must be for this user only, or the next start finds them open to others, closes them and warns.
    nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(0o077));
    // The modes are also explicit, so that the lock and the directory do not depend on the line above.
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(data)
        .with_context(|| format!("cannot create the data directory {}", data.display()))?;
    let path = data.join("lock");
    let file = std::fs::OpenOptions::new()
        .mode(0o600)
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            let message =
                format!("the data directory {} is in use by another ferrobase server (it holds {})", data.display(), path.display());
            return Err(StartRefusal::new("data_dir_locked", message).into());
        }
        Err(std::fs::TryLockError::Error(error)) => {
            return Err(anyhow::Error::new(error).context(format!("cannot lock {}", path.display())));
        }
    }
    // Before the check of the marker: its refusal drops the lock, and the drop unlocks.
    let lock = DataDirLock { file: ferrobase_log::spawn::FileLock::held(file) };
    // After the lock: a restore that runs holds it, and its marker is then not a fault.
    if let Some(cut) = ferrobase_data::restore_marker::cut_restore(data).filter(|_| refuse_cut_restore) {
        bail!(
            "a restore of the data directory {} was cut in the middle of its switch, so its database may be missing or old: run \
             `{}` again to finish it (the marker is {})",
            data.display(),
            cut.rerun_command(),
            data.join(ferrobase_data::restore_marker::RESTORE_MARKER).display()
        );
    }
    Ok(lock)
}

/// A build output, verified and loaded: the web files to serve, the build id, and the server bundle.
pub(crate) struct LoadedBuild {
    /// The files of `files` of the manifest, ready to serve. The server bundle is not among them.
    pub(crate) site: Arc<StaticSite>,
    /// The build id of the manifest.
    pub(crate) build_id: String,
    /// The client build id of the manifest: the id that the pages of `site` name in their meta tag and that the hub
    /// compares with the `build` of a web `hello`.
    pub(crate) client_build_id: String,
    /// The server bundle (the entry module of each package, its chunks and their maps), which the pool of `serve` runs.
    pub(crate) server: Bundle,
}

/// Reads the file `path` of the server bundle in `dir` as text, and checks it against its entry in `files`: the
/// file can change between `read_manifest` and this read.
fn read_server_file(
    dir: &Path,
    path: &str,
    files: &std::collections::BTreeMap<String, ferrobase_build::FileEntry>,
) -> anyhow::Result<String> {
    let entry = files.get(path).with_context(|| format!("build.json names {path} and does not list it"))?;
    let bytes =
        std::fs::read(path.split('/').fold(dir.to_path_buf(), |p, part| p.join(part))).with_context(|| format!("cannot read {path}"))?;
    let sha256: String = sha2::Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    if bytes.len() as u64 != entry.bytes || sha256 != entry.sha256 {
        bail!("{path} changed while the server started: it does not match build.json");
    }
    String::from_utf8(bytes).with_context(|| format!("{path} is not UTF-8 text"))
}

/// The server bundle of a verified build: the entry module of each package and the chunks, with their maps, and the set of
/// `app`. The packages of the build must be the packages of `app` that have server code, at the same versions and in the
/// same order: a build made for another set of packages would load code that the app does not name, or leave one out
/// (plan 4a-2, ruling 14), and a build of another version of a package is the code of that version.
fn read_server_bundle(
    dir: &Path,
    manifest: &ferrobase_build::BuildManifest,
    expected: &[(String, String)],
    access: ferrobase_data::PackageAccess,
    grants: ferrobase_data::PackageGrants,
) -> anyhow::Result<Bundle> {
    let built: Vec<(String, String)> =
        manifest.server.packages.iter().map(|package| (package.name.clone(), package.version.clone())).collect();
    if built != expected {
        let list = |packages: &[(String, String)]| {
            packages.iter().map(|(name, version)| format!("{name}@{version}")).collect::<Vec<_>>().join(", ")
        };
        bail!(
            "the build has the server code of the packages [{}], and the app has server code in the packages [{}], at these versions and in this order: build the app again",
            list(&built),
            list(expected)
        );
    }
    let read = |name: &str, map: &str| -> anyhow::Result<ferrobase_js::BundleModule> {
        Ok(ferrobase_js::BundleModule {
            name: name.to_string(),
            code: read_server_file(dir, name, &manifest.server.files)?,
            map: Some(read_server_file(dir, map, &manifest.server.files)?),
        })
    };
    let mut modules = Vec::new();
    let mut packages = Vec::new();
    for package in &manifest.server.packages {
        modules.push(read(&package.entry, &package.map)?);
        let name = ferrobase_data::PackageName::parse(&package.name)
            .with_context(|| format!("build.json names the package \"{}\", which is not a package name", package.name))?;
        packages.push(ferrobase_js::BundlePackage { package: name, entry: package.entry.clone() });
    }
    for chunk in &manifest.server.modules {
        modules.push(read(&chunk.file, &chunk.map)?);
    }
    let mut step_modules = std::collections::BTreeMap::new();
    for step in &manifest.server.step_modules {
        step_modules.insert(step.key.clone(), read_server_file(dir, &step.file, &manifest.server.files)?);
    }
    // `load_build` sets the route memory from the manifests of the app.
    let route_memory = std::collections::BTreeMap::new();
    Ok(Bundle {
        modules,
        packages,
        access,
        grants,
        build_id: manifest.build_id.clone(),
        // The identity of the build, not of this load: the server agrees with the client that it serves (ruling 11).
        build: manifest.build.clone(),
        step_modules,
        route_memory,
    })
}

/// Verifies the build output in `dir` against its `build.json`, loads its web files for serving, with the headers of
/// the HTML answers (auth spec 11.2: the policy holds the hash of each inline script of the index), and reads its server
/// bundle for the packages of `app` (see [`read_server_bundle`]).
async fn load_build(dir: &Path, settings: &AuthSettings, app: &App) -> anyhow::Result<LoadedBuild> {
    let dir = dir.to_path_buf();
    let settings = settings.clone();
    let expected = backend::server_package_versions(app);
    let access = backend::access_of(app)?;
    let grants = app.grants();
    let route_memory = app.route_memory();
    let package_connect: Vec<static_files::PackageConnect> = app
        .packages
        .iter()
        .map(|package| static_files::PackageConnect {
            package: package.name.to_string(),
            origins: package.manifest.csp.connect_src.clone(),
        })
        .collect();
    ferrobase_log::spawn_blocking(move || {
        let refused = || format!("the build in {} cannot be served", dir.display());
        let manifest = ferrobase_build::read_manifest(&dir).with_context(refused)?;
        let mut site = StaticSite::load(&dir, &manifest).with_context(refused)?;
        let headers = static_files::html_headers(&settings, site.script_hashes(), &package_connect)
            .map_err(|error| anyhow::anyhow!(error.message))?;
        site.set_html_headers(headers);
        let mut server = read_server_bundle(&dir, &manifest, &expected, access, grants).with_context(refused)?;
        server.route_memory = route_memory;
        Ok(LoadedBuild { site: Arc::new(site), build_id: manifest.build_id, client_build_id: manifest.client_build_id, server })
    })
    .await
    .context("the build was not loaded")?
}

/// The `updates` of the ready line: for each platform that `serve` released at start, its fingerprint and the update id
/// and bundle id of the current release of its line. After a release rollback that is the release that the operator
/// chose, not the bundle that this start built (a serve release never moves `current`). A release whose line the load
/// does not find (the index did not read after the release) has no entry: it is one `ERROR` line, the start goes on,
/// and the OTA requests are 503 until a load succeeds (review of Task 15, item 5).
fn ready_updates(
    service: &ota::OtaService,
    native: &NativeServe,
    released: &[ota::StartUpdate],
) -> serde_json::Map<String, serde_json::Value> {
    let channel = native.channel.clone().unwrap_or_else(ota::Channel::production);
    let mut updates = serde_json::Map::new();
    for update in released {
        let Some((update_id, bundle_id)) = service.current(&channel, update.platform, &update.fingerprint) else {
            tracing::error!(
                channel = channel.as_str(),
                platform = %update.platform,
                fingerprint = %update.fingerprint,
                "the update store has no line {} {} {} after its release at start: the ready line has no update of {}, and no update is offered until the store loads",
                channel.as_str(),
                update.platform,
                update.fingerprint,
                update.platform
            );
            continue;
        };
        updates.insert(
            update.platform.as_str().to_string(),
            serde_json::json!({"fingerprint": update.fingerprint, "updateId": update_id, "bundleId": bundle_id}),
        );
    }
    updates
}

/// Builds the app of `app_dir`, opens and migrates its database in `data`, and serves it on
/// 127.0.0.1:`port` (0 for a free port) until the process ends. When it is ready it prints one JSON
/// line to stdout: `{"event":"ready","url":...,"seq":...,"buildId":...,"updates":{...}}` (`updates`: for each platform
/// that `settings.native` released at start, `{"fingerprint","updateId","bundleId"}` of the current release of its
/// line; no `updates` with no native flag and no line in the store, which then does not reserve `/ota/v1`: final
/// review, S10). SIGTERM and SIGINT, from the first step of the start on, stop it in order: the database closes (its
/// mark of an open database goes), and the result is `Ok`.
///
/// With `prebuilt` (a directory made by `ferrobase build`), nothing is built into it: the directory is
/// verified against its `build.json` (see `ferrobase_build::read_manifest`), its web files are served as they
/// are, its server bundle is read, and the server writes nothing there. The schema still comes from
/// `app_dir`. Without it, the web app and the server bundle are built into `<data>/build` and loaded from
/// there, and the React Compiler cache is `<data>/cache` (the next start reads it; a cache that the build refuses is
/// one warning, and the build runs with no cache). The pool of the server code (`ferrobase_js::Pool`) loads the server
/// bundle before the database opens; a client batch runs its guards and hooks on it.
///
/// When the engine keeps more runtimes aside than its bound in the counts of this start (`EngineCounts::full`, spec
/// section 7.4), `serve` makes the same orderly stop and returns an error, so that the process ends with a failure status and its
/// supervisor starts it again.
///
/// The order at start: make the data directory private and check its ACL; take the data-directory lock; load the
/// start-time settings of auth and the master key; evaluate the schemas (core and packages); build the web app
/// and the server bundle; build or read the native bundles of `settings.native` and release them
/// ([`ota::release_at_start`]); load the update store; load the server bundle into the pool; open the database; run
/// the pending migrations of core and the packages (one transaction); make the private tables and the triggers of auth
/// and set its guard (`ferrobase_auth::schema::install`); compare the tables with the schema, with the auth triggers
/// skipped; open the auth service; bind the control socket; listen. Everything that can fail without the database runs
/// before the migrations, so that such a failure leaves the database as it was.
///
/// # Errors
///
/// A data directory that another server holds, an app that fails to build or load, a web build that
/// fails (each before any migration runs), a migration that fails or is refused (the database is then
/// unchanged), tables that do not match the schema, or a port that cannot be bound. Nothing is printed
/// to stdout then.
///
/// The web build has no source maps. With `source_maps`, the maps are in the output and served at
/// `/assets/*.map`: they hold the source text of every bundled client module, so that text becomes public.
/// `source_maps` has no meaning with `prebuilt` (the directory has the maps that its manifest lists).
///
/// `settings.retention` sets how long the database keeps tombstones and write keys; `settings.sync` sets the
/// connection limits and the allowed origins of the sync server.
pub async fn serve(
    app_dir: &Path,
    data: &Path,
    port: u16,
    source_maps: bool,
    prebuilt: Option<&Path>,
    settings: Settings,
) -> anyhow::Result<()> {
    let engine_counts = ferrobase_js::EngineCounts::new();
    serve_with(Serve { app_dir, data, port, source_maps, prebuilt, settings, auth: AuthServe::product(), engine_counts }).await
}

/// [`serve`] for the client tests (the binary `ferrobase-test`, plan Task 16 of 1c): the clock of auth and of the hub is
/// the wall clock plus an offset, and `POST /api/auth/_test/clock` moves it. Never in the binary `ferrobase`.
///
/// With `provider` (plan Task 35), the provider requests of auth also reach the plain HTTP origin of that test
/// provider, and the provider signs its ID tokens on the server's clock. `port` and `source_maps` are the values that
/// `serve_settings::read` gives, as for `serve`.
///
/// # Errors
///
/// As [`serve`].
#[cfg(feature = "test-support")]
pub async fn serve_for_tests(
    app_dir: &Path,
    data: &Path,
    port: u16,
    source_maps: bool,
    settings: Settings,
    provider: Option<&ferrobase_auth::test_provider::TestProvider>,
) -> anyhow::Result<()> {
    let clock = ferrobase_auth::test_support::ShiftedClock::default();
    let timer: Arc<dyn Timer> = Arc::new(ferrobase_sync::time::WallTimer(clock.clone()));
    if let Some(provider) = provider {
        provider.use_clock(Arc::new(clock.clone()));
    }
    let provider_http = provider.map(|provider| provider.http(timer.clone()));
    let opened = Box::new(move |auth: &Auth| {
        if let Some(http) = provider_http {
            auth.set_provider_http(http);
        }
    });
    let api = Box::new(move |state: HttpState| ferrobase_auth::http::api_with_clock(state, clock));
    let auth = AuthServe { timer, api, opened };
    let engine_counts = ferrobase_js::EngineCounts::new();
    serve_with(Serve { app_dir, data, port, source_maps, prebuilt: None, settings, auth, engine_counts }).await
}

/// [`serve`] with its parts: the signals of the process stop it, the ready line goes to stdout, and the counts of the
/// start past their bound stop it with an error.
async fn serve_with(serve: Serve<'_>) -> anyhow::Result<()> {
    // Before the start opens the database: a signal during the start is an orderly stop too (spec section 8.10).
    let stop = stop_signal().context("cannot catch SIGTERM and SIGINT")?;
    let ready = |line: &serde_json::Value| -> anyhow::Result<()> {
        print!("{}", build_command::json_line(line));
        std::io::stdout().flush()?;
        Ok(())
    };
    serve_until(serve, Ends { stop, ready: Box::new(ready) }).await
}

/// What `serve` serves: the arguments of [`serve`].
pub struct Serve<'a> {
    /// The app directory.
    pub app_dir: &'a Path,
    /// The data directory.
    pub data: &'a Path,
    /// The port on 127.0.0.1; 0 for a free one.
    pub port: u16,
    /// Whether the web build has source maps that are served.
    pub source_maps: bool,
    /// A directory of `ferrobase build` to serve in place of a build.
    pub prebuilt: Option<&'a Path>,
    /// The settings with a default.
    pub settings: Settings,
    /// The parts of auth that differ between the binaries.
    pub auth: AuthServe,
    /// The engine counts of this start (ruling 6 of plan 9-0): each pool of the start (each generation and each seed
    /// pool) counts its abandoned threads and kept runtimes here, and `serve_until` stops in order when they pass their
    /// bound (`EngineCounts::full`). It is the one value that does both, so the stop and the counts cannot differ.
    pub engine_counts: Arc<ferrobase_js::EngineCounts>,
}

/// The parts of auth of `serve` that differ between the binaries (1c): the clock and the waits of auth and the hub,
/// the router of `/api/`, and a step after the auth service opens.
pub struct AuthServe {
    /// The clock and the waits of auth and the hub.
    pub timer: Arc<dyn Timer>,
    /// The router of `/api/` for the state of the auth service.
    pub api: Box<dyn FnOnce(HttpState) -> axum::Router + Send>,
    /// Runs once when the auth service opened.
    pub opened: Box<dyn FnOnce(&Auth) + Send>,
}

impl AuthServe {
    /// The parts of the binary `ferrobase`: the system timer, the routes of `ferrobase_auth::http::api_without_rest`
    /// (the route `/api/{*rest}` is in the router of the routes of the packages), nothing at the open.
    #[must_use]
    pub fn product() -> AuthServe {
        AuthServe::product_on(Arc::new(ferrobase_sync::time::SystemTimer))
    }

    /// [`AuthServe::product`] on `timer`: `test-server` gives the shifted clock that `/_test/clock` moves (plan
    /// test-e2e, Task 5b), so the expiry of sessions, tokens and links follows it.
    #[must_use]
    pub fn product_on(timer: Arc<dyn Timer>) -> AuthServe {
        AuthServe { timer, api: Box::new(ferrobase_auth::http::api_without_rest), opened: Box::new(|_| ()) }
    }
}

/// The ends of `serve_until`, and what it calls when it is ready. The other end, the kept runtimes past their bound,
/// is `EngineCounts::full` of `Serve::engine_counts`.
pub struct Ends<S> {
    /// The signals (SIGTERM, SIGINT): an orderly stop, and the result `Ok`.
    pub stop: S,
    /// Gets the ready line (`{"event":"ready","url":...,"seq":...,"buildId":...}`) when the server listens.
    pub ready: Ready,
}

/// What `serve_until` calls with its ready line when the server listens.
pub type Ready = Box<dyn FnOnce(&serde_json::Value) -> anyhow::Result<()> + Send>;

/// [`serve`] with its ends: the server runs until `ends.stop` (an orderly stop, `Ok`) or `EngineCounts::full` of
/// `serve.engine_counts` (the same orderly stop, then an error that names `kept_runtimes_full`) resolves, from the
/// first step of the start on.
///
/// # Errors
///
/// As [`serve`], and the stop at the kept runtimes.
pub async fn serve_until<S>(serve: Serve<'_>, ends: Ends<S>) -> anyhow::Result<()>
where
    S: Future<Output = &'static str>,
{
    let Serve { app_dir, data, port, source_maps, prebuilt, settings, auth, engine_counts } = serve;
    #[cfg(feature = "test-support")]
    let panic_at_stop = settings.test.panic_at_stop;
    let Ends { stop, ready } = ends;
    let kept = engine_counts.clone().full();
    tokio::pin!(stop);
    tokio::pin!(kept);
    // The signals that `main` caught at its first step (review 7 of 3a, item 7), else the signals from here on: the
    // default action of SIGHUP ends the process. A SIGHUP before or during the start is kept, and its reload runs after
    // the start.
    let early = EARLY_HANGUPS.lock().unwrap_or_else(PoisonError::into_inner).take();
    let mut hangups = match early {
        Some(hangups) => hangups,
        None => Hangups::new().context("cannot catch SIGHUP")?,
    };
    let spec =
        InstanceSpec { app_dir, data, prebuilt, source_maps, settings, auth, engine_counts, embedding: Embedding::Standalone { port } };
    let Opened { mut instance, ready: line } = tokio::select! {
        opened = Instance::open(spec) => opened?,
        signal = &mut stop => {
            // The start future is dropped here, and with it the database: its drop is the orderly stop of the
            // writer. A blocking step of the start (a migration) ends first: the signal is seen at the next wait.
            tracing::info!(event = "stopping", signal, "a signal stops the server during its start");
            return Ok(());
        }
        () = &mut kept => {
            // As for a signal: the dropped start future is the orderly stop.
            tracing::info!(event = "stopping", "the engine kept too many runtimes; the server stops during its start");
            bail!("kept_runtimes_full: the engine kept more runtimes than its bound; the server stopped in order");
        }
    };
    if let Err(error) = ready(&line) {
        instance.drop_unclosed();
        return Err(error);
    }
    let Some(serving) = instance.take_serving() else {
        instance.drop_unclosed();
        bail!("a standalone instance has its listeners");
    };
    // A writer that dies takes no more writes: the server stops, so that its supervisor starts it again (part 1 fixes,
    // M3).
    let writer_end = instance.writer_end();
    // The end of any listener ends the server, as the loopback listener alone did.
    let mut served = futures_util::future::select_all(serving.servers);
    tokio::pin!(writer_end);
    let kept_full = loop {
        tokio::select! {
            (served, _, _) = &mut served => {
                instance.drop_unclosed();
                served?;
                return Ok(());
            }
            signal = &mut stop => {
                tracing::info!(event = "stopping", signal, "a signal stops the server");
                #[cfg(feature = "test-support")]
                assert!(!panic_at_stop, "a test panic at the stop (--test-panic-at-stop)");
                break false;
            }
            () = &mut kept => {
                tracing::info!(event = "stopping", "the engine kept too many runtimes; the server stops");
                break true;
            }
            end = &mut writer_end => {
                // The writer cannot remove the mark of an open database: the next start gives the database a new id,
                // and each client takes new snapshots (spec 8.10, W5). `Closed` here has no orderly stop behind it
                // either.
                tracing::error!(event = "stopping", writer = %end, "writer_died: the writer of the database ended; the server stops");
                instance.drop_unclosed();
                bail!("writer_died: the writer of the database ended ({end}); the server stopped");
            }
            // Files mode of TLS reads its two files again; ACME mode has nothing to read.
            () = hangups.next() => instance.reload(),
        }
    };
    // The listeners stop when the close drops them, before the lock of the data directory is released.
    instance.close_holding(ferrobase_sync::server::CLOSE_GOING_AWAY, served).await?;
    if kept_full {
        bail!("kept_runtimes_full: the engine kept more runtimes than its bound; the server stopped in order");
    }
    Ok(())
}

/// What the start of `serve` made: the lock of the data directory (held until the process ends), the open database,
/// the hub, the web files, the bound listener and the pool of the server code.
struct Started {
    /// The log delivery of `serve`. It comes first, so that it drops (and stops) before the lock is released.
    log: Option<log_service::LogGuard>,
    lock: DataDirLock,
    database: Arc<Database>,
    /// The live generation (ruling 16 of plan 4c): the pool, the routes and the inputs that each request reads.
    live: Arc<live::Live>,
    /// The package operations of `serve` (plan 4c, Task 12); `test-server` has none.
    operations: Option<Arc<operation::live::Operations>>,
    /// The job runner: its drop stops it, before the database closes.
    jobs: Arc<Jobs>,
    /// The after runner (ruling 8 of g88): its drop stops it, before the database closes.
    after: Arc<Jobs>,
    /// Stops the Yjs writer when the open of the instance fails after the start.
    unfinished: backend::UnfinishedStart,
    /// The cell of the changes of `users`: the close waits for its worker before the database closes.
    user_changes: Arc<ferrobase_auth::UserChanges>,
    /// The scheduler of the cron: its drop stops it, before the job runner. `None` for a backend that starts none (a seed
    /// run); `serve` always has one.
    cron: Option<Arc<Cron>>,
    hub: Arc<Hub>,
    /// The web files; a reload replaces them.
    site: Arc<static_files::Site>,
    /// The HTTP listener on 127.0.0.1; `None` for a supervised instance, which binds no socket, and for `Listen::Bound`,
    /// whose caller holds its listener.
    listener: Option<tokio::net::TcpListener>,
    seq: u64,
    build_id: String,
    /// The reload on `SIGHUP` (spec 7.6).
    reloader: Arc<reload::Reloader>,
    /// The update store, when the server serves updates (`ota_reserved`).
    ota: Option<Arc<ota::OtaService>>,
    /// The `updates` of the ready line (`ready_updates`), when the server serves updates.
    updates: Option<serde_json::Map<String, serde_json::Value>>,
    /// The seed when this start seeded (`test-server` of an app that a package seeds), for the `seed` of the ready line.
    seed: Option<seed_snapshot::SeedReady>,
    /// The auth service of the database (1c): the hub checks each `hello` token with it.
    auth: Arc<Auth>,
    /// The files service: the file routes and the hourly trim use it.
    files: Arc<ferrobase_data::files::Files>,
    /// The mail service (capture file or SMTP sender): kept for the stop in order, after the mail queue of auth.
    mailer: Arc<mail_service::MailService>,
    /// The push service: kept for the stop in order, with the mail service. It has no task to end.
    push: Arc<push_service::PushService>,
    /// The convert service: the one of the process, kept for the stop.
    convert: Arc<ferrobase_convert::service::Convert>,
    /// The thumbnail work of the instance, which the file routes use.
    thumbs: Arc<thumbs_http::ThumbWork>,
    /// The org gate of the backend (ruling 24 of plan mail-2), which the Rust packages of the start hold; the test
    /// routes of `test-support` hold it too.
    convert_background: ferrobase_convert::service::BackgroundGate,
    /// The task of the backup schedule; it ends first at the stop. The service itself is held by the ops of the control
    /// socket (the auth service), so a `backup.now` of the CLI reaches it.
    backup: Option<backup_service::BackupGuard>,
    /// The control socket (1c spec 26.2): the CLI changes users and settings through it while the server runs.
    control: backend::Control,
    /// The TLS service and its listeners, when `tls.mode` is on (plan 1e-8).
    tls: Option<tls_service::TlsStarted>,
    /// The Rust packages that run: their routers, and their services, which end before the pool, the jobs and the database.
    /// An operation stops one of them (ruling 7 of plan 4c).
    rust: Arc<rust_runtime::RustRunning>,
    /// The port of each bound listener of a Rust package and of each JS listener, by full name (`fbtest.greet`,
    /// `notes.hello`), for the ready line. The sockets of a Rust package are held by the package, which ends them with its
    /// services; the sockets of the JS listeners by `js_listeners`.
    listeners: std::collections::BTreeMap<String, u16>,
    /// The JS listeners (plan 3c-2): they stop after the sync sockets and before the Rust packages.
    js_listeners: listener_service::JsListeners,
    /// The call service that the hub has: the v1 data API uses the same one.
    calls: Arc<dyn ferrobase_sync::calls::Calls>,
    /// What the start read of the settings, for the operator read of the settings.
    config: Arc<config_view::ConfigSnapshot>,
}

/// The `SIGHUP` signals that the first step of `main` catches (`catch_hangups`), for `serve_until` or for
/// `ignore_hangups`.
static EARLY_HANGUPS: Mutex<Option<Hangups>> = Mutex::new(None);

/// Catches `SIGHUP` from now on: the default action of the signal (the end of the process) never runs after this
/// call. `main` calls it as its first step, before it reads the arguments and sets up the log (review 7 of 3a, item 7):
/// a signal that comes before `serve` is ready is kept, and its reload runs after the ready line; another command
/// logs and ignores it (`ignore_hangups`). It must run inside the tokio runtime that later runs the command.
///
/// # Errors
///
/// The handler of the signal could not be installed.
pub fn catch_hangups() -> std::io::Result<()> {
    let hangups = Hangups::new()?;
    *EARLY_HANGUPS.lock().unwrap_or_else(PoisonError::into_inner) = Some(hangups);
    Ok(())
}

/// For a command that does not reload: each `SIGHUP` that `catch_hangups` caught is ignored with one `info` line.
pub async fn ignore_hangups() {
    let Some(mut hangups) = EARLY_HANGUPS.lock().unwrap_or_else(PoisonError::into_inner).take() else { return };
    loop {
        hangups.next().await;
        tracing::info!(event = "sighup_ignored", "SIGHUP is ignored: only serve reloads");
    }
}

/// The `SIGHUP` signals from its creation on. On a system with no Unix signals there are none.
struct Hangups {
    #[cfg(unix)]
    signals: tokio::signal::unix::Signal,
}

impl Hangups {
    fn new() -> std::io::Result<Hangups> {
        #[cfg(unix)]
        {
            Ok(Hangups { signals: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())? })
        }
        #[cfg(not(unix))]
        {
            Ok(Hangups {})
        }
    }

    /// The next `SIGHUP`; it never resolves when no more can come.
    async fn next(&mut self) {
        #[cfg(unix)]
        if self.signals.recv().await.is_some() {
            return;
        }
        std::future::pending::<()>().await;
    }
}

/// The timer of the limits of the pool and of the writer of a backend, for `serve`, `dev` and `seed`: the real
/// clock, or with the feature `test-support` the timer of the test seams (one frozen timer for `--test-held-limits`).
#[cfg_attr(not(feature = "test-support"), expect(unused_variables, reason = "only the test seams read the settings"))]
pub(crate) fn hook_timer(settings: &Settings) -> Arc<dyn HookTimer> {
    #[cfg(feature = "test-support")]
    match (&settings.test.timer, settings.test.held_limits) {
        (Some(timer), _) => return timer.clone(),
        (None, true) => return Arc::new(ferrobase_data::FrozenTimer::new()),
        (None, false) => {}
    }
    Arc::new(SystemTimer)
}

/// The throttle of the new connections of the package listeners of `serve` (mail-1a, ruling 9): class L of the auth
/// throttle. With the feature `test-support`, the seam `--test-listen-limit <n>` gives a throttle of its own, on the timer
/// of auth, with the limit `n` for class L, so that a test reaches the limit with a few connections.
#[cfg_attr(not(feature = "test-support"), expect(unused_variables, reason = "only the test seams read the settings"))]
fn listen_throttle_of(auth: &Arc<Auth>, settings: &Settings, inputs: &AuthInputs) -> Arc<dyn ferrobase_listen::ConnThrottle> {
    #[cfg(feature = "test-support")]
    if let Some(limit) = settings.test.listen_limit {
        let throttle = ferrobase_auth::throttle::Throttle::new(&inputs.settings, inputs.timer.clone())
            .with_rule(ferrobase_auth::throttle::LimitClass::L, limit);
        return Arc::new(listen_throttle::AuthConnThrottle::new(Arc::new(throttle)));
    }
    Arc::new(listen_throttle::AuthConnThrottle::new(auth.throttle().clone()))
}

/// Ends the TLS service of a start that failed after it started (mail-1a, ruling 14): its tasks end and its store closes
/// before the start returns its error. The line `tls_ended` says so.
async fn end_tls(tls: Option<tls_service::TlsStarted>) {
    if let Some(started) = tls {
        started.guard.end().await;
        tracing::info!(event = "tls_ended", "tls_ended: the start failed, and the TLS service ended");
    }
}

/// The Rust packages that this binary holds, for a start of `serve` or `dev`: with the feature `test-support`, without the
/// packages that the seam `--test-without-rust-package` names.
#[cfg_attr(not(feature = "test-support"), expect(unused_variables, reason = "only the test seams read the settings"))]
pub(crate) fn rust_packages_of(settings: &Settings) -> anyhow::Result<ferrobase_packages::rust_package::RustPackages> {
    #[cfg_attr(not(feature = "test-support"), expect(unused_mut, reason = "only the test seams remove a package"))]
    let mut rust = rust_packages::compiled_in()?;
    #[cfg(feature = "test-support")]
    for name in &settings.test.without_rust {
        rust = rust.without(name);
    }
    Ok(rust)
}

/// What [`start`] gets from `serve_until` beside the settings.
struct StartParts {
    /// The clock and the waits of auth and the hub.
    auth_timer: Arc<dyn Timer>,
    /// The engine counts of the start: each pool of the start gets them.
    counts: Arc<ferrobase_js::EngineCounts>,
    /// The keys that an admin write must not change in an org of a shard (`Auth::supervise`, plan 9-1, ruling 3).
    /// `None` for a standalone start.
    held: Option<std::collections::BTreeSet<String>>,
    /// The supervisor of an org of a shard (plan 9-1, ruling 22); `None` for a standalone start, whose packages send
    /// their events to no one.
    supervisor: Option<Arc<dyn ferrobase_packages::Supervisor>>,
    /// The one convert service of the shard, for an org of a shard; `None` for a standalone start, which makes its own
    /// from `settings.convert`.
    convert: Option<Arc<ferrobase_convert::service::Convert>>,
}

/// The HTTP port of a start (plan test-e2e, ruling 1a).
#[derive(Debug, Clone, Copy)]
pub(crate) enum Listen {
    /// `serve`: the start binds 127.0.0.1 and this port (0 for a free one).
    Bind(u16),
    /// `test-server`: the caller has bound 127.0.0.1 and this port and serves it. Each check is the one of `Bind`; the
    /// start binds no HTTP socket.
    Bound(u16),
    /// A supervised instance: no HTTP port.
    None,
}

impl Listen {
    /// The port of the checks: the one of `Bind` or `Bound`; `None` for a supervised instance.
    fn port(self) -> Option<u16> {
        match self {
            Listen::Bind(port) | Listen::Bound(port) => Some(port),
            Listen::None => None,
        }
    }
}

/// The start of `serve`, up to the bound listener: the build, the database, the migrations, the dev users. With
/// `Listen::None` (a supervised instance), it binds no socket: `tls.mode` on or a bind in `listeners.bind` (which only the
/// supervisor can give) refuses the start, a JS listener of the bundle refuses it with `listener_in_shard`, and each
/// listener of an active Rust package gets a channel source that the listener socket of the shard feeds (plan 9-1,
/// rulings 19 and 20). With `Listen::Bound` it is the start of `Listen::Bind` with no HTTP listener.
async fn start(
    app_dir: &Path,
    data: &Path,
    listen: Listen,
    source_maps: bool,
    prebuilt: Option<&Path>,
    mut settings: Settings,
    parts: StartParts,
) -> anyhow::Result<Started> {
    let port = listen.port();
    let StartParts { auth_timer, counts, held, supervisor, convert: shard_convert } = parts;
    let timer = hook_timer(&settings);
    // The one convert service of the process; a worker is this binary again (`convert-worker`). Each backend, each live
    // operation and the test route share it. An org of a shard takes the one of the shard; a standalone start makes its
    // own. No other path of a start starts one.
    let convert = match shard_convert {
        Some(convert) => convert,
        None => Arc::new(convert_settings::service_of(settings.convert)?),
    };
    // The one thumbnail work of this instance: the thumbnail route and server code share its limits.
    let thumbs = Arc::new(thumbs_http::ThumbWork::new());
    check_data_dir(data, settings.allow_acl)?;
    // First, before anything reads or writes the data directory; held until the process ends.
    let lock = lock_data_dir(data)?;
    tracing::info!(data = %data.display(), "data directory locked");
    let mut registry = settings.registry_or_default()?;
    // Before the keys of the packages: the plan of a live operation resolves the settings of its new set on a copy of it.
    let base_registry = registry.clone();
    let rust = rust_packages_of(&settings)?;
    // The caller's layers (`serve` read them to check its own keys), else the start reads them now.
    let layers_of_caller = settings.layers.is_some();
    let layers = match settings.layers.take() {
        Some(layers) => layers,
        None => serve_settings::layers(data, Some(app_dir), prebuilt, &settings.auth)?,
    };
    // Auth takes the layers; the settings of the packages are read after the app loads (ruling 12).
    let mut package_layers = layers.clone();
    let started_at = auth_timer.now_ms();
    let mut auth_inputs = auth_start(data, layers, &registry, auth_timer, &mut settings.sync.allowed_origins)?;
    // Each pool of this start, of an operation and of a seed run gets these from the server code settings.
    settings.server_code.public_url = Some(auth_inputs.settings.public_url.clone());
    settings.server_code.development = settings.harness.is_some();
    // Only the harness of `test-server` holds the throttles (plan test-e2e, Task 5c); `serve` and `dev` count them.
    if let Some(harness) = &settings.harness {
        auth_inputs.throttles = harness.throttles;
    }
    // A bad backup key, or an S3 target with a schedule and no key, stops the start before the long steps. `test-server`
    // has no backup service.
    if settings.harness.is_none() {
        settings.backup.start_key(auth_inputs.env())?;
    }
    // After `secure_data_dir` (in `check_data_dir`: the file gets its mode from the umask 077 and a private `db/`), and
    // synchronous, as the migrations: the start holds the lock. Each line from here on is in the log database; the lines
    // above are on stderr only. Declared after `lock`, so it drops first: the writer ends before the lock is released.
    let mut log = settings.delivery.take().map(log_service::LogGuard::new);
    if let Some(log) = &log {
        if let Some(config) = settings.log.database() {
            log.delivery().open_database(data, config).map_err(anyhow::Error::new)?;
            tracing::info!(event = "log_database_open", level = %config.level, "the log database is open");
        }
        // One hook for the process: it writes a panic to the default dispatch of the thread that panics (plan 9-1,
        // ruling 17), which is the subscriber of `serve`, or the dispatch of the org while the work of an org runs.
        ferrobase_log::sentry::install_panic_hook();
    }
    // A mail value that the sender refuses stops the start here, not at the first send.
    let public_host = auth_inputs.settings.public_url.host_str().unwrap_or("localhost").to_owned();
    // The checks of the stored values again, now with the host of the SMTP config. Settings that the caller did not read
    // from these layers stay as they are.
    let dropped = stored_settings::fall_back_core(&mut package_layers, &registry, data, Some(&public_host));
    if layers_of_caller && dropped.keys().any(|key| key.starts_with("mail.")) {
        settings.mail = mail_settings::MailSettings::resolve(&package_layers, &registry)?;
    }
    if settings.mail.transport == mail_settings::MailTransport::Smtp {
        settings.mail.smtp_config(&public_host)?;
    }
    // The operator packages that `_packages` names (a read-only open, before any write) load with the base set (rulings 4
    // and 36 of plan 4c): a local operator directory that is gone stops the start with `package_source_gone`.
    let operator = seed_run::off_the_workers(|| operation::record::operator_rows(data))?;
    // Ruling 19 of plan 4g: before the first write and before the app loads, each tarball that `_package_lock` names and
    // the store lacks (a restore to a new machine) is fetched, and the module tree and the links of the npm packages are made
    // again. A failure stops the start with nothing written to the database.
    let npm_settings =
        || npm_source::settings_of(data, &package_layers, &registry, auth_inputs.env(), settings.server_code.fetch_allow_cidr.clone());
    let refilled = npm_source::refill_store(data, app_dir, npm_settings).await?;
    if !refilled.fetched.is_empty() {
        tracing::info!(count = refilled.fetched.len(), "npm_store_refilled: the store had no entry of {}", refilled.fetched.join(", "));
    }
    // The manager roles go into the core rules, so the schema version changes with them (1c spec 5.1).
    let roles = crate::core_package::ManagerRoles::of(&auth_inputs.settings);
    let app = App::load_in(app_dir, data, &roles, rust.clone(), &operator).await?;
    // Rulings 8, 9, 20 and 28 of plan 4c: the refusals of the set of packages on a read-only open (a refused start writes
    // nothing), then the marks of the operations of a process that died and the removal of the build directories that no
    // operation holds. `test-server` starts on a new directory and has none of these.
    let base_set_change = match settings.harness {
        Some(_) => None,
        None => {
            let allow = operation::base_set::Allow {
                downgrade: settings.allow_downgrade.iter().cloned().collect(),
                uninstall: settings.allow_uninstall.iter().cloned().collect(),
            };
            seed_run::off_the_workers(|| operation::base_set::at_start(data, &app, &allow))?
        }
    };
    // Before the database opens: two paths that overlap are a fault of the set of packages, not of the data.
    rust_runtime::check_paths(&app)?;
    // The checks of the binds run here, before the database opens and before a migration runs; the sockets bind after the
    // backend is open, when the state of each package is known.
    let requested_binds = listener_settings::resolve(&package_layers, &registry)?;
    // A supervised instance binds no TCP or TLS socket (ruling 20 of plan 9-1). `tls.*` and `listeners.bind` are keys of
    // the shard: a file of the org that names one was refused with `shard_level_key`, so a value here is one that the
    // supervisor gave, which it must not.
    if port.is_none() {
        if settings.tls.on() {
            return Err(StartRefusal::new(
                "invalid_config",
                "the supervisor gives tls.mode on, and an org of a shard starts no TLS service",
            )
            .into());
        }
        if let Some(bind) = requested_binds.first() {
            let message = format!("the supervisor gives listeners.bind {}, and an org of a shard binds no socket", bind.full());
            return Err(StartRefusal::new("invalid_config", message).into());
        }
    }
    // No conflict with the HTTP port of a supervised instance: it has none, and 0 is a free port.
    let http_port = port.unwrap_or(0);
    listener_settings::check_binds(&app, &requested_binds, http_port, &settings.tls)?;
    let base_set = reload::base_set_of(&app);
    let setting_keys = reload::setting_keys_of(&app);
    stored_settings::settle_packages(&mut package_layers, &registry, data, &app.packages)?;
    let package_settings = package_settings::resolve_package_settings(&app.packages, &package_layers, &mut registry)?;
    for warning in &package_settings.warnings {
        tracing::warn!(code = warning.code, "{}: {}", warning.code, warning.message);
    }
    auth_inputs.add_package_keys(package_settings.secret_keys, package_settings.restart_keys);
    let package_config = package_settings.config;
    // A directory that does not verify stops the start before anything is built: no fallback to a build. It loads after
    // the app: the bundle of the build must have the packages of the app (plan 4a-2, ruling 14).
    // An org of a shard opens only a build of its own set (plan 9-1, ruling 2b): the inputs that `ferrobase build --data`
    // wrote into `build.json` must be those of the set and the layers of the org now (`prebuilt_mismatch`).
    if let (Some(dir), Some(_)) = (prebuilt, &supervisor) {
        let public_env = public_env(&package_layers);
        let beside = prebuilt_inputs::Beside { manager_roles: &auth_inputs.settings.manager_roles, public_env: &public_env, data };
        seed_run::off_the_workers(|| prebuilt_inputs::check(dir, &app, &beside))?;
    }
    let prebuilt_build = match prebuilt {
        Some(dir) => Some(load_build(dir, &auth_inputs.settings, &app).await?),
        None => None,
    };
    // The mail templates of the app (plan 1e-3, ruling 5): a bad one stops the start here, before the long builds and
    // before the database opens; the message names the file and the line.
    let templates = backend::load_templates(&app)?;
    // Before the build: the server code that it bundles imports the field references (spec 6.9).
    let types = prebuilt.is_none().then(|| types_command::write_types_for_serve(&app));
    let (loaded, source) = match (prebuilt_build, prebuilt) {
        (Some(loaded), Some(dir)) => (loaded, format!("prebuilt {}", dir.display())),
        _ => {
            // The build output and the React Compiler cache are inside the data directory, which the lock holds. Only
            // the web build reads and writes `cache`: the database is in `db`.
            let build = data.join("build");
            // The reload builds of a server that did not stop in order (a kill) stay here: the lock says that no process uses
            // them, and the build refuses a directory that holds them.
            match std::fs::remove_dir_all(build.join("reloads")) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).context("cannot remove the reload builds of an earlier server"),
            }
            let maps = if source_maps { SourceMaps::Served } else { SourceMaps::None };
            let fields_modules = types_command::fields_modules(&app)?;
            let built = build_web(&app, fields_modules, &build, false, maps, data.join("cache"), public_env(&package_layers)).await;
            if let Some(types_command::ServeTypes::NotWritten(error)) = &types {
                let command = types_command::types_command_line(&app.dir);
                if let Err(build_error) = built {
                    if needs_fields_module(&build_error) {
                        bail!(
                            "the generated types of the server code could not be written ({error:#}), and the server code imports a ferrobase-fields.ts of a package, which is not current. Run `{command}` on a copy of the app that can be written, or serve a build of it with --prebuilt <dir>"
                        );
                    }
                    return Err(build_error);
                }
                // The same state passes `build` with a warning: the build did not need the files.
                tracing::warn!("the generated types of the server code could not be written ({error:#}); run `{command}`");
            } else {
                built?;
            }
            (load_build(&build, &auth_inputs.settings, &app).await?, "built now".to_string())
        }
    };
    let LoadedBuild { site, build_id, client_build_id, server } = loaded;
    // The build id of a prebuilt directory is text of its `build.json`, and the source names the directory. The text log
    // format quotes and escapes each text field (`log_format.rs`): an escape here again would double each backslash.
    tracing::info!(%build_id, files = site.len(), %source, "web files ready");
    let code_bytes: usize = server.modules.iter().map(|module| module.code.len()).sum();
    // Shared with the op `seed.run`, which seeds with the inputs of this start.
    let inputs = Arc::new(BackendInputs::of_build(app, server, templates, package_config.clone())?);
    // The help values of the packages (ruling 28): read from the settings of this start, not from a build, so a prebuilt
    // directory gets them too (ruling 36).
    let help_values = Arc::new(help_values::help_values_for(&inputs.app, &package_config).await);
    // `test-server` is the only start that sets `seed_on_start` (ruling 20): an empty data directory gets the snapshot of the
    // environment before the pool and the backend start. Its directory is one that the harness just made, so the answer for
    // a directory with data (an in-place run on the first backend) is never `Some` here.
    let seeded = settings.seed_on_start.as_ref().filter(|_| seed_snapshot::has_seed(&inputs.app));
    // Plan test-e2e, ruling 7: at each open of the test server (its start and each reset) the shifted clock goes to the
    // start of the seed clock, so that it agrees with the rows of the snapshot; with no seed, or with `seed.clock = now`,
    // to the real time. Nothing of this open has read the clock yet: the pool, the writer, the files and the jobs start
    // below (F22).
    if let Some(harness) = &settings.harness {
        let start = seeded.filter(|on| !on.real_time).map(|on| on.start_ms);
        harness.clock.set(start.unwrap_or_else(|| ferrobase_data::Clock::now_ms(&ferrobase_data::SystemClock)));
    }
    let mut seed = None;
    if let Some(on) = seeded {
        let started = seed_snapshot::seed_at_start(&inputs, data, on, &auth_inputs, &settings.server_code, &counts, &timer).await?;
        seed = Some(seed_snapshot::SeedReady::of_start(on, started)?);
    }
    let schema_version = backend::schema_version_of(&inputs.app).context("the schema version was not computed")?;
    // Before the database opens and before a migration runs: a bundle that fails to load stops the start here.
    log_server_code_settings(&settings.server_code);
    let pool_settings = inputs.app.pool_settings(settings.server_code.pool(), package_config, &counts)?;
    let pool = backend::start_pool(inputs.bundle.clone(), inputs.app.schema.clone(), pool_settings, timer.clone())
        .await
        .with_context(|| format!("the server code of {} failed to load", inputs.app.dir.display()))?;
    tracing::info!(%build_id, code_bytes, "server code loaded");
    // The second check of the binds (plan 3c-2, ruling 7): the JS listeners are known now that the bundle loaded. It runs
    // before the database opens, so a bad bind of a JS name changes nothing.
    let js_defined = pool.registrations().listeners.clone();
    // An org of a shard serves no JS listener (plan 9-1, ruling 20): the shard has no door to it, so its open is refused
    // here, before the database opens, and nothing of the org's data changes.
    if port.is_none() && !js_defined.is_empty() {
        let names = js_defined.keys().map(String::as_str).collect::<Vec<_>>().join(", ");
        let message =
            format!("the app defines the JS listeners {names}, and an org of a shard serves no JS listener; it needs its own serve");
        return Err(StartRefusal::new("listener_in_shard", message).into());
    }
    listener_settings::check_js_binds(&inputs.app, &requested_binds, http_port, &settings.tls, &js_defined)?;
    // The change of the base set (rulings 8, 9 and 15 of plan 4c): one `base_set` operation of actor `start`, with its backup,
    // before the backend opens. Its pool is the pool of the start, which runs the data steps.
    if let Some(change) = &base_set_change {
        let run = operation::base_set::StartRun {
            data,
            app: &inputs.app,
            pool: pool.clone(),
            auth: &auth_inputs,
            files: &settings.files,
            step_limit: settings.server_code.migration_step_limit,
        };
        seed_run::off_the_workers(|| operation::base_set::run_at_start(change, &run))?;
    }
    // The native bundles of `--native` and `--prebuilt-native`: built (or read), imported and released, after the web
    // build and before the backend opens. After the change of the base set (M6 of the final review of 4c), as an operation
    // releases inside its hold after the commit: a failed change stops the start before a bundle of its schema is
    // released, so the update store never holds a bundle of a schema that the database does not have. A failed build
    // stops the start, as a failed web build does; a store that is damaged does not (`release_at_start`).
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs());
    let native = &settings.native;
    let (server_entries, client_packages) = (backend::server_entries_of(&inputs.app), inputs.app.client_packages());
    let package_imports = inputs.app.package_imports();
    // The identity of the bundle that server code runs: `App.build` for a build at start, the `build` of `build.json`
    // for `--prebuilt`. So the native client, the web client and the server code of one start agree (ruling 11).
    let build_identity = inputs.bundle.build.clone();
    let build_inputs = ota::NativeBuildInputs {
        data,
        server_entries: &server_entries,
        client_packages: &client_packages,
        package_imports: &package_imports,
        build_identity: &build_identity,
        schema_version: &schema_version,
    };
    let released = ota::release_at_start(&inputs.app.dir, build_inputs, native, now).await?;
    // The update store. One bad OTA file must not stop the web app and sync (review of Task 14, item 2): a store that
    // does not load, or a line that does not verify, offers no update, with an `ERROR` line.
    let plain_js = if native.allow_plain_js { ota::PlainJs::Allow } else { ota::PlainJs::Refuse };
    let ota_service = ota::OtaService::load(data, plain_js);
    // Final review of 5c, S10: `/ota/v1` is reserved only for a server that serves updates.
    let ota = ota_reserved(native, &ota_service).then_some(ota_service);
    let updates = ota.as_ref().map(|service| ready_updates(service, native, &released));

    // The live generation (ruling 16 of plan 4c), before the backend: the job runner and the scheduler read its pool. The
    // facts that the backend gives (the ledger, the Rust packages) come in the full generation after the start. The pool of
    // the start serves generation 0: its id (the pool of an operation gets the number of its generation). Each id also has
    // the random id of this start, so two starts in one process do not give two pools one id (plan 9-0, Task 4).
    let start_id = live::start_id()?;
    pool.set_id(live::Live::pool_id_of(start_id, 0));
    let live = live::Live::new(
        live::Generation {
            pool: pool.clone(),
            inputs: inputs.clone(),
            rust_routes: rust_runtime::RustRoutes::default(),
            states: Vec::new(),
            schema_version: schema_version.clone(),
            build_id: build_id.clone(),
            client_build_id: client_build_id.clone(),
            ledger: Vec::new(),
            base_set: base_set.clone(),
            setting_keys: setting_keys.clone(),
            operator: operator.clone(),
            number: 0,
            reloaded: false,
            // The database is not open yet: the full generation below reads the generation of its writer.
            write_stamp: 0,
            handle: tokio::runtime::Handle::current(),
            help_values: help_values.clone(),
        },
        start_id,
    );
    let operation_timer = timer.clone();
    // The start sequence of `dev` (the backend of spec 15 of part 5d), with the hold of a test between its steps. `serve`
    // checks the generation of each `hello`; `test-server` does not (spec 18).
    let mut opened = backend::open_backend_checking(&inputs, data, &settings, pool, timer, settings.harness.is_none())
        .map_err(StartFailure::into_error)?;
    opened.source = Some(live.pool_source());
    let seeded = opened.seeded;
    #[cfg(feature = "test-support")]
    if settings.test.hold_start {
        tracing::info!("the start waits for a line on stdin (--test-hold-start)");
        let mut line = String::new();
        // A failed read or the end of stdin also ends the wait.
        let _ = tokio::io::AsyncBufReadExt::read_line(&mut tokio::io::BufReader::new(tokio::io::stdin()), &mut line).await;
    }
    let reload_settings = auth_inputs.settings.clone();
    // The migrations and the sweeps of files block this worker on purpose: a signal is seen only after them, so the lock of
    // the data directory (held by this future) is never let go while a step still writes. `spawn_blocking` would let a
    // signal drop the lock while its thread still migrates.
    // `serve` makes the set before a pending migration; `test-server` (a harness) makes none.
    let pre_migration = settings
        .harness
        .is_none()
        .then(|| backend::PreMigration { root: data.join("backups").join("pre-migration"), keep: backend::PRE_MIGRATION_KEEP });
    // `test-server` always captures its push (plan 1e-7, ruling 7): a `push.*` value of its settings, from the env or a file,
    // is not used here, so a test server never sends a push out of the machine.
    let capture_only = push_settings::PushSettings::default();
    let push_settings = if settings.harness.is_some() { &capture_only } else { &settings.push };
    let backend::Backend {
        hub,
        database,
        pool: _,
        jobs,
        after,
        cron,
        schema_version: version,
        ledger,
        seq,
        auth,
        files,
        mail: mailer,
        push,
        // `serve` holds the one convert service of the process itself (`convert`).
        convert: _,
        convert_background,
        // `serve` holds the one thumbnail work of the instance itself (`thumbs`).
        thumbs: _,
        rust: _,
        js_listeners: _,
        rust_functions,
        rust_channels,
        yjs_triggers,
        started_packages,
        channels,
        // `serve` builds its call service below, on the live generation.
        calls: _,
        user_changes,
    } = backend::finish_backend(
        opened,
        &inputs,
        &auth_inputs,
        &backend::ServiceSettings {
            files: &settings.files,
            mail: &settings.mail,
            push: push_settings,
            convert: &convert,
            thumbs: &thumbs,
            keep_mail: test_server::mail_kept(&settings),
        },
        pre_migration.as_ref(),
    )
    .map_err(StartFailure::into_error)?;
    // Each later step can fail, or a signal can give up the start: then the writer of the hub stops with no error line.
    let unfinished = backend::UnfinishedStart::new(hub.clone());
    // Before the control socket binds and before the router serves: no admin write of an org of a shard changes a key of
    // the shard or of its supervisor, and no setup token exists (plan 9-1, ruling 3).
    if let Some(held) = held {
        auth.supervise(held);
    }
    // The client of this start was built with the schema version of the migration files of the app (ruling 22); the hub
    // gives the one of the ledger. After the migrations they are one value; a difference (a ledger with rows of another
    // set) would refuse each client of this build with 4005, so the start stops (review of Task 9, I3).
    if version != schema_version {
        bail!(
            "schema_version_mismatch: the migration ledger of the database gives the schema version {version}, and the migration files of the app give {schema_version}: the ledger has rows that the app does not have, or lacks rows that it has; restore the data directory of this app, or use a new one"
        );
    }
    // The hub runs the guards and hooks of a write on the pool of the current generation (fact C30).
    let server_code: Arc<dyn ferrobase_data::ServerCode> = Arc::new(live::LiveCode(Arc::downgrade(&live)));
    hub.attach_server_code(server_code.clone());
    // After each replacement of the live generation (a reload, a grant change, an operation), the writer gets the audit
    // entries of its pool (registry `ferrobase.audit`), with the number of the generation as the stamp: the writer ignores an
    // install that an operation made old. The task ends with the live value. No `live.replace` runs before this line (the
    // first is the write stamp below, and the reload and the operations start later), so the watch misses no change.
    let live_pool: ferrobase_js::audit::CurrentPool = {
        let live = Arc::downgrade(&live);
        Arc::new(move || {
            let current = live.upgrade()?.current();
            Some((current.number, current.pool.clone()))
        })
    };
    ferrobase_js::audit::follow(live_pool, live.replaced(), Arc::downgrade(&database))
        .map_err(|error| anyhow::anyhow!("the follower of the audit entries did not start: {}", error.message))?;
    // The seat check of a write with no session of its own follows the live generation too: it replaces the pool of
    // `finish_backend`.
    seat_code::attach_live(&database, server_code.clone(), &live);
    // The JS offboard hooks of a user delete follow the live generation too (plan offboard, F11).
    auth.set_offboard(Arc::new(offboard::InstanceOffboard::new(inputs.app.rust.clone(), started_packages.clone(), server_code.clone())));
    // A `call` frame runs a function of the live generation, with the limits of a route call (spec 2d section 8.2).
    let calls_pool: calls_service::PoolSource = {
        let live = Arc::downgrade(&live);
        Arc::new(move || live.upgrade().map(|live| live.current().pool.clone()))
    };
    // A `chsub` reads the channels of the live generation, and a function rule runs on its pool as a route call (plan 2d-2,
    // ruling 4). A swap changes what a new `chsub` finds, and its `close_stale` (or `close_generation_sparing`) ends each open
    // subscription whose channel changed or is gone, with `channel_changed` (ruling AF). The channels of the active Rust
    // packages come after those of the generation (Task 8).
    hub.attach_channels(Arc::new(
        channel_service::LiveChannels::new(
            calls_pool.clone(),
            Arc::new(ferrobase_auth::AuthAuthenticator::new(auth.clone())),
            &settings.server_code.routes(),
        )
        .with_rust(rust_channels.clone())
        .with_code(server_code.clone()),
    ));
    // The v1 data API calls the same functions (plan remote-cli-1, Task 13): one call service for the socket and HTTP.
    let calls: Arc<dyn ferrobase_sync::calls::Calls> = Arc::new(
        calls_service::LiveCalls::new(
            calls_pool,
            Arc::new(ferrobase_auth::AuthAuthenticator::new(auth.clone())),
            &settings.server_code.routes(),
        )
        .with_rust(rust_functions.clone())
        .with_code(server_code),
    );
    hub.attach_calls(calls.clone());
    // A web client sends the client build id of its page: the hub refuses a page of another build with 4005.
    hub.set_generation(version.clone(), client_build_id.clone());
    // A native client sends the update id of its bundle: the hub refuses an update that the store holds on a line whose
    // current update is another (ruling 18 of plan 4c), by the index that the update service loaded.
    if let Some(service) = &ota {
        hub.attach_build_check(Arc::new(ota::ServeBuildCheck(service.clone())));
    }
    if settings.files.s3_keys_unused {
        tracing::warn!(
            event = "files_s3_keys_unused",
            "files_s3_keys_unused: a files.s3.* key is set and files.store is local; the key has no effect"
        );
    }
    if settings.backup.s3_keys_unused {
        tracing::warn!(
            event = "backup_s3_keys_unused",
            "backup_s3_keys_unused: a backup.s3.* key is set and backup.target is local; the key has no effect"
        );
    }
    if settings.tls.keys_unused {
        tracing::warn!(event = "tls_keys_unused", "tls_keys_unused: a tls.* key is set and tls.mode is off; the key has no effect");
    }
    // Synchronous, as the steps above: the start holds the lock of the data directory.
    mail_service::warn_at_start(&settings.mail, &public_host, &auth);
    if settings.harness.is_none() {
        push_service::warn_at_start(&settings.push, &public_host, &auth);
    }
    // The DSN is a secret: it is read when the auth service is open. Synchronous, as the steps above.
    if let Some(log) = &mut log {
        let watch = log_service::start_sentry(log.delivery(), &auth, &settings.log);
        log.keep_watch(watch);
    }
    // The control socket (1c spec 26.2), under the lock and before the HTTP listener: the CLI changes users and settings
    // through it while the server runs.
    // The ops of the backup and push services are set before the socket starts: the set of ops is fixed at the start. `dev`
    // and `test-server` have no backup service.
    let open_backup = |backup: &backup_settings::BackupSettings| {
        let (database, files) = (database.clone(), files.clone());
        backup_service::BackupService::open(backup, data, database, files, &auth, auth_inputs.env(), Some(version.clone()))
    };
    let backup_open = match settings.harness.is_none() {
        true => {
            let s3 = |backup: &backup_settings::BackupSettings| matches!(backup.target, backup_settings::BackupTargetChoice::S3(_));
            let mut opened = open_backup(&settings.backup);
            // A stored value never stops a start. First, a failed S3 target takes the stored `backup.*` values out, and the
            // start goes on with the target of the deployment. No line of these has the text of the error.
            if let Err(error) = &opened
                && s3(&settings.backup)
                && stored_settings::drop_after_probe(&mut package_layers, &registry, backup_service::open_failure_kind(error))
            {
                settings.backup = backup_settings::BackupSettings::resolve(&package_layers, &registry, data)?;
                opened = open_backup(&settings.backup);
            }
            Some(match opened {
                Ok(service) => service,
                // The target is the deployment's, and the S3 secret is a stored one: the start runs no scheduled backup.
                Err(error)
                    if s3(&settings.backup)
                        && auth.secrets().deployment_source(backup_settings::S3_SECRET_KEY).is_none()
                        && auth.operator_secret_keys().is_ok_and(|keys| keys.contains(backup_settings::S3_SECRET_KEY)) =>
                {
                    let cause = backup_service::open_failure_kind(&error);
                    stored_settings::reject_stored_secret(&mut package_layers, backup_settings::S3_SECRET_KEY, cause);
                    let (database, files) = (database.clone(), files.clone());
                    let version = Some(version.clone());
                    backup_service::BackupService::without_stored_secret(
                        &settings.backup,
                        data,
                        database,
                        files,
                        auth_inputs.env(),
                        version,
                    )?
                }
                Err(error) => return Err(error),
            })
        }
        false => None,
    };
    // After the last drop of a stored value, so that the settings screen shows what the start uses.
    let config = Arc::new(config_view::ConfigSnapshot {
        layers: package_layers.clone(),
        registry: registry.clone(),
        data: data.to_path_buf(),
        auth: auth_inputs.settings.clone(),
        packages: inputs.app.packages.clone(),
        started_at,
        // No request has written yet: these are the secrets that the start read.
        stored_secrets: auth.operator_secret_keys()?,
    });
    // Each set names the schema version of the current generation (fact C30): an operation changes it.
    if let Some(service) = &backup_open {
        let current = Arc::downgrade(&live);
        service.set_schema_source(Arc::new(move || current.upgrade().map(|live| live.current().schema_version.clone())));
    }
    // The Rust packages start after the backend and before the ops: the op `package.list` has their states when it is set.
    // A package that is active and does not start stops the start of the server (`package_start_failed`).
    // The sockets of the listeners bind here: the state of a package needs its secrets, which the backend has opened. They
    // are not blocking, and the packages take them in `start`.
    let states = rust_runtime::package_states(&inputs.app, &package_layers, &registry, &auth)?;
    // The clock of the files and of the TLS service: the system clock, or the shifted clock of `ferrobase test-server`.
    let clock: Arc<dyn ferrobase_data::Clock> = match &settings.harness {
        Some(harness) => harness.clock.clone(),
        None => Arc::new(ferrobase_data::SystemClock),
    };
    // A write of a data handle runs on the pool of the live generation and names the writer generation of that pool, as a
    // write of the hub does (`LiveCode`): the writer refuses it when an operation installed another generation since. The
    // first generation was made before the database opened, so it gets the writer's generation now, before a package's
    // `start` can write.
    live.replace(Arc::new(live.current().with_write_stamp(database.write_generation())));
    let code_of_live = live::pinned_code_of(&live);
    // The TLS service starts before the listeners of the packages bind and before the packages start (mail-1a, ruling 14):
    // a listener with a TLS mode needs its resolver, and it serves the static names of the active packages too. A failure
    // stops the start before the ready line, with the message of the error. Each later failure of the start ends it.
    // A stored name of a package that is not active (removed or inactive) is not served (mail-1a final review).
    let static_names = rust_runtime::static_tls_names(&inputs.app, &inputs.package_config, &states);
    let active: Vec<String> =
        states.iter().filter(|state| state.state == rust_runtime::Activity::Active).map(|state| state.package.clone()).collect();
    let tls = tls_service::start_tls(&settings.tls, &static_names, &active, &auth, clock.clone(), acme_roots(&settings)?).await?;
    let conn_throttle = listen_throttle_of(&auth, &settings, &auth_inputs);
    let packages_started = async {
        // `test-server` binds each JS listener that no value names on 127.0.0.1 with a free port (plan 3c-2, ruling 5;
        // spec 8.13); `serve` binds only the values. A supervised instance binds no socket and has no JS listener: a bundle
        // with one was refused before the database opened (plan 9-1, ruling 20).
        let binds = if settings.js_listener_defaults && port.is_some() {
            listener_settings::with_defaults(&requested_binds, &js_defined)
        } else {
            requested_binds.clone()
        };
        let listener_binds = listener_settings::bind(&inputs.app, &binds, &states, http_port, &settings.tls, &js_defined)?;
        // The JS listeners (plan 3c-2, ruling 22): the caps of `listeners.*`, class L of the same throttle as the Rust
        // listeners, and class T of the auth throttle for `ctx.authenticate`.
        let listener_auth = Arc::new(listener_service::AuthListenerAuth::new(
            Arc::new(ferrobase_auth::AuthAuthenticator::new(auth.clone())),
            auth.throttle().clone(),
        ));
        let js_listeners = listener_service::JsListeners::start(
            listener_binds.js,
            listener_service::CodeSource::live(&live),
            listener_auth,
            conn_throttle.clone(),
            &settings.server_code.listeners,
            clock,
        )
        .map_err(|error| anyhow::anyhow!("listener_bind: the JS listeners cannot serve their sockets: {error}"))?;
        #[cfg(feature = "test-support")]
        if let Some(probe) = &settings.test.listeners {
            probe.fill(auth.throttle().clone(), js_listeners.handle());
        }
        // The Rust packages reach the pool of the current generation, not the pool of the start (row 55 of the pre-flight).
        let pool_of_live = live.weak_pool_source();
        let running = rust_runtime::start_rust_packages(rust_runtime::RustStart {
            app: &inputs.app,
            layers: &package_layers,
            registry: &registry,
            auth: &auth,
            database: &database,
            pool: pool_of_live,
            config: &inputs.package_config,
            secrets: Arc::new(package_secrets::AuthPackageSecrets::new(&auth, &inputs.app)),
            listeners: listener_binds.sockets,
            code: code_of_live,
            files: Some(files.clone()),
            tls: tls.as_ref().map(|started| started.tls.clone()),
            // The one push service of the backend (fact A9): a package's send is in the budget of server code.
            push: Some(push.clone() as Arc<dyn ferrobase_js::push::AppPush>),
            throttle: conn_throttle,
            functions: rust_functions,
            channels: rust_channels,
            started: started_packages,
            publisher: channels.clone(),
            convert: convert.clone(),
            convert_background: convert_background.clone(),
            supervised: supervisor.clone(),
            yjs: rust_runtime::RustYjs {
                service: Some(yjs_service::service_of(&hub, &database, yjs_triggers.clone())),
                triggers: yjs_triggers.clone(),
            },
        })
        .await?;
        anyhow::Ok((Arc::new(running), listener_binds.ports, js_listeners))
    }
    .await;
    let (rust_running, listener_ports, js_listeners) = match packages_started {
        Ok(started) => started,
        Err(error) => {
            end_tls(tls).await;
            return Err(error);
        }
    };
    // The full first generation: the ledger, the routes and the states of the start.
    live.replace(Arc::new(live::Generation {
        pool: live.current().pool.clone(),
        inputs: inputs.clone(),
        rust_routes: rust_running.routes.clone(),
        states: rust_running.states.clone(),
        schema_version: version.clone(),
        build_id: build_id.clone(),
        client_build_id,
        ledger,
        base_set,
        setting_keys,
        operator,
        number: 0,
        reloaded: false,
        // An operation of the start (a `base_set` change) can have installed a generation of the writer already.
        write_stamp: database.write_generation(),
        handle: tokio::runtime::Handle::current(),
        help_values,
    }));
    // The start-up scan of `finish_backend` ran before the Rust packages started: their triggers are on now.
    if !seeded {
        hub.enqueue_pending_triggers();
    }
    // A later generation (a reload, an operation) can add the first after-append trigger of a field, and the documents
    // that have appends already get its job (spec 2d section 15.3). The watch starts here: the start itself enqueued them
    // (`finish_backend`). The task ends with the live value.
    let mut replaced = live.replaced();
    let triggered = Arc::downgrade(&hub);
    drop(ferrobase_spawn::spawn(async move {
        while replaced.changed().await.is_ok() {
            let Some(hub) = triggered.upgrade() else { break };
            // A fixed handler runs a document that failed before.
            hub.forget_trigger_runs();
            hub.enqueue_pending_triggers();
        }
    }));
    let site = Arc::new(static_files::Site::new(site));
    // The one-run mutex of the seed runs, the operations and the reloads (ruling 2 of plan 4c).
    let one_run = server_ops::OneRun::new();
    // A step after this point can still fail (ops, control socket, HTTP bind): the started packages then stop in order
    // (ruling 17) before the pool and the database go.
    let after_packages = async {
        let packages =
            server_ops::PackageList { database: database.clone(), states: rust_running.states.clone(), live: Some(Arc::downgrade(&live)) };
        let setup = server_ops::SeedSetup::new(
            inputs.clone(),
            package_layers.clone(),
            registry.clone(),
            settings.server_code.clone(),
            counts.clone(),
        );
        #[cfg(feature = "test-support")]
        let setup = setup.with_hold(settings.test.hold_seed);
        let handles = seed_run::LiveHandles {
            database: database.clone(),
            auth: auth.clone(),
            files: files.clone(),
            mail: mailer.clone(),
            push: push.clone(),
            convert: convert.clone(),
            thumbs: thumbs.clone(),
            jobs: jobs.clone(),
            after: after.clone(),
            timer: live.current().pool.hook_timer(),
        };
        let current: server_ops::SeedSource = {
            let live = Arc::downgrade(&live);
            Arc::new(move || {
                let current = live.upgrade()?.current();
                Some(server_ops::SeedGeneration { inputs: current.inputs.clone(), number: current.number, reloaded: current.reloaded })
            })
        };
        let seed = Arc::new(server_ops::LiveSeed::with_source(setup, &handles, current, one_run.clone()));
        // The platforms of the `--prebuilt-native` directories (their `native.json`): an operation does not build them.
        let prebuilt_platforms = {
            let dirs = settings.native.prebuilt.clone();
            ferrobase_log::spawn_blocking(move || ota::prebuilt_platforms(&dirs))
                .await
                .context("the platforms of the prebuilt native directories were not read")?
        };
        // `test-server` runs no package operation (ruling 27 of plan 4c); `serve --prebuilt` refuses each one.
        let operations = settings.harness.is_none().then(|| {
            operation::live::Operations::new(operation::live::OperationsParts {
                live: Arc::downgrade(&live),
                data: data.to_path_buf(),
                app_dir: app_dir.to_path_buf(),
                one_run: one_run.clone(),
                hub: Arc::downgrade(&hub),
                site: Arc::downgrade(&site),
                database: Arc::downgrade(&database),
                auth: Arc::downgrade(&auth),
                files: Arc::downgrade(&files),
                mail: Arc::downgrade(&mailer),
                push: Arc::downgrade(&push),
                convert: Arc::downgrade(&convert),
                thumbs: thumbs.clone(),
                jobs: Arc::downgrade(&jobs),
                after: Arc::downgrade(&after),
                cron: cron.as_ref().map(Arc::downgrade),
                rust: Arc::downgrade(&rust_running),
                channels: channels.clone(),
                yjs_triggers: yjs_triggers.clone(),
                dir: operation::steps::DirSettings {
                    server_code: settings.server_code.clone(),
                    counts: counts.clone(),
                    files: settings.files.clone(),
                    timer: operation_timer.clone(),
                    layers: package_layers.clone(),
                    registry: base_registry.clone(),
                    auth: auth_inputs.settings.clone(),
                    env_values: auth_inputs.env().clone(),
                    // `Operations` gives each plan the receiver of its own stop.
                    stop: None,
                },
                rust_packages: rust.clone(),
                source_maps,
                prebuilt: prebuilt.is_some(),
                // An org of a shard has a supervisor (plan 9-1, ruling 2c).
                supervised: supervisor.is_some(),
                native: settings.native.clone(),
                prebuilt_platforms: prebuilt_platforms.clone(),
                ota: ota.clone(),
            })
        });
        server_ops::ServerOps {
            backup: backup_open.clone(),
            push: Some(push.clone()),
            packages: Some(packages),
            seed: Some(seed),
            operations: operations.clone(),
        }
        .install(&auth)?;
        let backup = backup_open.map(|service| backup_service::start_schedule(&service, database.clock()));
        let control = backend::start_control(auth.clone(), data).await?;
        let listener = match listen {
            Listen::Bind(port) => Some(
                tokio::net::TcpListener::bind(("127.0.0.1", port)).await.with_context(|| format!("cannot listen on 127.0.0.1:{port}"))?,
            ),
            Listen::Bound(_) | Listen::None => None,
        };
        anyhow::Ok((backup, control, listener, operations))
    }
    .await;
    let (backup, control, listener, operations) = match after_packages {
        Ok(started) => started,
        Err(error) => {
            rust_running.stop().await;
            end_tls(tls).await;
            return Err(error);
        }
    };

    // The reload reads the live generation (ledger, base set, setting keys, operator rows, schema version) and replaces it
    // (fact C30; ruling 50: it takes the one-run mutex and waits for an operation).
    let source = Arc::new(reload::ServeSource {
        app_dir: app_dir.to_path_buf(),
        data: data.to_path_buf(),
        prebuilt: prebuilt.map(Path::to_path_buf),
        source_maps,
        live: Arc::downgrade(&live),
        rust,
        builds: std::sync::atomic::AtomicU64::new(0),
        auth: reload_settings,
        public_env: public_env(&package_layers),
    });
    let target = Arc::new(reload::ServeTarget {
        live: Arc::downgrade(&live),
        site: site.clone(),
        hub: Arc::downgrade(&hub),
        database: Arc::downgrade(&database),
    });
    let reloader = reload::Reloader::new(Box::new(source), target, version).with_live(Arc::downgrade(&live), one_run);
    // A build of the app source with another base set or schema runs as a `base_set` operation (Task 13 of plan 4c);
    // `serve --prebuilt` refuses it (`base_set_changed`), and `test-server` has no operations.
    let reloader = match (&operations, prebuilt) {
        (Some(operations), None) => reloader.with_operations(Arc::downgrade(operations)),
        _ => reloader,
    };
    let reloader = Arc::new(reloader);
    Ok(Started {
        unfinished,
        log,
        lock,
        database,
        live,
        operations,
        jobs,
        after,
        cron,
        hub,
        site,
        listener,
        seq,
        build_id,
        reloader,
        ota,
        updates,
        seed,
        auth,
        files,
        thumbs,
        mailer,
        push,
        convert,
        convert_background,
        backup,
        control,
        tls,
        rust: rust_running,
        listeners: listener_ports,
        js_listeners,
        calls,
        config,
        user_changes,
    })
}

/// The roots of the ACME client: the system roots; with `test-support` and `--test-acme-root <path>`, the PEM roots of
/// that file (plan 1e-8, ruling 27).
#[cfg(feature = "test-support")]
fn acme_roots(settings: &Settings) -> anyhow::Result<ferrobase_tls::acme_http::Roots> {
    use rustls_pki_types::{CertificateDer, pem::PemObject as _};
    let Some(path) = &settings.test.acme_root else { return Ok(ferrobase_tls::acme_http::Roots::System) };
    let roots = CertificateDer::pem_file_iter(path)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .with_context(|| format!("cannot read the ACME roots {}", path.display()))?;
    Ok(ferrobase_tls::acme_http::Roots::Only(roots))
}

/// The roots of the ACME client: the system roots.
#[cfg(not(feature = "test-support"))]
#[expect(clippy::unnecessary_wraps, reason = "the same signature as the build with test-support")]
fn acme_roots(_: &Settings) -> anyhow::Result<ferrobase_tls::acme_http::Roots> {
    Ok(ferrobase_tls::acme_http::Roots::System)
}

/// One `info` event with the settings of server code that the start gives to the pool, the writer and the job runner.
fn log_server_code_settings(settings: &ServerCodeSettings) {
    let ms = |time: Duration| u64::try_from(time.as_millis()).unwrap_or(u64::MAX);
    for (range, reaches) in settings.sensitive_ranges() {
        tracing::warn!(
            event = "fetch_allow_cidr_sensitive",
            range = %range,
            reaches,
            "a range of --fetch-allow-cidr reaches addresses that hold secrets of the host: server code can read them"
        );
    }
    tracing::info!(
        event = "server_code_settings",
        write_runtimes = settings.write_runtimes,
        shared_threads = settings.shared_threads,
        runtime_memory_mb = settings.runtime_memory_mb,
        shared_call_memory_mb = settings.shared_call_memory_mb,
        shared_thread_memory_mb = settings.shared_thread_memory_mb,
        loaded_memory_max_mb = settings.loaded_memory_max_mb,
        shared_turn_limit_ms = ms(settings.shared_turn_limit),
        shared_idle_runtimes = settings.shared_idle_runtimes,
        always_reuse_runtimes = settings.always_reuse_runtimes,
        server_sessions = settings.server_sessions,
        after_hook_concurrency = settings.after_hook_concurrency,
        runtime_load_limit_ms = ms(settings.runtime_load_limit),
        hook_limit_ms = ms(settings.hook_limit),
        before_commit_limit_ms = ms(settings.before_commit_limit),
        transaction_hook_limit_ms = ms(settings.transaction_hook_limit),
        hook_wall_limit_ms = ms(settings.hook_wall_limit),
        guard_limit_ms = ms(settings.guard_limit),
        call_limit_ms = ms(settings.call_limit),
        call_wall_limit_ms = ms(settings.call_wall_limit),
        transaction_limit_ms = ms(settings.transaction_limit),
        transaction_wall_limit_ms = ms(settings.transaction_wall_limit),
        migration_step_limit_ms = ms(settings.migration_step_limit),
        hook_depth = settings.hook_depth,
        runtime_queue_limit = settings.runtime_queue_limit,
        runtime_queue_wait_ms = ms(settings.runtime_queue_wait),
        after_hook_backlog = settings.after_hook_backlog,
        job_concurrency = settings.job_concurrency,
        job_attempts = settings.job_attempts,
        job_retry_base_ms = ms(settings.job_retry_base),
        job_retry_max_ms = ms(settings.job_retry_max),
        failed_job_retention_s = settings.failed_job_retention.as_secs(),
        route_calls = settings.route_calls,
        route_wait_ms = ms(settings.route_wait),
        route_body_limit_mb = settings.route_body_limit_mb,
        route_stream_limit_mb = settings.route_stream_limit_mb,
        route_stream_limit_ms = ms(settings.route_stream_limit),
        route_stream_calls = settings.route_stream_calls,
        route_stream_grace_ms = ms(settings.route_stream_grace),
        route_stream_min_bytes_per_second = settings.route_stream_min_rate,
        fetch_allow_cidr = %settings.fetch_allow_cidr.iter().map(ToString::to_string).collect::<Vec<_>>().join(","),
        fetch_calls = settings.fetch_calls,
        fetch_connections = settings.fetch_connections,
        "the settings of server code"
    );
}

/// The first SIGTERM or SIGINT from the call on, by its name. On a system with no Unix signals: Ctrl-C.
///
/// # Errors
///
/// A signal handler that cannot be installed.
pub(crate) fn stop_signal() -> std::io::Result<impl std::future::Future<Output = &'static str>> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut int = signal(SignalKind::interrupt())?;
        let mut term = signal(SignalKind::terminate())?;
        Ok(async move {
            tokio::select! {
                _ = int.recv() => "SIGINT",
                _ = term.recv() => "SIGTERM",
            }
        })
    }
    #[cfg(not(unix))]
    {
        Ok(async {
            // A failed wait for Ctrl-C leaves the server to its other end.
            match tokio::signal::ctrl_c().await {
                Ok(()) => "SIGINT",
                Err(_) => std::future::pending().await,
            }
        })
    }
}

/// Whether `serve` reserves `/ota/v1` (final review, S10): with `--native` or `--prebuilt-native`, or when the store
/// has a line at start, or does not load (fail closed: a damaged store of a server that served updates). Else each path
/// below it is the web app's, as before part 5c, and the ready line has no `updates`.
fn ota_reserved(native: &NativeServe, service: &ota::OtaService) -> bool {
    !native.platforms.is_empty() || !native.prebuilt.is_empty() || service.has_lines()
}

#[cfg(test)]
mod tests {
    /// A restore that was cut in its switch leaves its marker, and the lock refuses until a restore finishes it.
    #[test]
    fn a_cut_restore_stops_every_start() {
        let dir = ferrobase_testlog::private_tempdir();
        let data = dir.path().join("data");
        super::lock_data_dir(&data).expect("a data directory with no marker is locked");
        std::fs::create_dir_all(data.join("restore")).unwrap();
        let marker = data.join(ferrobase_data::restore_marker::RESTORE_MARKER);
        std::fs::write(&marker, ferrobase_data::restore_marker::CutRestore::render("20251214T030000Z-manual-00000000", true, true))
            .unwrap();
        let error = super::lock_data_dir(&data).unwrap_err().to_string();
        assert!(
            error.contains("20251214T030000Z-manual-00000000") && error.contains("--replace") && error.contains("--from pre-migration"),
            "{error}"
        );
        // The restore itself goes past it.
        super::lock_data_dir_checked(&data, false).expect("the restore command takes the lock");
        std::fs::remove_file(&marker).unwrap();
        super::lock_data_dir(&data).expect("a finished restore lets the start go");
    }

    /// The lock makes the data directory and its lock file for this user only, whatever the umask of the process: the
    /// check of the data directory after it then has nothing to close and logs no warning.
    #[test]
    fn the_lock_makes_a_private_data_directory_and_lock_file() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = ferrobase_testlog::private_tempdir();
        let data = dir.path().join("a").join("data");
        let lock = super::lock_data_dir(&data).expect("the lock of a new data directory");
        let mode = |path: &std::path::Path| std::fs::symlink_metadata(path).expect("a path").permissions().mode() & 0o777;
        assert_eq!((mode(&dir.path().join("a")), mode(&data), mode(&data.join("lock"))), (0o700, 0o700, 0o600));
        // A command that never runs the check of the data directory (an offline grant, a migration, a restore) writes
        // after the lock: its files and directories are for this user only too.
        std::fs::write(data.join("written"), "x").expect("a write");
        std::fs::create_dir(data.join("made")).expect("a directory");
        assert_eq!((mode(&data.join("written")), mode(&data.join("made"))), (0o600, 0o700));
        drop(lock);
    }

    /// A child that holds a copy of the descriptor of the lock does not keep the lock after the drop. A child that
    /// another thread spawns holds such a copy until its exec; here the copy stays until the kill.
    #[test]
    fn a_child_with_a_copy_of_the_descriptor_does_not_keep_the_lock() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = ferrobase_testlog::private_tempdir();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let data = dir.path().join("data");
        let lock = super::lock_data_dir(&data).unwrap();
        let child = ferrobase_testlog::ChildWithCopy::start(&lock.file);
        drop(lock);
        let again = super::lock_data_dir(&data).map(drop).map_err(|error| error.to_string());
        drop(child);
        assert_eq!(again, Ok(()), "the copy of the descriptor in the child kept the lock after the drop");
    }

    /// The native parts (SQLite with the preupdate hook, QuickJS, Rolldown) must build and run on each target.
    #[test]
    fn native_dependencies_work() {
        let db = ferrobase_data::connection::open_in_memory().unwrap();
        let options: Vec<String> =
            db.prepare("PRAGMA compile_options").unwrap().query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
        assert!(options.iter().any(|o| o == "ENABLE_PREUPDATE_HOOK"), "SQLite has no preupdate hook: {options:?}");

        let runtime = rquickjs::Runtime::new().unwrap();
        let context = rquickjs::Context::full(&runtime).unwrap();
        let sum: i32 = context.with(|ctx| ctx.eval("1 + 2").unwrap());
        assert_eq!(sum, 3);

        // Rolldown: the type must link; a build runs in Task 8.
        let _ = rolldown::BundlerOptions::default();
    }

    fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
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

    /// A build of `serve` that crosses a bound of React Compiler (the bounds of this thread at zero, so that no file
    /// compiles) gives the log of `serve` exactly one warning, `react_compiler_restart`, which tells the operator to
    /// restart.
    #[tokio::test(flavor = "current_thread")]
    async fn a_build_past_a_bound_of_react_compiler_logs_one_restart_warning() {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let app = ferrobase_testlog::private_tempdir();
        copy_dir(&manifest.join("../ferrobase-build/tests/fixture-react-compiler"), app.path());
        std::os::unix::fs::symlink(manifest.join("../../example/node_modules").canonicalize().unwrap(), app.path().join("node_modules"))
            .unwrap();
        let data = ferrobase_testlog::private_tempdir();
        let log = crate::test_log::Capture::start();
        let _bounds = ferrobase_build::compiler_bounds::zero_bounds();
        // A build of a fresh app: no data directory, so no operator rows.
        let loaded = crate::app::App::load(app.path(), &crate::core_package::ManagerRoles::NONE, Default::default()).await.unwrap();
        super::build_web(
            &loaded,
            Default::default(),
            &data.path().join("build"),
            false,
            super::SourceMaps::None,
            data.path().join("cache"),
            ferrobase_build::BuildEnv::new(),
        )
        .await
        .unwrap();
        let text = log.text();
        let warnings: Vec<&str> = text.lines().filter(|l| l.contains(" WARN ")).collect();
        assert_eq!(warnings.len(), 1, "{text}");
        assert!(warnings[0].contains("code=react_compiler_restart") && warnings[0].contains("Restart the process"), "{text}");
        let compiler = text.lines().find(|l| l.contains("react compiler")).unwrap_or_else(|| panic!("no log line of the compiler: {text}"));
        assert!(compiler.contains("compiled_files=0") && compiler.contains("failed_files=4"), "{compiler}");
    }

    /// Review of Task 15, item 5: when the load after the release at start finds no index (it does not read), the ready
    /// line of `serve` has no entry for the release, the start goes on, and one `ERROR` line says so (the OTA requests
    /// are 503).
    #[test]
    fn a_release_that_the_load_does_not_find_is_an_error_line_not_a_stop() {
        let data = ferrobase_testlog::private_tempdir();
        std::fs::create_dir_all(data.path().join("ota")).unwrap();
        std::fs::write(data.path().join("ota/index.json"), "{").unwrap();
        let log = crate::test_log::Capture::start();
        let service = super::ota::OtaService::load(data.path(), super::ota::PlainJs::Refuse);
        let native = super::NativeServe::default();
        let released = [super::ota::StartUpdate {
            platform: ferrobase_build::Platform::Android,
            fingerprint: "5e9a21c0075632d98638".into(),
            update_id: "0".repeat(32),
            bundle_id: "0".repeat(20),
        }];
        let updates = super::ready_updates(&service, &native, &released);
        assert!(updates.is_empty(), "{updates:?}");
        let text = log.text();
        let errors: Vec<&str> = text.lines().filter(|l| l.contains(" ERROR ") && l.contains("5e9a21c0075632d98638")).collect();
        assert_eq!(errors.len(), 1, "{text}");
    }

    /// Final review, S10: `serve` reserves `/ota/v1` only with `--native` or `--prebuilt-native`, or when the store has
    /// a line (or does not load: fail closed). Else a web route below it is the web app's, as before part 5c.
    #[test]
    fn ota_v1_is_reserved_only_with_a_native_flag_or_a_line() {
        let service = |index: Option<&str>| {
            let data = ferrobase_testlog::private_tempdir();
            if let Some(index) = index {
                std::fs::create_dir_all(data.path().join("ota")).unwrap();
                std::fs::write(data.path().join("ota/index.json"), index).unwrap();
            }
            super::ota::OtaService::load(data.path(), super::ota::PlainJs::Refuse)
        };
        let none = super::NativeServe::default();
        let android = super::NativeServe { platforms: vec![ferrobase_build::Platform::Android], ..Default::default() };
        let prebuilt = super::NativeServe { prebuilt: vec!["native".into()], ..Default::default() };
        let empty = service(None);
        assert!(!super::ota_reserved(&none, &empty));
        assert!(super::ota_reserved(&android, &empty));
        assert!(super::ota_reserved(&prebuilt, &empty));
        let release = serde_json::json!({
            "updateId": "0".repeat(32), "bundleId": "0".repeat(20), "releasedAt": "2026-12-07T09:30:00Z", "source": "publish"
        });
        let line = serde_json::json!({"active": true, "current": "0".repeat(32), "releases": [release]});
        let index = serde_json::json!({
            "formatVersion": 1, "generation": 1, "nonce": "0123456789abcdef",
            "channels": {"production": {"android": {"5e9a21c0075632d98638": line}}}
        });
        assert!(super::ota_reserved(&none, &service(Some(&index.to_string()))), "a line (closed here) reserves the prefix");
        assert!(super::ota_reserved(&none, &service(Some("{"))), "a store that does not load reserves it (fail closed)");
    }
}
