//! The logic of the `ferrobase` command: [`build_command`] builds an app, [`build_native_command`] builds
//! its React Native bundle, [`fingerprint_command`] prints the runtime fingerprint of its native binary,
//! `serve` builds, migrates and serves it, and [`migrate`] holds the commands that write, check, list and
//! reverse migrations and print schemas.
//! The binary parses the arguments, sets up the log and turns an error into the exit code.
mod app;
pub mod auth_command;
pub mod build_command;
pub mod build_native_command;
pub mod core_package;
pub mod data_command;
pub mod fingerprint_command;
pub mod hermesc;
mod hooks;
mod http;
pub mod memory;
pub mod migrate;
mod schema;
pub mod schema_version;
mod static_files;

use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, bail};
use app::App;
use ferrobase_auth::{
    Auth, AuthParts, UserChanges,
    http::HttpState,
    mail::CaptureMailer,
    secrets::{EnvValues, MasterKey},
    settings::{AuthSettings, Sources},
};
use ferrobase_build::{BuildOptions, SourceMaps};
use ferrobase_data::{CollectionName, Database, Options, User, UserId};
use ferrobase_js::HookRuntime;
use ferrobase_migrate::{PackageMigrations, ShapeCheckError, ShapeMismatch, check_shape, up};
use ferrobase_sync::{
    limits::{AllowedOrigin, HubConfig, Limits},
    server::Hub,
    time::{SystemTimer, Timer},
};
pub use schema::load_schema;
use static_files::StaticSite;

const HOOK_TIME_LIMIT: Duration = Duration::from_millis(100);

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
    /// The origins that may open a socket, in addition to the local ones.
    pub allowed_origins: Vec<AllowedOrigin>,
    /// The time between the WebSocket pings of the server. A test setting (`--ping-interval-ms`).
    pub ping_interval: Duration,
    /// The silence after which a connection closes. A test setting (`--idle-timeout-ms`).
    pub idle_timeout: Duration,
    /// The least time between two queries of one live aggregate. A test setting (`--aggregate-interval-ms`).
    pub aggregate_interval: Duration,
}

impl Default for SyncSettings {
    fn default() -> Self {
        let limits = Limits::default();
        SyncSettings {
            max_connections: limits.max_connections,
            max_connections_per_user: limits.max_connections_per_user,
            max_closing_sockets: limits.max_closing_sockets,
            allowed_origins: Vec::new(),
            ping_interval: limits.ping_interval,
            idle_timeout: limits.idle_timeout,
            aggregate_interval: limits.aggregate_interval,
        }
    }
}

/// The settings of `serve` that have a default: how long the database keeps its records, what the sync server
/// limits, and the inputs of the start-time settings of auth.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    /// Tombstones and write keys.
    pub retention: Retention,
    /// Connections, origins and times.
    pub sync: SyncSettings,
    /// The flags of the start-time settings and the `.env` file.
    pub auth: AuthStart,
    /// Start also when [`acl_paths`] finds an extended ACL (`--allow-acl`); without it such a start is refused.
    pub allow_acl: bool,
}

/// What the command line gives to the start-time settings (spec section 24): the flags as (key, value) pairs
/// (`--public-url`, `--trusted-proxy`, `--set`), and `--env-file`.
#[derive(Debug, Clone, Default)]
pub struct AuthStart {
    /// `http.publicUrl` from `--public-url`, `http.trustedProxy` from each `--trusted-proxy`, and each `--set`.
    pub flags: Vec<(String, String)>,
    /// `--env-file`; else `<data>/.env` when it exists.
    pub env_file: Option<PathBuf>,
}

/// The `FERROBASE_` variables of the process environment. A variable of another program is not read, also when it is
/// not UTF-8 (`std::env::vars` would panic on it).
///
/// # Errors
///
/// A `FERROBASE_` variable whose value is not UTF-8; the message names it and holds no value.
fn ferrobase_environment() -> anyhow::Result<BTreeMap<String, String>> {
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

/// Loads the start-time settings from the flags, the process env, the `.env` file and the app's `package.json`
/// (spec section 24.1), and the `FERROBASE_` values of the env and the `.env` file (the master key reads them).
fn load_auth_settings(app: &Path, data: &Path, prebuilt: Option<&Path>, start: &AuthStart) -> anyhow::Result<(AuthSettings, EnvValues)> {
    load_auth_settings_of(Some(app), data, prebuilt, start)
}

/// As [`load_auth_settings`], for a command that may have no app directory (`ferrobase auth` with no `--app`): then
/// no `package.json` is read.
pub(crate) fn load_auth_settings_of(
    app: Option<&Path>,
    data: &Path,
    prebuilt: Option<&Path>,
    start: &AuthStart,
) -> anyhow::Result<(AuthSettings, EnvValues)> {
    let process = ferrobase_environment()?;
    let default_file = data.join(".env");
    let env_file = match &start.env_file {
        Some(path) => Some(path.clone()),
        None => std::fs::symlink_metadata(&default_file).is_ok().then_some(default_file),
    };
    let file = match env_file {
        Some(path) => ferrobase_auth::envfile::read_with(&path, app, prebuilt).map_err(|error| anyhow::anyhow!(error.message))?,
        None => BTreeMap::new(),
    };
    let package_json = match app.map(|app| app.join("package.json")) {
        None => serde_json::Value::Null,
        Some(package_path) => match std::fs::read_to_string(&package_path) {
            Ok(text) => serde_json::from_str(&text).with_context(|| format!("{} is not valid JSON", package_path.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_json::Value::Null,
            Err(error) => return Err(anyhow::Error::new(error).context(format!("cannot read {}", package_path.display()))),
        },
    };
    let sources = Sources { flags: start.flags.clone(), env: EnvValues::new(process, file), package_json };
    // The error keeps its code, so that the CLI can answer it (review 11, item 6).
    let settings = AuthSettings::load(&sources).map_err(anyhow::Error::new)?;
    Ok((settings, sources.env))
}

/// The web build of `serve` of the app in `app`, with the React Compiler cache in `cache`. Each warning of the build
/// is one log line at `warn` and does not stop anything; React Compiler gives at most one warning
/// `react_compiler_restart` for a build, whose text tells the operator to restart the server. A cache that the build
/// refuses (`cache_dir_invalid`: a file at its place, or a place inside the app's sources) does not stop the server:
/// it is one log line at `warn` with the code and the reason, and the build runs with no cache. The build refuses
/// it before it writes anything. What React Compiler did is one log line at `info`.
async fn build_web(app: &Path, out: &Path, minify: bool, source_maps: SourceMaps, cache: PathBuf) -> anyhow::Result<()> {
    let mut options =
        BuildOptions { minify, source_maps, env: ferrobase_build::process_environment(), cache: Some(cache), ..Default::default() };
    let output = match ferrobase_build::build_web(app, out, &options).await {
        Err(error @ ferrobase_build::BuildError::CacheDir { .. }) => {
            tracing::warn!(
                code = %error.code(),
                reason = %build_command::printable(&error.to_string()),
                "the React Compiler cache is not used: the build runs with no cache"
            );
            options.cache = None;
            ferrobase_build::build_web(app, out, &options).await
        }
        result => result,
    }
    .with_context(|| format!("the web build of {} failed", app.display()))?;
    for warning in output.warnings {
        tracing::warn!(diagnostic = %build_command::printable(&warning.to_string()), code = %warning.code, "web build warning");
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

/// [`secure_data_dir_as`] for the effective user of this process. `serve` and the direct path of `ferrobase auth`
/// call it before their first write.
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

/// Takes an exclusive lock on `<data>/lock`, so that a second server cannot run on the same data
/// directory: two writers would make two change feeds of one database, and the second start would
/// clear the web files of the first. The OS drops the lock when the process ends, also on a crash.
pub(crate) fn lock_data_dir(data: &Path) -> anyhow::Result<std::fs::File> {
    std::fs::create_dir_all(data).with_context(|| format!("cannot create the data directory {}", data.display()))?;
    let path = data.join("lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => {
            bail!("the data directory {} is in use by another ferrobase server (it holds {})", data.display(), path.display())
        }
        Err(std::fs::TryLockError::Error(error)) => Err(anyhow::Error::new(error).context(format!("cannot lock {}", path.display()))),
    }
}

/// Builds the server bundle and loads it once, so that an import, a throw at load, a wrong export
/// shape or hooks for a collection that the package's schema does not declare fail here. The writer
/// thread could not report a bundle that fails to load.
async fn build_server(app: &App) -> anyhow::Result<String> {
    // The messages name no path of the machine: the files of the app are named relative to it.
    let bundle = ferrobase_build::build_server_bundle(&app.dir).await.context("the server code failed to build")?;
    let runtime = HookRuntime::new(&bundle, HOOK_TIME_LIMIT).context("the server code failed to load")?;
    let hooked = runtime.hooked_collections().context("the server code failed to load")?;
    check_hooked_collections(app, &hooked)?;
    Ok(bundle)
}

/// Every collection with hooks, by its address `<package>/<collection>`, must be in the schema: a
/// hook for a collection that does not exist would never run, and a write it was meant to check would pass.
fn check_hooked_collections(app: &App, hooked: &[String]) -> anyhow::Result<()> {
    for address in hooked {
        let known = CollectionName::parse(address).is_ok_and(|name| app.schema.collections.contains_key(&name));
        if !known {
            let (package, collection) = address.split_once('/').unwrap_or(("", address));
            bail!(
                "packages/{package}/server.ts defines hooks for the collection \"{collection}\", which packages/{package}/schema.ts does not declare"
            );
        }
    }
    Ok(())
}

/// The migrations of core and of each package of the app.
fn migrations_of(app: &App) -> anyhow::Result<Vec<PackageMigrations>> {
    let mut all = vec![core_package::migrations()];
    for package in &app.packages {
        all.push(
            PackageMigrations::from_dir(package.name.clone(), &package.dir.join("migrations"))
                .with_context(|| format!("cannot read the migrations of package \"{}\"", package.name))?,
        );
    }
    Ok(all)
}

/// The message of a start-up shape check that failed: each difference on its own line, then for each
/// package with a difference the command that writes its migration. A difference in a core table
/// means that the binary and the data directory do not match: core migrations are embedded.
fn mismatch_message(mismatch: &ShapeMismatch, db_dir: &Path) -> String {
    let mut text = format!("the database in {}: {mismatch}", db_dir.display());
    for package in mismatch.packages() {
        if package.is_core() {
            text.push_str(
                "\nthe core tables do not match this ferrobase binary: the data directory was made or changed by another version of ferrobase, or by hand",
            );
        } else {
            text.push_str(&format!("\nrun: ferrobase migrate generate --package {package} --name <name>"));
        }
    }
    text
}

/// Verifies the web output in `dir` against its `build.json` and loads its files for serving, with the headers of
/// the HTML answers (auth spec 11.2: the policy holds the hash of each inline script of the index). Returns the
/// files and the build id.
async fn load_web(dir: &Path, settings: &AuthSettings) -> anyhow::Result<(Arc<StaticSite>, String)> {
    let dir = dir.to_path_buf();
    let settings = settings.clone();
    tokio::task::spawn_blocking(move || {
        let manifest =
            ferrobase_build::read_manifest(&dir).with_context(|| format!("the web build in {} cannot be served", dir.display()))?;
        let mut site = StaticSite::load(&dir, &manifest).with_context(|| format!("the web build in {} cannot be served", dir.display()))?;
        let headers = static_files::html_headers(&settings, site.script_hashes()).map_err(|error| anyhow::anyhow!(error.message))?;
        site.set_html_headers(headers);
        Ok((Arc::new(site), manifest.build_id))
    })
    .await
    .context("the web files were not loaded")?
}

/// The rows of the migration ledger as (package, file name, checksum), in order of package and file name.
fn read_ledger(conn: &mut rusqlite::Connection) -> rusqlite::Result<Vec<(String, String, String)>> {
    conn.prepare("SELECT package, name, checksum FROM _migrations ORDER BY package, name")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect()
}

/// Builds the app of `app_dir`, opens and migrates its database in `data`, and serves it on
/// 127.0.0.1:`port` (0 for a free port) until the process ends. When it is ready it prints one JSON
/// line to stdout: `{"event":"ready","url":...,"seq":...,"buildId":...}`.
///
/// With `prebuilt` (a directory made by `ferrobase build`), the web app is not built: the directory is
/// verified against its `build.json` (see `ferrobase_build::read_manifest`) and served as it is, and
/// the server writes nothing there. That covers the web output only: the schema and the server code
/// still come from `app_dir`, and are built at start. Without it, the web app is built into
/// `<data>/web` with source maps served, and the React Compiler cache is `<data>/cache` (the next start reads it; a
/// cache that the build refuses is one warning, and the build runs with no cache).
///
/// The order at start: take the data-directory lock; evaluate the schemas (core and packages) and
/// build the server code; build the web app; open the database; run the pending migrations of core
/// and the packages (one transaction); make the private tables and the triggers of auth and set its guard
/// (`ferrobase_auth::schema::install`); compare the tables with the schema, with the auth triggers skipped; bind the
/// control socket; listen. Everything that can fail
/// without the database runs before the migrations, so that such a failure leaves the database as it
/// was.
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
    let serving =
        Serving { timer: Arc::new(SystemTimer), api: Box::new(ferrobase_auth::http::api), opened: Box::new(|_| ()), source_maps, prebuilt };
    serve_with(app_dir, data, port, settings, serving).await
}

/// [`serve`] for the client tests (the binary `ferrobase-test`, plan Task 16): the clock of auth and of the hub is the
/// wall clock plus an offset, and `POST /api/auth/_test/clock` moves it. Never in the binary `ferrobase`.
///
/// # Errors
///
/// As [`serve`].
///
/// With `provider` (plan Task 35), the provider requests of auth also reach the plain HTTP origin of that test
/// provider, and the provider signs its ID tokens on the server's clock.
#[cfg(feature = "test-support")]
pub async fn serve_for_tests(
    app_dir: &Path,
    data: &Path,
    port: u16,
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
    serve_with(app_dir, data, port, settings, Serving { timer, api, opened, source_maps: false, prebuilt: None }).await
}

/// The inputs of [`serve`] that differ between the binaries (the clock and the waits of auth and the hub, the router
/// of `/api/`, and a step after the auth service opens), and its other flags.
struct Serving<'a> {
    timer: Arc<dyn Timer>,
    api: Box<dyn FnOnce(HttpState) -> axum::Router + Send>,
    opened: Box<dyn FnOnce(&Auth) + Send>,
    source_maps: bool,
    prebuilt: Option<&'a Path>,
}

async fn serve_with(app_dir: &Path, data: &Path, port: u16, settings: Settings, serving: Serving<'_>) -> anyhow::Result<()> {
    let Serving { timer, api, opened, source_maps, prebuilt } = serving;
    let Settings { retention, mut sync, auth, allow_acl } = settings;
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
    // First, before anything reads or writes the data directory; held until the process ends.
    let _lock = lock_data_dir(data)?;
    tracing::info!(data = %data.display(), "data directory locked");
    // Under the lock: no other start makes the key file now, so a temporary key file is what a crash left.
    let stale = ferrobase_auth::secrets::remove_stale_key_files(data).map_err(|error| anyhow::anyhow!(error.message))?;
    if stale > 0 {
        tracing::info!(count = stale, "removed temporary key files that an earlier start left");
    }
    // The start-time settings stop a wrong start before anything is built.
    let (auth_settings, env) = load_auth_settings(app_dir, data, prebuilt, &auth)?;
    // The master key (spec 10): a wrong key source stops the start here, before anything is built.
    let (master, key_source) = MasterKey::load(data, &env).map_err(|error| anyhow::anyhow!(error.message))?;
    drop(env);
    tracing::info!(source = ?key_source, "master key loaded");
    for range in auth_settings.open_trusted_proxies() {
        tracing::warn!(
            %range,
            "the trusted proxy range holds each address: each client can set its own address with X-Forwarded-For; give \
             the range of the proxy only"
        );
    }
    // The owner's decision of 2026-12-10: the origin of the public URL may open a socket (React Native on Android
    // sends the endpoint's own origin).
    let public_origin = auth_settings.public_origin();
    sync.allowed_origins.push(
        AllowedOrigin::parse(&public_origin).map_err(|error| anyhow::anyhow!("the origin {public_origin} of the public URL: {error}"))?,
    );
    tracing::info!(public_url = %public_origin, "start-time settings loaded");
    // A directory that does not verify stops the start before anything is built: no fallback to a build.
    let prebuilt_web = match prebuilt {
        Some(dir) => Some(load_web(dir, &auth_settings).await?),
        None => None,
    };
    // The manager roles go into the core rules, so the schema version changes with them (spec 5.1).
    let app = App::load(app_dir, &auth_settings.manager_roles).await?;
    let bundle = build_server(&app).await?;
    let migrations = migrations_of(&app)?;
    let (site, build_id, source) = match (prebuilt_web, prebuilt) {
        (Some((site, build_id)), Some(dir)) => (site, build_id, format!("prebuilt {}", dir.display())),
        _ => {
            // The web output and the React Compiler cache are inside the data directory, which the lock holds. Only
            // the web build reads and writes `cache`: the database is in `db`.
            let web = data.join("web");
            let maps = if source_maps { SourceMaps::Served } else { SourceMaps::None };
            build_web(&app.dir, &web, false, maps, data.join("cache")).await?;
            let (site, build_id) = load_web(&web, &auth_settings).await?;
            (site, build_id, "built now".to_string())
        }
    };
    // The build id of a prebuilt directory is text of its `build.json`, and the source names the directory.
    tracing::info!(
        build_id = %build_command::printable(&build_id),
        files = site.len(),
        source = %build_command::printable(&source),
        "web files ready"
    );

    let limits = Limits {
        max_connections: sync.max_connections,
        max_connections_per_user: sync.max_connections_per_user,
        max_closing_sockets: sync.max_closing_sockets,
        ping_interval: sync.ping_interval,
        idle_timeout: sync.idle_timeout,
        aggregate_interval: sync.aggregate_interval,
        ..Limits::default()
    };
    let hub = Hub::with_config(HubConfig { limits, allowed_origins: sync.allowed_origins, write_key_retention: retention.write_keys });
    let (hooks, load_failure) = hooks::factory(bundle, HOOK_TIME_LIMIT);
    // Each `users` change, by any path, reaches the auth service (rulings R-c and R-f). The database opens before the
    // service, so the cell keeps the changes until `attach`.
    let user_changes = UserChanges::new();
    let options = Options {
        hooks,
        on_commit: hub.on_commit(),
        tombstone_retention: retention.tombstones,
        write_key_retention: retention.write_keys,
        on_user_changes: user_changes.callback(),
        ..Options::default()
    };
    let db_dir = data.join("db");
    std::fs::create_dir_all(&db_dir).with_context(|| format!("cannot create {}", db_dir.display()))?;
    let database = Database::open(&db_dir, app.schema.clone(), options)
        .with_context(|| format!("cannot open the database in {}", db_dir.display()))?;
    // `open` returns before the writer thread runs the hooks factory; the writer answers this empty
    // batch only after the factory has run, so the failure slot is final after it. An empty batch
    // checks no rule, so its user has no id and no role.
    database
        .write(&User::server(UserId::default(), String::new()), Vec::new())
        .map_err(|e| anyhow::anyhow!("the database writer is not ready: {e}"))?;
    if let Some(message) = load_failure.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
        bail!("the server code of {} failed to load: {message}", app.dir.display());
    }
    tracing::info!(db = %db_dir.display(), "database open");

    // No client is connected yet: `with_writer` runs these with change capture off.
    database
        .with_writer(move |conn| up(conn, &migrations))
        .context("the migrations did not run")?
        .with_context(|| format!("the migrations of the database in {} failed", db_dir.display()))?;
    // The private tables and the triggers of auth, made again when a rebuild of `users` dropped them (spec 5.2), and
    // the guard of the writer and the readers (spec 5.5): before the shape check, which skips exactly these triggers.
    ferrobase_auth::schema::install(&database).map_err(|error| anyhow::anyhow!(error.message))?;
    // A master key rotation that a stop cut (spec 10): keep the key that fits the check value, and one key file.
    let master = master.settle(data, &database, &key_source).map_err(|error| anyhow::anyhow!(error.message))?;
    let schema = app.schema.clone();
    let private = ferrobase_auth::schema::PRIVATE_OBJECTS;
    match database.with_writer(move |conn| check_shape(conn, &schema, private)).context("the tables were not checked")? {
        Ok(()) => tracing::info!(collections = app.schema.collections.len(), "tables match the schema"),
        Err(ShapeCheckError::Mismatch(mismatch)) => bail!("{}", mismatch_message(&mismatch, &db_dir)),
        Err(error) => {
            return Err(anyhow::Error::new(error).context(format!("cannot check the tables of the database in {}", db_dir.display())));
        }
    }
    // After the migrations: the version covers the ledger as it is when clients connect.
    let ledger =
        database.with_writer(read_ledger).context("the migration ledger was not read")?.context("cannot read the migration ledger")?;
    let version = schema_version::schema_version(&app.compiled, &ledger);
    tracing::info!(schema_version = %version, "schema version");
    let seq = database.seq().map_err(|e| anyhow::anyhow!("cannot read the sequence number: {e}"))?;
    let database = Arc::new(database);
    hub.attach(database.clone(), version);
    // Before the listener opens: the key check, the signing keys, and the ended-session set (spec 9.4). Each end
    // reaches the hub's sockets.
    let mailer = Arc::new(CaptureMailer::new(data).map_err(|error| anyhow::anyhow!(error.message))?);
    let auth = Auth::open(AuthParts {
        db: database,
        data: data.to_path_buf(),
        settings: auth_settings,
        master,
        timer: timer.clone(),
        mailer,
        sockets: hub.sockets(),
    })
    .map_err(|error| anyhow::anyhow!(error.message))?;
    opened(&auth);
    // While no superuser exists: the setup token of this start (spec 16.2), on stderr directly and never through the
    // logger, so it is not in Sentry or in the log database.
    if let Some(line) = auth.setup_token_line().map_err(|error| anyhow::anyhow!(error.message))? {
        eprintln!("{line}");
    }
    // Before the listener opens: the changes that a stop left end their sessions, so the ended-session set has them.
    user_changes.attach(&auth).map_err(|error| anyhow::anyhow!(error.message))?;
    // Before the listener opens: a `hello` token is checked by the auth service (1c spec section 9).
    hub.attach_authenticator(Arc::new(ferrobase_auth::AuthAuthenticator::new(auth.clone())), timer);
    // The control socket (spec 26.2), under the lock and before the HTTP listener: the CLI changes users and settings
    // through it while the server runs.
    let control = start_control(auth.clone(), data).await?;
    let mail = auth.clone();
    let auth_http = HttpState::new(auth, hub.clone());

    let listener =
        tokio::net::TcpListener::bind(("127.0.0.1", port)).await.with_context(|| format!("cannot listen on 127.0.0.1:{port}"))?;
    let url = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    tracing::info!(%url, "listening");
    // The signal handlers are in place before the ready line: a SIGTERM just after that line stops the server cleanly,
    // and never ends the process by the default action of the signal.
    let stop = stop_signal();
    let ready = serde_json::json!({"event": "ready", "url": url, "seq": seq, "buildId": build_id});
    print!("{}", build_command::json_line(&ready));
    std::io::stdout().flush()?;
    let app = http::app_router(hub, api(auth_http), site).into_make_service_with_connect_info::<std::net::SocketAddr>();
    tokio::select! {
        served = axum::serve(ferrobase_sync::server::listener(listener), app) => served?,
        () = stop => tracing::info!("stop signal: the server stops"),
    }
    // A clean exit removes the socket file.
    control.stop().await;
    // Each mail that still waits for a worker is logged as dropped (1c review 22, item 4).
    mail.close_mail();
    Ok(())
}

/// The control socket of a running server, and the signal that stops it.
struct Control {
    task: tokio::task::JoinHandle<()>,
    stop: tokio::sync::oneshot::Sender<()>,
}

impl Control {
    async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

/// Starts the control socket of `data` and returns when its file is bound with mode 0600.
async fn start_control(auth: Arc<Auth>, data: &Path) -> anyhow::Result<Control> {
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (bound, is_bound) = tokio::sync::oneshot::channel::<()>();
    let (failed, failure) = tokio::sync::oneshot::channel::<String>();
    let data = data.to_path_buf();
    let task = tokio::spawn(async move {
        // `serve` polls its stop signal first right after the bind.
        let served = ferrobase_auth::control::serve(auth, &data, async move {
            let _ = bound.send(());
            let _ = stopped.await;
        })
        .await;
        if let Err(error) = served {
            let _ = failed.send(error.message);
        }
    });
    tokio::select! {
        Ok(()) = is_bound => Ok(Control { task, stop }),
        Ok(message) = failure => bail!("the control socket did not start: {message}"),
        else => bail!("the control socket did not start"),
    }
}

/// A future that ends at SIGINT or SIGTERM: the server then stops and removes its control socket. The handlers are
/// registered when this function is called, not at the first poll of the future, so a signal that comes between the
/// call and the first poll is not lost.
fn stop_signal() -> impl std::future::Future<Output = ()> {
    use tokio::signal::unix::{Signal, SignalKind, signal};
    let handler = |kind: SignalKind, name: &'static str| match signal(kind) {
        Ok(stream) => Some(stream),
        Err(error) => {
            tracing::warn!(%error, signal = name, "the signal cannot be caught");
            None
        }
    };
    let (interrupt, terminate) = (handler(SignalKind::interrupt(), "SIGINT"), handler(SignalKind::terminate(), "SIGTERM"));
    async fn wait(stream: Option<Signal>) {
        match stream {
            Some(mut stream) => {
                stream.recv().await;
            }
            None => std::future::pending::<()>().await,
        }
    }
    async move {
        tokio::select! {
            () = wait(interrupt) => {},
            () = wait(terminate) => {},
        }
    }
}

#[cfg(test)]
mod tests {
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

    /// The log text of the subscriber of [`capture`].
    #[derive(Clone, Default)]
    struct Log(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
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
        let app = tempfile::tempdir().unwrap();
        copy_dir(&manifest.join("../ferrobase-build/tests/fixture-react-compiler"), app.path());
        std::os::unix::fs::symlink(manifest.join("../../example/node_modules").canonicalize().unwrap(), app.path().join("node_modules"))
            .unwrap();
        let data = tempfile::tempdir().unwrap();
        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt().with_ansi(false).with_writer(move || writer.clone()).finish();
        let _subscriber = tracing::subscriber::set_default(subscriber);
        let _bounds = ferrobase_build::compiler_bounds::zero_bounds();
        super::build_web(app.path(), &data.path().join("web"), false, super::SourceMaps::None, data.path().join("cache")).await.unwrap();
        let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        let warnings: Vec<&str> = text.lines().filter(|l| l.contains(" WARN ")).collect();
        assert_eq!(warnings.len(), 1, "{text}");
        assert!(warnings[0].contains("code=react_compiler_restart") && warnings[0].contains("Restart the process"), "{text}");
        let compiler = text.lines().find(|l| l.contains("react compiler")).unwrap_or_else(|| panic!("no log line of the compiler: {text}"));
        assert!(compiler.contains("compiled_files=0") && compiler.contains("failed_files=4"), "{compiler}");
    }
}
