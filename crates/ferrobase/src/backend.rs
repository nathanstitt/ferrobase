//! The backend of an app as one value (spec 15 of part 5d): the compiled schemas, the server module, the `Database`, the
//! `Hub`, the pool of the server code with its job runner (part 3a), and the schema version. `serve` and `dev` make it
//! with the same functions, and `dev` stops it and starts a new one in the process.
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use anyhow::Context;
use ferrobase_auth::{
    Auth, AuthParts, UserChanges,
    secrets::{EnvValues, KeySource, MasterKey, PackageWrapped},
    settings::AuthSettings,
};
use ferrobase_backup::{copy::SystemPacer, manifest::Kind, target::LocalTarget};
use ferrobase_data::files::{Files, FilesOp};
use ferrobase_data::{Database, Durability, HookTimer, Options, PackageRow, Schema, SystemTimer, WriterPanicked, grants::Grants};
use ferrobase_js::channels::AppChannels;
use ferrobase_js::{Bundle, Cron, Jobs, PackageConfig, Pool, PoolDataSteps, PoolSettings};
use ferrobase_migrate::{MigrationFile, PackageMigrations, ShapeCheckError, ShapeMismatch, check_shape, file_checksum, up_with};
use ferrobase_packages::rust_package::RustPackages;
use ferrobase_sync::{
    limits::{HubConfig, Limits},
    rooms::Rooms,
    server::{CLOSE_GOING_AWAY, CLOSE_SERVICE_RESTART, Hub},
    time::Timer,
};

use ferrobase_mail::templates::Templates;

use crate::thumbs_bridge::AppThumbService;
use crate::thumbs_http::ThumbWork;

use crate::{
    Settings,
    app::{App, Package},
    calls_service::RustFunctions,
    channel_service::{HubChannels, LiveChannels, RustChannels},
    core_package,
    file_settings::{FileSettings, StoreChoice},
    files_http::MasterFileKey,
    mail_service::{AuthCredentials, MailService, PASSWORD_KEY},
    mail_settings::MailSettings,
    offboard::StartedPackages,
    operation::base_set,
    package_secrets::AuthPackageSecrets,
    push_service::PushService,
    push_settings::PushSettings,
    routes_http::MasterTokenKey,
    rust_runtime::RustRunning,
    schema_version,
    server_ops::{LiveSeed, SeedSetup},
    store_service::{START_SWEEP_LIMIT, StoreStart, open_store, start_store, sweep_at_start},
    types_command,
    yjs_triggers::RustYjsTriggers,
};
use ferrobase_packages::package_yjs::{CheckedTrigger, check_yjs_triggers};

/// What each backend of a process needs to open its auth service (part 1c): the data directory, the start-time
/// settings, the `FERROBASE_` values (the master key reads them), the master key of the start, and the clock and the
/// waits of auth and the hub.
pub(crate) struct AuthInputs {
    pub data: PathBuf,
    pub settings: AuthSettings,
    env: EnvValues,
    /// The secret keys of the registry of the start: the auth service keeps the env values of these keys only.
    secret_keys: Vec<String>,
    /// The keys of `secret_keys` that need a restart to apply (the `required` secrets of the installed Rust packages).
    restart_keys: BTreeSet<String>,
    /// The keys of `secret_keys` that hold a list of items (`packages.npmTokens`), with the key of a host of an item.
    /// Derived from `secret_keys` by [`AuthInputs::new`], so that no start path can leave one out.
    repeat_keys: std::collections::BTreeMap<String, ferrobase_auth::config_secrets::ItemKey>,
    /// The master key that the start loaded: the first backend takes it; a later one (a restart of `dev`) loads it again.
    first: std::sync::Mutex<Option<(MasterKey, KeySource)>>,
    /// The wrapped tables of the Rust packages of the binary (ruling 5 of plan mail-1b): each load of the key and each
    /// auth service gets them.
    wrapped: Vec<PackageWrapped>,
    pub timer: Arc<dyn Timer>,
    /// Whether the auth service of each backend counts the limits of spec 14.2. `Counted` from [`AuthInputs::new`]; only
    /// the start of a harness (`ferrobase test-server`) sets the value of its harness (plan test-e2e, Task 5c).
    pub throttles: ferrobase_auth::throttle::Throttles,
}

impl AuthInputs {
    /// The inputs of the backends of a start in `data`. `wrapped` is the list that loaded `master`.
    pub(crate) fn new(
        data: &Path,
        settings: AuthSettings,
        env: EnvValues,
        secret_keys: Vec<String>,
        master: (MasterKey, KeySource),
        wrapped: Vec<PackageWrapped>,
        timer: Arc<dyn Timer>,
    ) -> AuthInputs {
        AuthInputs {
            data: data.to_path_buf(),
            settings,
            env,
            repeat_keys: crate::npm_settings::repeat_keys_of(&secret_keys),
            secret_keys,
            restart_keys: BTreeSet::new(),
            first: std::sync::Mutex::new(Some(master)),
            wrapped,
            timer,
            throttles: ferrobase_auth::throttle::Throttles::Counted,
        }
    }

    /// The keys that hold a list of items, with the key function of a host.
    #[cfg(test)]
    pub(crate) fn repeat_keys(&self) -> &std::collections::BTreeMap<String, ferrobase_auth::config_secrets::ItemKey> {
        &self.repeat_keys
    }

    /// Adds the secret keys of the installed packages, and the keys among them that need a restart: the app loads after
    /// the inputs are made, and before the auth service opens.
    pub(crate) fn add_package_keys(
        &mut self,
        secret_keys: impl IntoIterator<Item = String>,
        restart_keys: impl IntoIterator<Item = String>,
    ) {
        self.secret_keys.extend(secret_keys);
        self.restart_keys.extend(restart_keys);
    }

    /// The `FERROBASE_` values of the env and the `.env` file.
    pub(crate) fn env(&self) -> &EnvValues {
        &self.env
    }

    /// The secret keys of the registry of the start, with those of the installed packages.
    pub(crate) fn secret_keys(&self) -> &[String] {
        &self.secret_keys
    }

    /// Loads the master key again, as the data directory and the environment give it now, and keeps it for the next backend
    /// (plan 4d, ruling 16): a restore of a snapshot puts a new `secret.key` in the data directory after the start loaded
    /// the key.
    ///
    /// # Errors
    ///
    /// The key source is wrong (the message of `MasterKey::load`).
    pub(crate) fn reload_master(&self) -> anyhow::Result<()> {
        let loaded = MasterKey::load(&self.data, &self.env, &self.wrapped).map_err(|error| anyhow::anyhow!(error.message))?;
        *self.first.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(loaded);
        Ok(())
    }

    /// The master key and its source for a backend: the key of the start for the first, else the key as the data
    /// directory and the environment give it now (a rotation since the start is in it).
    fn master(&self) -> anyhow::Result<(MasterKey, KeySource)> {
        if let Some(first) = self.first.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            return Ok(first);
        }
        MasterKey::load(&self.data, &self.env, &self.wrapped).map_err(|error| anyhow::anyhow!(error.message))
    }
}

/// The control socket of a running server (1c spec 26.2), and the signal that stops it.
pub(crate) struct Control {
    task: tokio::task::JoinHandle<()>,
    stop: tokio::sync::oneshot::Sender<()>,
    /// The lock of the run of the op `seed.run` of this backend, when it has the op (`dev` holds a restart while it is held).
    one_run: Option<Arc<tokio::sync::Mutex<()>>>,
}

impl Control {
    /// The lock that a seed run of this backend holds.
    pub(crate) fn seed_gate(&self) -> Option<Arc<tokio::sync::Mutex<()>>> {
        self.one_run.clone()
    }

    /// Stops the socket; a clean stop removes its file.
    pub(crate) async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

/// Sets the push ops on the auth service of `backend` (`dev` has no backup service), then starts its control socket.
///
/// # Errors
///
/// The hook of the ops is set already, or the socket did not start.
pub(crate) async fn start_backend_control(backend: &Backend, data: &Path, seed: SeedSetup) -> anyhow::Result<Control> {
    // `dev` starts its Rust packages before this call, so the op `package.list` answers the states that this backend
    // decided (with the app layer and the env file of `dev`), not the offline ones.
    let packages = backend.rust.as_ref().map(|running| crate::server_ops::PackageList {
        database: backend.database.clone(),
        states: running.states.clone(),
        live: None,
    });
    let live = Arc::new(LiveSeed::new(seed, &backend.live_handles(), &backend.pool));
    let one_run = live.one_run();
    // `dev` runs no package operation (ruling 27 of plan 4c): its `package.*` ops are `unknown_op`.
    crate::server_ops::ServerOps { backup: None, push: Some(backend.push.clone()), packages, seed: Some(live), operations: None }
        .install(&backend.auth)?;
    let mut control = start_control(backend.auth.clone(), data).await?;
    control.one_run = Some(one_run);
    Ok(control)
}

/// Starts the control socket of `data` for `auth`, and returns when its file is bound with mode 0600.
///
/// # Errors
///
/// The socket did not start.
pub(crate) async fn start_control(auth: Arc<Auth>, data: &Path) -> anyhow::Result<Control> {
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (bound, is_bound) = tokio::sync::oneshot::channel::<()>();
    let (failed, failure) = tokio::sync::oneshot::channel::<String>();
    let data = data.to_path_buf();
    let task = ferrobase_log::spawn(async move {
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
        Ok(()) = is_bound => Ok(Control { task, stop, one_run: None }),
        Ok(message) = failure => anyhow::bail!("the control socket did not start: {message}"),
        else => anyhow::bail!("the control socket did not start"),
    }
}

/// What a backend is made from: all that can fail with no database.
pub(crate) struct BackendInputs {
    /// The app: its packages and the merged schema.
    pub app: App,
    /// The server modules (the entry of each package, its chunks and their maps), which the pool of the backend loads.
    pub bundle: Bundle,
    /// The migrations of core and of each package.
    pub migrations: Vec<PackageMigrations>,
    /// Each file that the schema bundles and the server module read, canonical (with the paths that a missing
    /// relative import would have read).
    pub read: BTreeSet<PathBuf>,
    /// The templates of auth and of the app (`<app>/mail/`), which the load checked (plan 1e-3, ruling 5).
    pub templates: Arc<Templates>,
    /// The name and the bytes of each file of `<app>/mail/`, for [`BackendInputs::same_as`]: a dev backend starts again
    /// when a template changes. Empty for `serve`, which compares no inputs.
    mail_files: Vec<(String, Vec<u8>)>,
    /// The settings of the packages as the start resolved them: the pool gets them with the catalogue.
    pub package_config: Arc<PackageConfig>,
}

/// The most bytes of a file of `<app>/mail/` that [`mail_files`] keeps: one over the limit of the loader.
const MAIL_FILE_READ: u64 = 64 * 1024 + 1;

/// The files of `<app>/mail/` as the dev session watches them (canonical paths), and their name and bytes: exactly the
/// entries that the loader reads (its own list, [`ferrobase_mail::templates::template_entries`]: no dot file, no backup,
/// at most its cap). Only a regular file is opened, so a FIFO cannot block the load; any other entry is kept with no
/// bytes, and the load of the templates refuses it by name. When the list cannot be made (too many entries, or the
/// directory cannot be read) it is empty, and the load gives the error. Sorted by name.
fn mail_files(app_dir: &Path) -> (Vec<PathBuf>, Vec<(String, Vec<u8>)>) {
    use std::io::Read as _;
    let Ok(entries) = ferrobase_mail::templates::template_entries(&app_dir.join("mail")) else { return (Vec::new(), Vec::new()) };
    entries
        .into_iter()
        .map(|path| {
            let mut bytes = Vec::new();
            let regular = std::fs::symlink_metadata(&path).is_ok_and(|kind| kind.file_type().is_file());
            if regular && let Ok(file) = std::fs::File::open(&path) {
                let _ = file.take(MAIL_FILE_READ).read_to_end(&mut bytes);
            }
            let name = path.file_name().map_or_default(|name| name.to_string_lossy().into_owned());
            (std::fs::canonicalize(&path).unwrap_or(path), (name, bytes))
        })
        .unzip()
}

impl BackendInputs {
    /// Evaluates the schemas, builds the server module with the checks of `build` for the generated types (it writes
    /// nothing in the app), loads it once in a scratch pool (the check of `build`), and reads the migration files. The path of `dev`; `serve` takes its server module from its build ([`BackendInputs::of_build`]).
    ///
    /// # Errors
    ///
    /// The errors of `serve` before it opens the database: an app that does not load, server code that does not
    /// build or load, migrations that cannot be read.
    pub(crate) async fn load(
        app_dir: &Path,
        manager_roles: &crate::core_package::ManagerRoles,
        rust: RustPackages,
        package_config: Arc<PackageConfig>,
        operator: &[PackageRow],
        data: Option<&Path>,
        loaded_memory_max: usize,
    ) -> anyhow::Result<BackendInputs> {
        let mut read = BTreeSet::new();
        BackendInputs::load_reading(app_dir, &mut read, manager_roles, rust, package_config, operator, data, loaded_memory_max).await
    }

    /// As [`BackendInputs::load`]; `read` gets each file that the bundles read, also when the load fails (the dev
    /// session watches them, so that their fix loads the backend again). `manager_roles` go into the core rules (1c) and
    /// the audit set.
    /// `operator` is the rows of `_packages` of the data directory (ruling 36 of plan 4c), or `&[]` with no data directory.
    /// The check load runs under `loaded_memory_max` bytes, the most loaded size of the backend that the caller starts
    /// (G148).
    ///
    /// # Errors
    ///
    /// As [`BackendInputs::load`].
    #[expect(clippy::too_many_arguments, reason = "the inputs of one load; a struct for one caller adds nothing")]
    pub(crate) async fn load_reading(
        app_dir: &Path,
        read: &mut BTreeSet<PathBuf>,
        manager_roles: &crate::core_package::ManagerRoles,
        rust: RustPackages,
        package_config: Arc<PackageConfig>,
        operator: &[PackageRow],
        data: Option<&Path>,
        loaded_memory_max: usize,
    ) -> anyhow::Result<BackendInputs> {
        // Watched also when a later step fails, so that the fix of a template loads the backend again.
        let (watched, mail_files) = mail_files(app_dir);
        read.extend(watched);
        let app = App::load_with_files(app_dir, read, manager_roles, rust, operator, data).await?;
        let bundle = build_server(&app, read, loaded_memory_max).await?;
        let migrations = migrations_of(&app)?;
        let templates = load_templates(&app)?;
        Ok(BackendInputs { app, bundle, migrations, read: read.clone(), templates, mail_files, package_config })
    }

    /// The inputs of `serve`: the app, the server module of its build (`bundle`), and the migrations. Nothing is read
    /// for a watch.
    ///
    /// # Errors
    ///
    /// Migrations that cannot be read. `templates` is [`load_templates`] of `app`, which `serve` runs before its builds,
    /// so that a bad template stops the start before the long steps.
    pub(crate) fn of_build(
        app: App,
        bundle: Bundle,
        templates: Arc<Templates>,
        package_config: Arc<PackageConfig>,
    ) -> anyhow::Result<BackendInputs> {
        let migrations = migrations_of(&app)?;
        Ok(BackendInputs { app, bundle, migrations, read: BTreeSet::new(), templates, mail_files: Vec::new(), package_config })
    }

    /// The same inputs with `app` and `bundle` of a grant change (plan 4f, ruling 27): each other field is kept.
    pub(crate) fn with_grants(&self, app: App, bundle: Bundle) -> BackendInputs {
        BackendInputs {
            app,
            bundle,
            migrations: self.migrations.clone(),
            read: self.read.clone(),
            templates: self.templates.clone(),
            mail_files: self.mail_files.clone(),
            package_config: self.package_config.clone(),
        }
    }

    /// True when the compiled schemas, the server module (its code and its map), the stored step modules, the build
    /// identity that server code reads and the list of migration files (package, name, text) are equal, and so are the
    /// files of `<app>/mail/` that the loader reads (their names and bytes: a changed, new or removed template is a
    /// change).
    pub(crate) fn same_as(&self, other: &BackendInputs) -> bool {
        self.app.compiled == other.app.compiled
            && (&self.bundle.modules, &self.bundle.packages) == (&other.bundle.modules, &other.bundle.packages)
            && self.bundle.step_modules == other.bundle.step_modules
            && self.bundle.grants == other.bundle.grants
            && self.bundle.build == other.bundle.build
            && self.bundle.route_memory == other.bundle.route_memory
            && migration_files(&self.migrations) == migration_files(&other.migrations)
            && self.mail_files == other.mail_files
            && self.package_config == other.package_config
    }

    /// True when both have the same migration files by (package, name): no migration file is new or gone (the bytes
    /// can differ).
    pub(crate) fn same_migration_names(&self, other: &BackendInputs) -> bool {
        let names = |inputs: &BackendInputs| -> Vec<(String, String)> {
            migration_files(&inputs.migrations).into_iter().map(|(package, name, _)| (package, name.to_string())).collect()
        };
        names(self) == names(other)
    }
}

/// The templates of auth and the files of `<app>/mail/` (plan 1e-3, ruling 5). `ferrobase build` runs the same load.
///
/// # Errors
///
/// A template that the rules refuse: the message names the file and the line.
pub(crate) fn load_templates(app: &App) -> anyhow::Result<Arc<Templates>> {
    let dir = app.dir.join("mail");
    Ok(Arc::new(Templates::load(Some(&dir), ferrobase_auth::mail::AUTH_TEMPLATES)?))
}

/// Each migration file as (package, name, checksum), sorted. The checksum covers the data step of the file too.
pub(crate) fn migration_files(migrations: &[PackageMigrations]) -> Vec<(String, &str, String)> {
    let mut files: Vec<(String, &str, String)> = migrations
        .iter()
        .flat_map(|package| package.files.iter().map(|file| (package.package.to_string(), file.name.as_str(), file_checksum(file))))
        .collect();
    files.sort_unstable();
    files
}

/// The schema version that a server of `app` has after its migrations. The ledger then holds exactly the migration files
/// of the set, so the version is that of `app.compiled` and these files; the builds define it for the client before the
/// database opens (the test `the_build_knows_the_schema_version` holds that it equals the version of `ready`).
///
/// # Errors
///
/// A migration directory that cannot be read.
pub(crate) fn schema_version_of(app: &App) -> anyhow::Result<String> {
    let migrations = migrations_of(app)?;
    let ledger: Ledger =
        migration_files(&migrations).into_iter().map(|(package, name, checksum)| (package, name.to_string(), checksum)).collect();
    Ok(schema_version::schema_version(&app.compiled, &ledger))
}

/// The rows of the migration ledger as (package, file name, checksum), in order of package and file name.
pub(crate) type Ledger = Vec<(String, String, String)>;

/// A backend that runs: the hub has the database and the server code; the pool is attached to the database, and the
/// job runner runs.
pub(crate) struct Backend {
    /// The sync hub, attached to the database.
    pub hub: Arc<Hub>,
    /// The database.
    pub database: Arc<Database>,
    /// The pool of the server code: the guards and hooks of a client batch, the `after` hooks and the jobs run on it.
    pub pool: Arc<Pool>,
    /// The job runner: its drop stops it, before the database stops.
    pub jobs: Arc<Jobs>,
    /// The after runner (ruling 8 of g88): it runs the `after` rows that the commits store. Its drop stops it, before the
    /// database stops; a run that the drop cuts runs again at the next start.
    pub after: Arc<Jobs>,
    /// The scheduler of the cron: it enqueues jobs, so it stops before the job runner. `None` for the backend of a seed run:
    /// a cron fire is the time of the system, and a seed run has none.
    pub cron: Option<Arc<Cron>>,
    /// The schema version that the hub gives its clients.
    pub schema_version: String,
    /// The migration ledger after the start: the reload of `serve` compares a new build with it.
    pub ledger: Ledger,
    /// The `seq` of the database when the backend started.
    pub seq: u64,
    /// The auth service of the database (part 1c): the hub checks each `hello` token with it, and its routes serve
    /// `/api/auth`.
    pub auth: Arc<Auth>,
    /// The files service: its references and blobs are swept, and its temp directory is empty, when the backend starts.
    pub files: Arc<Files>,
    /// The mail of the backend: the capture file or the SMTP sender, and the templates.
    pub mail: Arc<MailService>,
    /// The push of the backend: the one `Pusher` of the process, the devices of auth and the rate.
    pub push: Arc<PushService>,
    /// The one convert service of the process or of the dev session, which the pools of this backend use. An in-place
    /// seed run takes it too (`live_handles`).
    pub convert: Arc<ferrobase_convert::service::Convert>,
    /// The org gate of this backend (ruling 24 of plan mail-2): one background conversion of the org at a time. It is
    /// made one time here, and each `PackageConvert` of the org gets a clone of it: a start of the Rust packages keeps
    /// it, and another backend (another org of a shard) has its own.
    pub convert_background: ferrobase_convert::service::BackgroundGate,
    /// The one thumbnail work of the process or of the dev session: the thumbnail route and server code share it.
    pub thumbs: Arc<ThumbWork>,
    /// The Rust packages that run on this backend. `None` from [`finish_backend`]: `dev` starts them after the backend
    /// (they start asynchronously), and its stop ends them before the pool, the jobs and the database. `serve` keeps its own.
    pub rust: Option<RustRunning>,
    /// The JS listeners that run on this backend (plan 3c-2, Task 8). `None` from [`finish_backend`]: `dev` starts them
    /// with its Rust packages, on the pool of this backend, and its stop ends them before the Rust packages, the pool and
    /// the database. `serve` keeps its own.
    pub js_listeners: Option<crate::listener_service::JsListeners>,
    /// The functions of the Rust packages that a client calls over the socket. The call service of the hub reads this table;
    /// the start of the Rust packages (of `serve` and of `dev`) fills it. It is a field of the backend, so a new backend of
    /// `dev` starts with no function of the old one.
    pub rust_functions: RustFunctions,
    /// The channels of the Rust packages, as [`Backend::rust_functions`]: the channel service of the hub reads this table,
    /// and the start of the Rust packages fills it.
    pub rust_channels: RustChannels,
    /// The after-append triggers of the Rust packages, declared by [`finish_backend`]; the start of the packages turns
    /// each one on or off.
    pub yjs_triggers: RustYjsTriggers,
    /// The Rust packages that started, as [`Backend::rust_functions`]: the offboard source of the auth service of this
    /// backend reads this table, and the start of the Rust packages fills it.
    pub started_packages: StartedPackages,
    /// The delivery of a server publish to the hub of this backend: each pool of the backend gets it, also the pool of an
    /// operation of `serve`, and each Rust package publishes through it.
    pub channels: Arc<HubChannels>,
    /// The call service that the hub of a `dev` backend has, which the v1 data API of `dev` uses too. `NoCalls` until
    /// [`start_backend_with`] attaches it; `serve` keeps its own.
    pub calls: Arc<dyn ferrobase_sync::calls::Calls>,
    /// The cell of the changes of `users`: the stop waits until its worker has handled each batch, before the database
    /// stops. Without the wait an effect can write while the writer stops, and it fails with a `storage` error.
    pub user_changes: Arc<UserChanges>,
}

/// The longest time that the stop of a backend ([`Backend::stop_until`]) waits for the sync sockets and the database.
pub(crate) const STOP_LIMIT: Duration = Duration::from_secs(30);

/// Why the stop of a backend of `dev` (`Backend::stop_until`) or of an instance (`Instance::close`) failed. After it the
/// data directory must not open again in the process: the old database can still commit.
#[derive(Debug, thiserror::Error)]
pub enum StopError {
    /// A connection task of the hub did not end in the limit.
    #[error("the sync connections did not end in {} s", STOP_LIMIT.as_secs())]
    Sockets,
    /// The writer thread or a read of the database did not end in the limit.
    #[error("the database did not stop in {} s: a write or a read still runs", STOP_LIMIT.as_secs())]
    Database,
    /// The writer thread of the database, or the thread that stopped it, panicked.
    #[error("the database did not stop cleanly: a thread of it panicked")]
    Panicked,
    /// The services of a Rust package did not end in the limit.
    #[error("the services of a Rust package did not stop in {} s", STOP_LIMIT.as_secs())]
    Packages,
    /// The close of an instance failed: the database did not close in order, or a blocking step of the stop (the
    /// database, the pool, the log) did not end. The text says which.
    #[error("{0}")]
    Close(String),
}

/// The longest wait of a restart for the JS calls of the old code: half of [`STOP_LIMIT`], so the steps after it keep the
/// other half. A restart is never refused because of listeners (spec 8.9): at the end of the wait the calls are cut.
pub(crate) const SWAP_LIMIT: Duration = Duration::from_secs(STOP_LIMIT.as_secs() / 2);

/// Why a backend stops: the close code and reason that its sync sockets get.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stop {
    /// A new backend starts in the process: 1012, "the server restarts".
    Restart,
    /// The server stops and starts no backend again (the end of `ferrobase dev`): 1001, "going away".
    Final,
}

impl Stop {
    /// The close code and reason of the sync sockets.
    fn close(self) -> (u16, &'static str) {
        match self {
            Stop::Restart => (CLOSE_SERVICE_RESTART, "the server restarts"),
            Stop::Final => (CLOSE_GOING_AWAY, "the server stops"),
        }
    }
}

impl Backend {
    /// The handles that an in-place seed run uses (ruling 39): owned, so that the run outlives the borrow of the backend.
    pub(crate) fn live_handles(&self) -> crate::seed_run::LiveHandles {
        crate::seed_run::LiveHandles {
            database: self.database.clone(),
            auth: self.auth.clone(),
            files: self.files.clone(),
            mail: self.mail.clone(),
            push: self.push.clone(),
            convert: self.convert.clone(),
            thumbs: self.thumbs.clone(),
            jobs: self.jobs.clone(),
            after: self.after.clone(),
            timer: self.pool.hook_timer(),
        }
    }

    /// Closes each sync socket with the code of `stop` and stops the database (its writer thread and its readers), so
    /// that the same data directory can open again in the process. It waits until `limit` ends: the dev session gives
    /// the end of [`STOP_LIMIT`] (and a test hook that fires it), a test of this file gives a limit that it fires.
    ///
    /// # Errors
    ///
    /// [`StopError`]: the backend did not stop, and its data directory must not open again in the process.
    pub(crate) async fn stop_until(self, stop: Stop, limit: impl Future<Output = ()>) -> Result<(), StopError> {
        self.stop_with_cut(stop, limit, tokio::time::sleep).await
    }

    /// As [`Backend::stop_until`]; at a restart, the wait for the JS calls of the old code ends at `cut(bound)`. The bound
    /// is the smaller of `listeners.callLimitMs` and [`SWAP_LIMIT`], and `cut` is `tokio::time::sleep` in the product
    /// (the test hooks of `dev` end it before its time, or take it from the clock). At its end the calls that still run
    /// are cut as at a stop, and the restart goes on.
    ///
    /// # Errors
    ///
    /// As [`Backend::stop_until`].
    pub(crate) async fn stop_with_cut<C: Future<Output = ()>>(
        self,
        stop: Stop,
        limit: impl Future<Output = ()>,
        cut: impl FnOnce(Duration) -> C,
    ) -> Result<(), StopError> {
        tokio::pin!(limit);
        let (code, reason) = stop.close();
        let Backend { hub, database, pool, jobs, after, cron, auth, files, mail, push, rust, js_listeners, user_changes, .. } = self;
        let _writer = WriterStop::new(&hub);
        tokio::select! {
            biased;
            () = hub.close_all(code, reason) => {}
            () = &mut limit => return Err(StopError::Sockets),
        }
        // The JS listeners use the pool and the database, so they end before both, as in `serve`. A restart is the swap of
        // `dev` (spec 8.9, 8.13): an idle connection gets the close reply at once, and a busy one closes when its call ends,
        // for at most the smaller of `listeners.callLimitMs` and `SWAP_LIMIT`; then the rest is cut and the restart goes on
        // (it is never refused because of listeners). The final stop is the stop of spec 8.9: a call in flight is cut at
        // the grace time of the listen layer.
        if let Some(js_listeners) = js_listeners {
            match stop {
                Stop::Restart => {
                    let bound = js_listeners.call_limit().min(SWAP_LIMIT);
                    js_listeners.swap_stop(cut(bound)).await;
                }
                Stop::Final => js_listeners.stop().await,
            }
        }
        // The services of the Rust packages use the database and the pool: they end before both.
        if let Some(rust) = rust {
            tokio::select! {
                biased;
                () = rust.stop() => {}
                () = &mut limit => return Err(StopError::Packages),
            }
        }
        // Each mail that still waits for a worker is logged as dropped (1c review 22, item 4); the service holds the
        // database, so it goes before the stop of the database. Other holders of the service (the hub's authenticator, a
        // route request in flight) can outlive this drop; the pool's key of tokens and codes does not, as it is weak.
        auth.close_mail();
        drop(auth);
        // The sender ends its runtime without a wait (`shutdown_background`), so this drop blocks no worker.
        drop(mail);
        // A send in progress ends with its call: the service has no task to end.
        drop(push);
        // This is one holder of the files service. The pool (`files` of server code) keeps one until its drop below, and the
        // file router of `serve` and `dev` holds it too; the trim task has ended before this stop (its `TrimGuard` aborts
        // it). None of them stops the database: `database.shutdown()` below does not wait for the count of its holders.
        drop(files);
        // No connection is left; the hub gives the pool back, so that the drop below is its last.
        hub.attach_server_code(Arc::new(ferrobase_data::NoServerCode));
        hub.attach_calls(Arc::new(ferrobase_sync::calls::NoCalls));
        // The runner stops first, so that it claims no job; a run that it cuts stays `running`, and the next start
        // recovers it (spec 11.5 of part 3). The scheduler stops before it: it only enqueues jobs. The after runner stops
        // with it, in the same way.
        drop(cron);
        drop(jobs);
        drop(after);
        // The effects of the `users` changes of the last commits (a seed or a job that deletes a user) write through the
        // writer: they end before it stops. A row that is left goes at the next start.
        tokio::select! {
            biased;
            () = user_changes.settled() => {}
            () = &mut limit => return Err(StopError::Database),
        }
        // `shutdown` waits for the writer thread and for each read that runs, and the drop of the pool joins its threads:
        // not on an async worker thread. At the limit the thread goes on, with no one to wait for it.
        let shutdown = ferrobase_log::spawn_blocking(move || {
            let stopped = database.shutdown();
            drop(pool);
            stopped
        });
        tokio::select! {
            biased;
            ended = shutdown => match ended {
                Ok(Ok(())) => Ok(()),
                Ok(Err(WriterPanicked)) | Err(_) => Err(StopError::Panicked),
            },
            () = &mut limit => Err(StopError::Database),
        }
    }
}

/// Stops the Yjs writer of a backend at its drop. The backend holds it until it is given up: at a stop, and at a start
/// that fails. The runtime can end then while its tasks (a connection that a client keeps open, a job runner) still hold
/// the rooms, and the writer must not report that as its death.
pub(crate) struct WriterStop(Arc<Rooms>);

impl WriterStop {
    pub(crate) fn new(hub: &Hub) -> WriterStop {
        WriterStop(hub.rooms().clone())
    }
}

impl Drop for WriterStop {
    fn drop(&mut self) {
        self.0.stop_writer();
    }
}

/// What `shutdown_within` waits on: the end of the thread that stops the database.
type ShutdownEnd = std::sync::mpsc::Receiver<Result<(), WriterPanicked>>;

/// Stops `database` on a thread of its own and waits for it with `wait` ([`STOP_LIMIT`] in the product; a test gives a
/// wait that it ends): the failure path of `start_backend`, which is not async. At the limit the thread goes on, with no
/// one to wait for it.
fn shutdown_within(
    database: Arc<Database>,
    wait: impl FnOnce(&ShutdownEnd) -> Result<Result<(), WriterPanicked>, std::sync::mpsc::RecvTimeoutError>,
) -> Result<(), StopError> {
    let (ended, end) = std::sync::mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        // A send to a wait that gave up at its limit has no one to read it.
        let _ = ended.send(database.shutdown());
    });
    match wait(&end) {
        Ok(Ok(())) => Ok(()),
        // The thread ended with no answer only when it panicked.
        Ok(Err(WriterPanicked)) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(StopError::Panicked),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(StopError::Database),
    }
}

/// The set before a migration (ruling 11): `serve` gives it; `dev` and `test-server` give `None`.
#[derive(Debug, Clone)]
pub(crate) struct PreMigration {
    /// `<data>/backups/pre-migration`.
    pub(crate) root: PathBuf,
    /// The sets that the prune keeps: 10.
    pub(crate) keep: usize,
}

/// The sets that the prune keeps in `<data>/backups/pre-migration` (ruling 15 of part 4c: each operation makes a set).
pub(crate) const PRE_MIGRATION_KEEP: usize = 10;

/// Why a backend did not start, by what the database is now.
pub(crate) enum StartFailure {
    /// Before the migrations were committed: the database is as it was.
    Unchanged(anyhow::Error),
    /// After the migrations were committed, the tables do not match the schemas. The text has each difference and the
    /// command.
    Shape(String),
    /// After the migrations were committed, another step failed.
    After(anyhow::Error),
    /// A step failed (the first field), and then the database that opened did not stop: the data directory must not
    /// open again in the process.
    NotStopped(Box<StartFailure>, StopError),
    /// The thread of the start panicked (the text of the panic): its database can be open and in any state, so the data
    /// directory must not open again in the process, as after [`StartFailure::NotStopped`].
    Panicked(anyhow::Error),
}

impl StartFailure {
    /// The error of `serve`.
    pub(crate) fn into_error(self) -> anyhow::Error {
        match self {
            StartFailure::Unchanged(error) | StartFailure::After(error) | StartFailure::Panicked(error) => error,
            StartFailure::Shape(text) => anyhow::anyhow!("{text}"),
            StartFailure::NotStopped(failure, stop) => failure.into_error().context(stop.to_string()),
        }
    }
}

/// The start sequence of `serve` with no web build and no listener: load the server code into the pool, open, migrate,
/// make the auth tables, compare, attach, open the auth service, start the job runner. A database that opened is
/// stopped again when a later step fails, so that a next start in the process can open it.
///
/// # Errors
///
/// [`StartFailure`], by what the database is now.
#[cfg(test)]
pub(crate) fn start_backend(inputs: &BackendInputs, data: &Path, auth: &AuthInputs, settings: &Settings) -> Result<Backend, StartFailure> {
    let convert = Arc::new(crate::convert_settings::service_of(settings.convert).map_err(StartFailure::Unchanged)?);
    let shared = SharedWork { convert, thumbs: Arc::new(ThumbWork::new()) };
    start_backend_with(inputs, data, auth, settings, &ferrobase_js::EngineCounts::new(), &shared, |_| {})
}

/// `start_backend` that gives the database to `opened` as soon as it is open, before its migrations: the dev session
/// keeps a weak reference to it, so that a last close at a second signal reaches a start that still runs (review 29).
/// It blocks (the load of the pool, the writer): the dev session runs it on a blocking thread, inside the runtime that
/// runs the job runner. The pool gets the engine counts `counts` of the session or the command that starts it.
pub(crate) fn start_backend_with(
    inputs: &BackendInputs,
    data: &Path,
    auth: &AuthInputs,
    settings: &Settings,
    counts: &Arc<ferrobase_js::EngineCounts>,
    shared: &SharedWork,
    opened: impl FnOnce(&Arc<Database>),
) -> Result<Backend, StartFailure> {
    let timer = crate::hook_timer(settings);
    // Before the database opens: a bundle that does not load leaves it as it was.
    let pool_settings =
        inputs.app.pool_settings(settings.server_code.pool(), inputs.package_config.clone(), counts).map_err(StartFailure::Unchanged)?;
    let pool = Pool::start_with_timer(inputs.bundle.clone(), Arc::new(inputs.app.schema.clone()), pool_settings, timer.clone())
        .with_context(|| format!("the server code of {} failed to load", inputs.app.dir.display()))
        .map_err(StartFailure::Unchanged)?;
    let mut opened_backend = open_backend(inputs, data, settings, pool, timer)?;
    // Each backend start of `dev` marks its database as a development database (ruling 17).
    opened_backend.dev_mark = true;
    opened(&opened_backend.database);
    // `dev` always captures its mail (plan 1e-3, ruling 10): a mail value in the settings is not used here, so a dev
    // server never sends a mail out of the machine.
    // `dev` always uses the local store (plan 1e-5, ruling 18): a dev run never needs a bucket, whatever the env holds.
    let files = FileSettings { store: StoreChoice::Local, s3_keys_unused: false, ..settings.files.clone() };
    // `dev` always captures its push (plan 1e-7, ruling 7), as its mail.
    // `dev` keeps no captured mail in memory (plan test-e2e, owner answer 1): the mails hold live links and tokens. A `dev`
    // start has no harness, so `mail_kept` gives `None`: the one rule of `test_server::mail_kept` and its test cover it.
    let keep_mail = crate::test_server::mail_kept(settings);
    let SharedWork { convert, thumbs } = shared;
    let with =
        ServiceSettings { files: &files, mail: &MailSettings::default(), push: &PushSettings::default(), convert, thumbs, keep_mail };
    let mut backend = finish_backend(opened_backend, inputs, auth, &with, None)?;
    // A `call` frame of a dev socket runs a function of this backend, as on `serve`. A rebuild starts a new backend with its
    // own hub and pool, so the source is the pool of this one.
    let pool = backend.pool.clone();
    let code: Arc<dyn ferrobase_data::ServerCode> = pool.clone();
    let source: crate::calls_service::PoolSource = Arc::new(move || Some(pool.clone()));
    let authenticator = Arc::new(ferrobase_auth::AuthAuthenticator::new(backend.auth.clone()));
    // A `chsub` of a dev socket reads the channels of this backend's pool, then those of its Rust packages, with the limits
    // of a route call.
    backend.hub.attach_channels(Arc::new(
        LiveChannels::new(source.clone(), authenticator.clone(), &settings.server_code.routes())
            .with_rust(backend.rust_channels.clone())
            .with_code(code.clone()),
    ));
    // The v1 data API of `dev` calls the same service (plan remote-cli-1, Task 13).
    backend.calls = Arc::new(
        crate::calls_service::LiveCalls::new(source, authenticator, &settings.server_code.routes())
            .with_rust(backend.rust_functions.clone())
            .with_code(code),
    );
    backend.hub.attach_calls(backend.calls.clone());
    Ok(backend)
}

/// A backend whose database is open and has not run its migrations ([`open_backend`]).
pub(crate) struct OpenedBackend {
    pub(crate) hub: Arc<Hub>,
    pub(crate) database: Arc<Database>,
    pub(crate) pool: Arc<Pool>,
    db_dir: PathBuf,
    jobs: ferrobase_js::JobSettings,
    /// `--migration-step-limit-ms`.
    step_limit: Duration,
    /// The changes of `users` that the database gives (rulings R-c and R-f of 1c): the cell keeps them until the auth
    /// service opens (`UserChanges::attach`).
    user_changes: Arc<UserChanges>,
    /// True for the backend of a fresh seed run (`Settings::seed`) and of `ferrobase seed` on a database: it starts no
    /// scheduler.
    pub(crate) seeded: bool,
    /// What ends the waits of the scheduler: the clock of `test-server` with `test.cron = held` is held, each other is not.
    cron_waits: ferrobase_js::CronWaits,
    /// True when `finish_backend` writes the mark `_meta('dev', 1)` after the migrations: a fresh seed run and each backend
    /// start of `dev` (ruling 17).
    pub(crate) dev_mark: bool,
    /// The pool source of the job runner and the scheduler: `serve` sets the source of its live generation; with none, they
    /// run on the pool of this backend.
    pub(crate) source: Option<ferrobase_js::JobsPoolSource>,
    /// The delivery of a server publish to `hub`, with the bound `channels.maxMessageBytes`.
    pub(crate) channels: Arc<HubChannels>,
    /// The triggers of the Rust packages, checked before the database opened.
    rust_triggers: Vec<CheckedTrigger>,
}

/// The services of a backend that a pool gets (ruling 41 of plan 4c): the start attaches them to its pool, and a live
/// operation to the pool of the new set.
pub(crate) struct Services {
    pub(crate) database: Arc<Database>,
    pub(crate) auth: Arc<Auth>,
    pub(crate) files: Arc<Files>,
    pub(crate) mail: Arc<MailService>,
    pub(crate) push: Arc<PushService>,
    pub(crate) channels: Arc<dyn AppChannels>,
    /// The one convert service of the process (`serve`) or of the dev session: each backend and each live operation
    /// shares it, so there is one set of places.
    pub(crate) convert: Arc<ferrobase_convert::service::Convert>,
    /// The hub of the backend, whose rooms serve the `yjs` functions.
    pub(crate) hub: Arc<Hub>,
    /// The after-append triggers of the Rust packages: one table for each pool of the backend.
    pub(crate) yjs_triggers: RustYjsTriggers,
    /// The thumbnail work of the thumbnail route, which `files.get` with `thumb` shares.
    pub(crate) thumbs: Arc<ThumbWork>,
}

/// The work that each backend of one process or dev session shares.
#[derive(Clone)]
pub(crate) struct SharedWork {
    /// The one convert service: one set of places.
    pub(crate) convert: Arc<ferrobase_convert::service::Convert>,
    /// The one thumbnail work: one set of decode limits for the thumbnail route and server code.
    pub(crate) thumbs: Arc<ThumbWork>,
}

/// Gives `pool` the services of the backend (ruling 41 of plan 4c): the database, push, the secrets of the packages of
/// `app`, the key of tokens and codes, files, mail, the delivery of channels and convert. `finish_backend` and step 4 of
/// a live operation call it. The hub's server code is not set here: `serve` gives the hub the pool of its live
/// generation (`LiveCode`), so the pool of an
/// operation reaches the hub only at the swap.
pub(crate) fn attach_services(pool: &Arc<Pool>, services: &Services, app: &App) {
    pool.attach(services.database.clone());
    pool.attach_push(services.push.clone());
    // `secrets.get` of server code and `PackageContext::secret` of a Rust package read the stored secrets at each call.
    pool.attach_package_secrets(Arc::new(AuthPackageSecrets::new(&services.auth, app)));
    // The keys of `tokens` and `codes` are sub-keys of the master key of the service (plan 3b, ruling 23): there is no key
    // file of their own. A route that runs before this point cannot, because the hub takes no connection yet.
    pool.attach_token_key(Arc::new(MasterTokenKey::of(&services.auth)));
    pool.attach_files(services.files.clone());
    // The clock of the system: the database of a seed run has a clock that does not move, so a wait on it would not end.
    pool.attach_thumbs(Arc::new(AppThumbService { work: services.thumbs.clone(), clock: Arc::new(ferrobase_data::SystemClock) }));
    // The pool holds the mail of server code; the sender ends when the pool and the backend both let it go.
    pool.attach_mail(services.mail.clone());
    // `ctx.auth.events` of a route call and an rpc call reads the audit log for the caller (the read by managers, Task 4).
    pool.attach_auth_events(Arc::new(crate::auth_events_service::AuthEventsService::of(&services.auth)));
    // The checks and the mail of an email-proof code, and class T of a redeem in a route call (the package-sessions
    // design). The code mail goes through the app mail, with its limits.
    pool.attach_sessions(Arc::new(crate::package_sessions_service::PackageSessionsService::of(&services.auth, services.mail.clone())));
    // `auth.admin.remove` and `auth.removeSelf` of a route, an rpc and a listener call delete as the user of the call.
    pool.attach_auth_delete(Arc::new(crate::auth_delete_service::AuthDeleteService::of(&services.auth)));
    // `channels.publish` of server code goes to the hub of the backend (ruling 4 of plan 2d-2).
    pool.attach_channels(services.channels.clone());
    // Each generation's pool gets the same one convert service, so all of them share its set of places.
    pool.attach_convert(Arc::new(crate::convert_bridge::AppConvertService(services.convert.clone())));
    crate::yjs_service::attach_with(pool, &services.hub, &services.database, services.yjs_triggers.clone());
}

/// Starts the pool of the server code `bundle` with `settings` and the timer of its limits, on the blocking pool: each
/// runtime loads the module and the table is checked against `schema`. A load that fails, two loads that differ, or a
/// registration for a collection that the schema does not have stop the caller here.
///
/// # Errors
///
/// The load of the server code failed, or its task did not end.
pub(crate) async fn start_pool(
    bundle: Bundle,
    schema: Schema,
    settings: PoolSettings,
    timer: Arc<dyn HookTimer>,
) -> anyhow::Result<Arc<Pool>> {
    ferrobase_log::spawn_blocking(move || Pool::start_with_timer(bundle, Arc::new(schema), settings, timer))
        .await
        .context("the load of the server code did not end")?
        .context("the server code failed to load")
}

/// The first steps of a start after the pool loaded: the hub, and the database open with the listener of its commits
/// (the hub's, then the `after` listener of `pool`) and the settings of the writer. `timer` is the timer of the limits
/// of the pool, which the writer gets too.
///
/// # Errors
///
/// [`StartFailure::Unchanged`]: the database directory cannot be made, or the database does not open.
pub(crate) fn open_backend(
    inputs: &BackendInputs,
    data: &Path,
    settings: &Settings,
    pool: Arc<Pool>,
    timer: Arc<dyn HookTimer>,
) -> Result<OpenedBackend, StartFailure> {
    open_backend_checking(inputs, data, settings, pool, timer, false)
}

/// `--test-hold-yjs-append`: the writer waits in its first Yjs append, just before the commit, for a line on stdin (or
/// the end of stdin).
#[cfg(feature = "test-support")]
fn wait_for_stdin_in_yjs_append() {
    tracing::info!(event = "yjs_append_held", "yjs_append_held");
    // A failed read ends the wait too.
    let _ = std::io::stdin().read_line(&mut String::new());
}

/// The limits of the hub from the settings of the start: the connections, the calls, the times, the rows and the keys
/// `channels.*` and `yjs.*`.
fn hub_limits(settings: &Settings) -> Limits {
    let Settings { sync, server_code, .. } = settings;
    Limits {
        max_connections: sync.max_connections,
        max_connections_per_user: sync.max_connections_per_user,
        max_closing_sockets: sync.max_closing_sockets,
        max_calls_in_flight: sync.max_calls_in_flight,
        // `ready.limits.callLimitMs` is the longest time that a call can take: the wall backstop (ruling 16 of g88).
        call_limit: server_code.call_wall_limit,
        ping_interval: sync.ping_interval,
        idle_timeout: sync.idle_timeout,
        aggregate_interval: sync.aggregate_interval,
        snapshot_rows: sync.row_limits.snapshot_rows,
        delta_entries: sync.row_limits.delta_entries,
        max_channels: sync.channels.max_subscriptions,
        channel_message_bytes: sync.channels.max_message_bytes,
        channel_publish_per_second: sync.channels.publish_per_second,
        channel_queue: sync.channels.queue_messages,
        yjs: sync.yjs.limits.clone(),
        ..Limits::default()
    }
}

/// [`open_backend`], with the checks of the generation of the hub on or off (`HubConfig::generation_checks`, ruling 19 of
/// plan 4c): `serve` has them; `dev`, `test-server` and a seed run have none (spec 18).
///
/// # Errors
///
/// As [`open_backend`].
pub(crate) fn open_backend_checking(
    inputs: &BackendInputs,
    data: &Path,
    settings: &Settings,
    pool: Arc<Pool>,
    timer: Arc<dyn HookTimer>,
    generation_checks: bool,
) -> Result<OpenedBackend, StartFailure> {
    // The native side is `serve`'s, before the backend starts (`ota::release_at_start`); the test seams are `serve`'s.
    let Settings { retention, sync, storage, server_code, harness, seed, .. } = settings;
    let limits = hub_limits(settings);
    // The database applies the row limits that the hub tells a client in `ready`.
    let row_limits = limits.row_limits();
    let hub = Hub::with_config(HubConfig {
        limits,
        allowed_origins: sync.allowed_origins.clone(),
        local_origins: sync.local_origins,
        write_key_retention: retention.write_keys,
        generation_checks,
    });
    // A fresh seed run (ruling 7): one job at a time, and a job starts only when the after runner has no `after` row that
    // runs or is due.
    let jobs = match seed {
        Some(_) => ferrobase_js::JobSettings { concurrency: 1, wait_for_after: true, ..server_code.jobs() },
        None => server_code.jobs(),
    };
    // The commits store the `after` runs of the hooks of this pool (until the swap of an operation of `serve` publishes
    // the hooks of a new pool): the pool publishes them when the database is attached (ruling 4 of g88).
    // Each `users` change, by any path, reaches the auth service (rulings R-c and R-f of 1c). The database opens before
    // the service, so the cell keeps the changes until `attach`.
    let user_changes = UserChanges::new();
    let packages = access_of(&inputs.app).map_err(StartFailure::Unchanged)?;
    let mut options = Options {
        packages: Some(Arc::new(packages)),
        on_user_changes: user_changes.callback(),
        on_commit: hub.on_commit(),
        // A raise (rows changed with no `_seq`) closes each sync connection, so that each client takes snapshots.
        on_raise: hub.on_raise(),
        // The Yjs appends of a row transaction make each open room of their documents load again (ruling 14).
        on_yjs_append: hub.on_yjs_append(),
        // A new audit set changes the read rule of `audit`: each sync connection that reads it closes and takes snapshots.
        on_rules: hub.on_rules(),
        tombstone_retention: retention.tombstones,
        write_key_retention: retention.write_keys,
        failed_job_retention: jobs.failed_retention,
        durability: Durability::Normal,
        wal_ceiling: storage.wal_ceiling,
        readers: storage.readers,
        row_limits,
        hook_limits: server_code.hooks(),
        max_change_bytes: server_code.max_change_bytes,
        drain_chunk_rows: server_code.drain_chunk_rows,
        hook_timer: timer,
        ..Options::default()
    };
    #[cfg(feature = "test-support")]
    if settings.test.hold_yjs_append {
        options.yjs_append_hold = Some(Box::new(wait_for_stdin_in_yjs_append));
    }
    // `ferrobase test-server` moves the clock of the writer, so the jobs, the cron and the timers, and the clock of the
    // Yjs rooms (the delay of a `yjs.onAppend` trigger); the limits of the hooks stay on the timer (ruling 27).
    let cron_waits = harness.as_ref().map_or(ferrobase_js::CronWaits::Real, crate::test_server::Harness::cron_waits);
    if let Some(harness) = harness {
        options.clock = harness.clock.clone();
        hub.attach_clock(harness.clock.clone());
    }
    // A fresh seed run: the writer's ids and the clock of the jobs, the files and the timers come from the seed source
    // (`Database::open` refuses a source whose clock is not the clock of the options).
    if let Some(seed) = seed {
        options.clock = seed.clock();
        options.seed = Some(seed.clone());
    }
    // A ledger of an older Ferrobase (its built-in package was named `core`) stops every start here, on a read-only
    // connection: `Database::open` writes before the runner reads the ledger.
    if let Some(conn) = crate::operation::record::read_only(data).map_err(StartFailure::Unchanged)? {
        ferrobase_migrate::refuse_old_builtin_ledger(&conn)
            .map_err(|error| StartFailure::Unchanged(anyhow::anyhow!("{}: {error}", error.code())))?;
    }
    // Before the database opens: a wrong trigger of a Rust package leaves it as it was.
    let rust_triggers = rust_triggers_of(&inputs.app).map_err(StartFailure::Unchanged)?;
    let db_dir = data.join("db");
    // `Database::open` makes the directory itself, after its refusal of a cut restore: no directory is made before it.
    let database = Database::open(&db_dir, inputs.app.schema.clone(), options)
        .with_context(|| format!("cannot open the database in {}", db_dir.display()))
        .map_err(StartFailure::Unchanged)?;
    tracing::info!(db = %db_dir.display(), "database open");
    let channels = Arc::new(HubChannels::new(&hub, sync.channels.max_message_bytes, sync.channels.queue_messages));
    Ok(OpenedBackend {
        channels,
        hub,
        database: Arc::new(database),
        pool,
        db_dir,
        jobs,
        step_limit: server_code.migration_step_limit,
        user_changes,
        seeded: seed.is_some(),
        cron_waits,
        dev_mark: seed.is_some(),
        source: None,
        rust_triggers,
    })
}

/// The checked triggers of each installed Rust package, active or not (ruling 70).
fn rust_triggers_of(app: &App) -> anyhow::Result<Vec<CheckedTrigger>> {
    let mut triggers = Vec::new();
    for package in &app.packages {
        let Some(rust) = package.rust() else { continue };
        let checked = check_yjs_triggers(rust.decl().name, &rust.yjs_triggers(), &app.schema)
            .map_err(|error| anyhow::anyhow!("{}: {}", error.code, error.message))?;
        triggers.extend(checked);
    }
    Ok(triggers)
}

/// What [`finish_backend`] opens the services with: the settings of files, mail and push, the one convert service that
/// the backend shares, and the number of captured mails that the mail service keeps in memory (`MailService::open`):
/// `Some` only for a start of `ferrobase test-server` ([`crate::test_server::mail_kept`]).
#[derive(Clone, Copy)]
pub(crate) struct ServiceSettings<'a> {
    pub(crate) files: &'a FileSettings,
    pub(crate) mail: &'a MailSettings,
    pub(crate) push: &'a PushSettings,
    pub(crate) convert: &'a Arc<ferrobase_convert::service::Convert>,
    pub(crate) thumbs: &'a Arc<ThumbWork>,
    pub(crate) keep_mail: Option<usize>,
}

/// The last steps of a start: migrate, make the auth tables and set the guard, compare, read the schema version, attach
/// the hub and the pool to the database, open the auth service and give the hub its authenticator, and start the job
/// runner (its recovery of the runs that a stop cut first, spec 11.5 of part 3). A step that fails stops the database
/// again (with [`STOP_LIMIT`]).
///
/// # Errors
///
/// [`StartFailure`], by what the database is now.
pub(crate) fn finish_backend(
    opened: OpenedBackend,
    inputs: &BackendInputs,
    auth: &AuthInputs,
    with: &ServiceSettings<'_>,
    pre_migration: Option<&PreMigration>,
) -> Result<Backend, StartFailure> {
    let ServiceSettings { files: file_settings, mail: mail_settings, push: push_settings, convert, thumbs, keep_mail } = *with;
    let OpenedBackend {
        hub,
        database,
        pool,
        db_dir,
        jobs,
        step_limit,
        user_changes,
        seeded,
        cron_waits,
        dev_mark,
        source,
        channels,
        rust_triggers,
    } = opened;
    let steps = PoolDataSteps { pool: pool.clone(), limit: step_limit };
    let yjs_triggers = RustYjsTriggers::default();
    // A seed run (fresh or on a database) changes no package; a backend of `dev` names the deletion of its data (M4 of the
    // review of Task 13).
    let hint = match (seeded, dev_mark) {
        (true, _) => base_set::Hint::Seed,
        (false, true) => base_set::Hint::Dev,
        (false, false) => base_set::Hint::Serve,
    };
    let started_packages = StartedPackages::default();
    let started = after_open(inputs, &database, &db_dir, steps, pre_migration, hint).and_then(|(schema_version, ledger, seq)| {
        if dev_mark {
            mark_dev(&database).map_err(StartFailure::After)?;
        }
        hub.attach(database.clone(), schema_version.clone());
        // `attach` publishes the set of `after` hooks (g88). No hooked record write can commit between the open and here:
        // the migrations and their data steps write on the raw connection of the writer, with change capture off (no
        // hook runs), `mark_dev` writes a meta row, and no client or server code has the database yet (the hub has no
        // server code, and the pool gets the database only here). So no commit misses its `after` rows.
        pool.attach(database.clone());
        // The audit entries of the JS packages (registry `ferrobase.audit`), before the first write of a client or of server
        // code. The load checked them against this schema, so a refusal here is a bug: the start stops. The stamp is 0, the
        // number of the first live generation.
        ferrobase_js::audit::install(&pool, &database, 0).map_err(|error| {
            StartFailure::After(anyhow::anyhow!("the audit entries of the server code were not installed: {}", error.message))
        })?;
        hub.attach_server_code(pool.clone());
        // The seat check of a write with no session of its own (an auth path, a seed): this pool, held weakly. `serve`
        // replaces it with its live code.
        crate::seat_code::attach_pool(&database, &pool);
        // The start-up text pass writes rows, so it comes after `pool.attach`, the audit entries and the seat check.
        hub.write_stale_texts();
        // Synchronous, under the lock of the data directory: it opens the capture file or starts the sender.
        let credentials = AuthCredentials::new(PASSWORD_KEY);
        let hello = auth.settings.public_url.host_str().unwrap_or("localhost");
        let mail =
            MailService::open(mail_settings, &auth.data, inputs.templates.clone(), hello, credentials.clone(), database.clock(), keep_mail)
                .map_err(StartFailure::After)?;
        let service = open_auth(&database, &hub, auth, &user_changes, &mail).map_err(StartFailure::After)?;
        // Each backend runs user deletes (`serve`, `dev` and the seed runs): the CLI with no server opens no backend, so it
        // has no source and refuses them (plan offboard, F7). The start of the Rust packages fills the table of the source
        // later, and the stop of a package empties its part. The JS offboard hooks are those of this pool; `serve` sets the
        // source again with the server code of the live generation.
        let code = crate::seat_code::weak_pool_code(&pool);
        service.set_offboard(Arc::new(crate::offboard::InstanceOffboard::new(inputs.app.rust.clone(), started_packages.clone(), code)));
        // The sender reads the password from the service at its next send, and again when a secret changed (ruling 12).
        credentials.bind(&service);
        // Synchronous, under the lock of the data directory: it needs the service for the devices and the secrets. The
        // one `Pusher` of the backend is made here, and the routes and the pool share it.
        let push = PushService::open(push_settings, &auth.data, &service, database.clock()).map_err(StartFailure::After)?;
        let files = open_files(&database, &service, auth, file_settings).map_err(StartFailure::After)?;
        let services = Services {
            database: database.clone(),
            auth: service.clone(),
            files: files.clone(),
            mail: mail.clone(),
            push: push.clone(),
            channels: channels.clone(),
            convert: convert.clone(),
            hub: hub.clone(),
            yjs_triggers: yjs_triggers.clone(),
            thumbs: thumbs.clone(),
        };
        attach_services(&pool, &services, &inputs.app);
        // The triggers of the Rust packages, before the job runner: a job of one waits for the start of its package. A
        // seed run starts no package.
        yjs_triggers.declare(rust_triggers, !seeded);
        // R19, once for each open of a backend (a start of `serve`, `dev` and `test-server`, a restart of `dev`, and the
        // open of a seed run) and before the hub takes a request: the JS packages of the app are the only ones that can
        // start a session, and a live package session of another package ends. This covers a package that left between
        // two starts and an uninstall by the CLI with no server, neither of which had an `Auth`.
        let ended = service
            .set_installed_packages(&inputs.app.js_package_names())
            .map_err(|error| StartFailure::After(anyhow::anyhow!("the package sessions were not checked: {}", error.message)))?;
        if ended > 0 {
            tracing::info!(
                event = "package_sessions_ended",
                ended,
                "package_sessions_ended: the start ended the sessions of packages that are not installed"
            );
        }
        // The pool of the jobs and the schedules: the pool of this backend, or the pool source of `serve`, which an
        // operation replaces (ruling 16 of plan 4c).
        let source: ferrobase_js::JobsPoolSource = match source {
            Some(source) => source,
            None => {
                let pool = pool.clone();
                Arc::new(move || pool.clone())
            }
        };
        // A test of a refused end of a job run, in a child process of a test build.
        #[cfg(feature = "test-support")]
        if std::env::var_os("FERROBASE_TEST_REFUSE_JOB_ENDS").is_some() {
            database.refuse_job_ends_for_tests(true);
        }
        // The build hooks of a new build (G67), with the services attached and before any socket, job or schedule of this
        // start. The job rows and the `after` rows that they commit wait for the runners below. A failed hook does not stop
        // the start.
        run_build_hooks_in_place(&pool);
        // The after runner beside the job runner (ruling 8 of g88): the places, the backlog level and the kind of the pool,
        // the attempts and the delays of the jobs.
        let after = jobs.for_after_of(pool.settings());
        let (jobs, after) = Jobs::start_pair(source.clone(), database.clone(), jobs, after)
            .map_err(|error| StartFailure::After(anyhow::anyhow!("the job runner did not start: {error}")))?;
        // After the job runner (ruling 22): a run that the stop missed is enqueued one time, and the runner wakes for it.
        // A seed run starts none: a fire of a schedule is a time of the system, and a snapshot must not hold it.
        // After the recovery of the job runner: a job that a stop cut is `waiting` again, so no second one is enqueued.
        if !seeded {
            hub.enqueue_pending_triggers();
        }
        let cron = if seeded {
            None
        } else {
            Some(
                Cron::start_with_source(source, database.clone(), cron_waits)
                    .map_err(|error| StartFailure::After(anyhow::anyhow!("the scheduler did not start: {}", error.message)))?,
            )
        };
        Ok((schema_version, ledger, seq, (jobs, after), cron, service, files, mail, push))
    });
    match started {
        Ok((schema_version, ledger, seq, (jobs, after), cron, auth, files, mail, push)) => {
            let rust_functions = RustFunctions::default();
            // The stop of a Rust package ends the open subscriptions of its channels (plan 2d-2, ruling AF).
            let rust_channels = RustChannels::for_hub(&hub);
            Ok(Backend {
                hub,
                database,
                pool,
                jobs,
                after,
                cron,
                schema_version,
                ledger,
                seq,
                auth,
                files,
                mail,
                push,
                convert: convert.clone(),
                convert_background: ferrobase_convert::service::BackgroundGate::new(),
                thumbs: thumbs.clone(),
                rust: None,
                js_listeners: None,
                rust_functions,
                rust_channels,
                yjs_triggers,
                started_packages,
                channels,
                calls: Arc::new(ferrobase_sync::calls::NoCalls),
                user_changes,
            })
        }
        Err(failure) => {
            // The hub can hold the pool, and the pool the database: neither is used again.
            hub.rooms().stop_writer();
            hub.attach_server_code(Arc::new(ferrobase_data::NoServerCode));
            drop(pool);
            match shutdown_within(database, |end| end.recv_timeout(STOP_LIMIT)) {
                Ok(()) => Err(failure),
                Err(stop) => Err(StartFailure::NotStopped(Box::new(failure), stop)),
            }
        }
    }
}

/// [`Pool::run_build_hooks`] from synchronous code on a thread of the runtime (the end of a start, the install of a
/// reload). `block_in_place` hands the queue of a worker to another worker meanwhile. A current-thread runtime has no
/// other worker, so nothing could drive the calls: it is logged, and no mark is written. Each command of the binary has
/// a multi-thread runtime.
pub(crate) fn run_build_hooks_in_place(pool: &Arc<Pool>) {
    if pool.registrations().builds.is_empty() {
        return;
    }
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(|| handle.block_on(pool.run_build_hooks()));
        }
        _ => tracing::error!(
            event = "build_hook_failed",
            "build_hook_failed: the build hooks cannot run on this runtime; they run at the next start"
        ),
    }
}

/// Writes the mark `_meta('dev', 1)` of a development database (ruling 17): `ferrobase seed` needs `--production-seed` for a
/// database that has no mark. A static statement; it writes no `_seq` stamp and no change.
fn mark_dev(database: &Database) -> anyhow::Result<()> {
    database
        .with_writer(|conn| conn.execute("INSERT OR IGNORE INTO _meta (key, value) VALUES ('dev', 1)", []))
        .context("the dev mark was not written")?
        .context("the dev mark was not written")?;
    Ok(())
}

/// Opens the files service at `<data>/files` (its temp directory is emptied here, the one time of a start), and repairs
/// what a migration or a data step left (plan 1e-2, ruling 26): the references whose field is no longer a `file` field
/// or whose record no longer holds the file go (and `_files.public` follows the field), then the blobs of the trash go.
/// It runs at each start of a backend, each restart of the dev backend included, after the migrations.
fn open_files(database: &Arc<Database>, service: &Arc<Auth>, inputs: &AuthInputs, settings: &FileSettings) -> anyhow::Result<Arc<Files>> {
    let root = inputs.data.join("files");
    let key = Arc::new(MasterFileKey::of(service));
    let origin = service.settings().public_origin();
    // The check of the store writes `_file_store` for a new deployment: it runs here, under the lock of the data
    // directory, as the sweep does.
    let (store, start) = open_store(&settings.store, database, service, &origin, &root)?;
    // The start sweep has a store (and so an HTTP client) of its own, which runs on the short runtime of the start; the
    // service gets `store`, whose client first runs on the main runtime. A pool of connections never crosses the two.
    let sweep_store = start_store(&settings.store, database, service, &root)?;
    // The upload route and `files.put` of server code take their slots from the one count of the service.
    let files = Files::open(&root, database.clone(), key, settings.limits(), origin)
        .with_context(|| format!("cannot open the files service in {}", root.display()))?
        .with_store(sweep_store)
        .with_upload_slots(settings.uploads);
    database.files(FilesOp::SweepRefs).map_err(|error| anyhow::anyhow!("the references of files were not swept: {}", error.message))?;
    // An unreachable bucket skips the sweep: the trash rows stay for the hourly trim (ruling 13). A bucket that stalls
    // after the probe cuts it at its limit.
    if start == StoreStart::Ready {
        let limit = matches!(settings.store, StoreChoice::S3(_)).then_some(START_SWEEP_LIMIT);
        sweep_at_start(&files, database.clock().as_ref(), limit)?;
    }
    Ok(Arc::new(files.with_store(store)))
}

/// Opens the auth service of `database` (part 1c): the master key that fits the check value (a rotation that a stop cut
/// settles here, spec 10), the service with the hub's sockets, the user changes that waited for it, and the hub's
/// authenticator of `hello` tokens (1c spec 9). Before the hub takes a connection.
fn open_auth(
    database: &Arc<Database>,
    hub: &Arc<Hub>,
    inputs: &AuthInputs,
    user_changes: &UserChanges,
    mail: &Arc<MailService>,
) -> anyhow::Result<Arc<Auth>> {
    let (master, key_source) = inputs.master()?;
    let master = master.settle(&inputs.data, database, &key_source).map_err(|error| anyhow::anyhow!(error.message))?;
    let auth = Auth::open(AuthParts {
        db: database.clone(),
        data: inputs.data.clone(),
        settings: inputs.settings.clone(),
        master,
        timer: inputs.timer.clone(),
        mailer: mail.mailer(),
        templates: mail.templates().clone(),
        sockets: hub.sockets(),
        secret_keys: inputs.secret_keys.clone(),
        restart_keys: inputs.restart_keys.clone(),
        repeat_keys: inputs.repeat_keys.clone(),
        env: inputs.env.clone(),
        package_wrapped: inputs.wrapped.clone(),
        throttles: inputs.throttles,
    })
    .map_err(|error| anyhow::anyhow!(error.message))?;
    // The changes that a stop left end their sessions, so the ended-session set has them before the first `hello`.
    user_changes.attach(&auth).map_err(|error| anyhow::anyhow!(error.message))?;
    hub.attach_authenticator(Arc::new(ferrobase_auth::AuthAuthenticator::new(auth.clone())), inputs.timer.clone());
    hub.attach_share_verifier(Arc::new(crate::routes_http::ShareTokens::of(&auth, database.clock())));
    Ok(auth)
}

/// The database and the services that an operation with no server needs (plan 4c, Task 11): the database opened with the
/// schema and the access of the new set (ruling 44: no client is connected), the private tables and the guard of auth, the
/// auth service (the S3 store reads its secret there), and the store of the files (the backup of an uninstall reads its
/// blobs). No migration runs, no row is swept and no job or schedule starts.
pub(crate) struct OperationBackend {
    /// The database.
    pub(crate) database: Arc<Database>,
    /// The store of the files of the data directory.
    pub(crate) store: Arc<dyn ferrobase_data::files::BlobStore>,
    /// Kept for the life of the operation: the auth service holds the hub's sockets.
    _hub: Arc<Hub>,
    _auth: Arc<Auth>,
}

impl OperationBackend {
    /// Stops the database (with [`STOP_LIMIT`]).
    ///
    /// # Errors
    /// The database did not stop.
    pub(crate) fn stop(self) -> Result<(), StopError> {
        let OperationBackend { database, store, _hub, _auth } = self;
        drop((store, _auth, _hub));
        shutdown_within(database, |end| end.recv_timeout(STOP_LIMIT))
    }
}

/// Opens [`OperationBackend`] on `data` for the set of `app`. It blocks (the writer, the auth service).
///
/// # Errors
/// The database does not open, the auth tables cannot be made, or the auth service or the store does not open.
pub(crate) fn open_for_operation(
    app: &App,
    data: &Path,
    auth: &AuthInputs,
    files: &FileSettings,
    templates: Arc<Templates>,
) -> anyhow::Result<OperationBackend> {
    let hub = Hub::with_config(HubConfig::default());
    let user_changes = UserChanges::new();
    let options = Options {
        packages: Some(Arc::new(access_of(app)?)),
        on_user_changes: user_changes.callback(),
        durability: Durability::Normal,
        ..Options::default()
    };
    let db_dir = data.join("db");
    let database = Arc::new(
        Database::open(&db_dir, app.schema.clone(), options)
            .with_context(|| format!("cannot open the database in {}", db_dir.display()))?,
    );
    let opened = (|| {
        ferrobase_auth::schema::install(&database).map_err(|error| anyhow::anyhow!(error.message))?;
        // The mail of an operation is captured: the service needs a sender, and an operation sends no mail.
        let mail = MailService::open(
            &MailSettings::default(),
            &auth.data,
            templates,
            "localhost",
            AuthCredentials::new(PASSWORD_KEY),
            database.clock(),
            None,
        )?;
        // These writes come before the backup set of the operation, and that is safe: `schema::install` makes only the auth
        // tables and triggers that a started server has already; `master.settle` in `open_auth` finishes a key rotation
        // that a stop cut, and `user_changes.attach` ends the sessions of user changes. They are the bookkeeping of auth
        // that each start of `serve` does, they change no row of a package and no row that the operation reads or writes,
        // and the backup set then holds their result.
        let service = open_auth(&database, &hub, auth, &user_changes, &mail)?;
        let store = start_store(&files.store, &database, &service, &data.join("files"))?;
        anyhow::Ok((service, store))
    })();
    match opened {
        Ok((service, store)) => Ok(OperationBackend { database, store, _hub: hub, _auth: service }),
        Err(error) => match shutdown_within(database, |end| end.recv_timeout(STOP_LIMIT)) {
            Ok(()) => Err(error),
            Err(stop) => Err(error.context(stop.to_string())),
        },
    }
}

/// The database-only set before a pending migration (ruling 11), then the prune of the sets of this root. A new
/// database (no migration applied yet) has nothing to keep, and a start with no pending migration needs no set.
/// The target belongs to the backup owner id of this deployment (`claim_owner` of the set), which this step makes on the
/// writer at the first set. A data step of the migrations that follow gives the database a new id and keeps the backup
/// owner id, so the next start still owns this root; a restore gives a new backup owner id and moves `<data>/backups`
/// away, so it gets a fresh root.
///
/// # Errors
///
/// The ledger cannot be read, or the set or the prune failed (`backup_failed`, with the code of the error): the start
/// stops before any migration statement, and a set with no seal counts for nothing.
fn pre_migration_set(conn: &rusqlite::Connection, migrations: &[PackageMigrations], pre: &PreMigration, now_ms: i64) -> anyhow::Result<()> {
    let status = ferrobase_migrate::status(conn, migrations)?;
    let pending = status.iter().any(|package| !package.pending.is_empty());
    let applied = status.iter().any(|package| !package.applied.is_empty());
    if !(pending && applied) {
        return Ok(());
    }
    let make = || -> Result<(), ferrobase_backup::BackupError> {
        // Static SQL with a bound value, on the writer under the lock of the data directory.
        let owner = ferrobase_data::ensure_backup_owner_id(conn).map_err(|error| match error {
            ferrobase_data::BackupOwnerError::Random(_) => ferrobase_backup::BackupError::Random,
            _ => ferrobase_backup::BackupError::Sqlite(rusqlite::ffi::SQLITE_ERROR),
        })?;
        let target = LocalTarget::open(&pre.root)?;
        let report = target.write_db_only_set_blocking(
            conn,
            &owner,
            now_ms,
            Kind::PreMigration,
            env!("CARGO_PKG_VERSION"),
            &AtomicBool::new(false),
            &SystemPacer,
        )?;
        target.prune_blocking(pre.keep, Some(&report.set), &owner)?;
        Ok(())
    };
    make().map_err(|error| {
        anyhow::anyhow!(
            "backup_failed: the set before the migrations failed; no migration ran (code {}); free disk space if the disk is full",
            error.code()
        )
    })
}

/// Why the step on the writer before the shape check stopped.
enum BeforeStart {
    /// The set before the migrations failed; no migration ran.
    Set(anyhow::Error),
    /// A migration or a data step failed.
    Migrate(anyhow::Error),
}

/// The steps of [`finish_backend`] on the database: migrate, make the private tables and the triggers of auth and set
/// its guard (`ferrobase_auth::schema::install`, spec 5.2 and 5.5 of 1c), compare (with the auth triggers skipped), read
/// the ledger, the schema version and the `seq`.
fn after_open(
    inputs: &BackendInputs,
    database: &Database,
    db_dir: &Path,
    mut steps: PoolDataSteps,
    pre_migration: Option<&PreMigration>,
    hint: base_set::Hint,
) -> Result<(String, Ledger, u64), StartFailure> {
    let app = &inputs.app;
    // Before the backup set and the migrations: an app that lost an installed package, or that is older than the data,
    // changes nothing.
    refuse_lost_packages(database, app, hint)?;
    // No client is connected yet: `with_writer` runs these with change capture off. The migrations run in one
    // transaction: a failure leaves the database as it was. A data step writes with no `_seq` stamp, so a start that ran
    // one gives the database a new id in that same transaction: each client takes new snapshots (ruling 2).
    let migrations = inputs.migrations.clone();
    // Read before the closure (the closure runs on the writer, which cannot call back into the database): the clock of
    // the database.
    let pre_migration = pre_migration.map(|pre| (pre.clone(), database.now_ms()));
    let stopped = database
        .with_writer(move |conn| -> Result<(), BeforeStart> {
            // A synchronous step on the writer, before the first statement of a migration and under the data-directory
            // lock of this start (never `spawn_blocking`: a signal would drop the lock while a thread still writes).
            if let Some((pre, now_ms)) = &pre_migration {
                pre_migration_set(conn, &migrations, pre, *now_ms).map_err(BeforeStart::Set)?;
            }
            // The database id changes inside the migration transaction when a data step ran (`ferrobase_migrate`).
            up_with(conn, &migrations, &mut steps).map(drop).map_err(|error| BeforeStart::Migrate(anyhow::Error::from(error)))
        })
        .context("the migrations did not run")
        .map_err(StartFailure::Unchanged)?;
    match stopped {
        Ok(()) => {}
        // No migration ran: the text of the set error says so, and no clause says that migrations failed.
        Err(BeforeStart::Set(error)) => return Err(StartFailure::Unchanged(error)),
        Err(BeforeStart::Migrate(error)) => {
            let error = error.context(format!("the migrations of the database in {} failed", db_dir.display()));
            return Err(StartFailure::Unchanged(error));
        }
    }
    // The private tables and the triggers of auth, made again when a rebuild of `users` dropped them (spec 5.2 of 1c),
    // and the guard of the writer and the readers (spec 5.5): before the shape check, which skips exactly these triggers.
    ferrobase_auth::schema::install(database).map_err(|error| StartFailure::After(anyhow::anyhow!(error.message)))?;
    let schema = app.schema.clone();
    let private = ferrobase_auth::schema::PRIVATE_OBJECTS;
    let private_tables = private_tables_of(app);
    match database
        .with_writer(move |conn| check_shape(conn, &schema, private, &private_tables))
        .context("the tables were not checked")
        .map_err(StartFailure::After)?
    {
        Ok(()) => tracing::info!(collections = app.schema.collections.len(), "tables match the schema"),
        Err(ShapeCheckError::Mismatch(mismatch)) => return Err(StartFailure::Shape(mismatch_message(&mismatch, db_dir))),
        Err(error) => {
            return Err(StartFailure::After(
                anyhow::Error::new(error).context(format!("cannot check the tables of the database in {}", db_dir.display())),
            ));
        }
    }
    record_base_set(database, app)?;
    // After the migrations: the version covers the ledger as it is when clients connect.
    let ledger = database
        .with_writer(read_ledger)
        .context("the migration ledger was not read")
        .map_err(StartFailure::After)?
        .context("cannot read the migration ledger")
        .map_err(StartFailure::After)?;
    let version = schema_version::schema_version(&app.compiled, &ledger);
    tracing::info!(schema_version = %version, "schema version");
    // After the migrations committed: the statistics of the reads (design 9 of plan user-sql-read). A failure does not
    // stop the start: the plans without new statistics are still correct. In the read-only mode the writer writes
    // nothing, `sqlite_stat1` too: there is no optimize to run, and no failure to log.
    match database.optimize_now() {
        Ok(_) | Err(ferrobase_data::WriterError::ReadOnly) => {}
        Err(error) => tracing::error!(error = %error, "the optimize after the migrations failed"),
    }
    let seq = database.seq().map_err(|e| StartFailure::After(anyhow::anyhow!("cannot read the sequence number: {e}")))?;
    Ok((version, ledger, seq))
}

/// Stops the start when `_packages` names a package that the set of `app` lacks, or a package that is newer than the one
/// that `app` gives (`operation::base_set::refusals`): `package_unavailable`, `package_removed` and `package_ahead`, each
/// one listed, with the hint of the caller: `dev` names the deletion of the dev data, a seed run names no flag, and `serve`
/// names `--allow-uninstall` and `--allow-downgrade` (its start ran the operation of those flags before the database opened).
fn refuse_lost_packages(database: &Database, app: &App, hint: base_set::Hint) -> Result<(), StartFailure> {
    let stored =
        database.package_rows().map_err(|error| StartFailure::Unchanged(anyhow::anyhow!("cannot read the installed packages: {error}")))?;
    let lost = base_set::refusals(&stored, app, &base_set::Allow::default(), hint);
    if lost.is_empty() {
        return Ok(());
    }
    Err(StartFailure::Unchanged(anyhow::anyhow!("{}", lost.join("\n"))))
}

/// The row of `_packages` of each package of origin `app` of `app` (ruling 42 of plan 4c: an operator row is not one).
///
/// # Errors
/// A manifest that cannot be written as JSON.
pub(crate) fn app_rows(app: &App) -> anyhow::Result<Vec<PackageRow>> {
    app.packages
        .iter()
        .filter(|package| package.origin == crate::app::Origin::App)
        .map(|package| {
            let name = package.name.as_str();
            let kind = if package.rust().is_some() { "rust" } else { "js" };
            Ok(PackageRow {
                name: name.to_string(),
                kind: kind.to_string(),
                origin: crate::app::Origin::App.as_str().to_string(),
                version: package.manifest.version.clone(),
                source: package.source_json().to_string(),
                manifest: package.manifest.to_json()?,
                schema: app.compiled.iter().find(|(owner, _)| owner == name).map(|(_, json)| json.clone()),
                grants: row_grants(package, None, None)?,
                installed_at: 0,
                updated_at: 0,
            })
        })
        .collect()
}

/// The `grants` text of a `PackageRow` that the binary builds (ruling 25 of plan 4f): an app or Rust package: what its
/// manifest asks; an operator package that the plan changes: its `new_grants` entry; an operator package that the plan
/// does not change: the stored text, unchanged. `stored` is the row of an operator package that the plan does not
/// change, and `None` for a changed one.
///
/// # Errors
/// `plan_internal_error` for a changed operator package with no `new_grants` entry (ruling 33): never an empty grant
/// in its place.
pub(crate) fn row_grants(package: &Package, stored: Option<&PackageRow>, new_grants: Option<&Grants>) -> anyhow::Result<String> {
    if package.origin == crate::app::Origin::App || package.rust().is_some() {
        return Ok(ferrobase_packages::grants::asked_of(&package.manifest).to_json());
    }
    match (stored, new_grants) {
        (Some(_), Some(_)) => anyhow::bail!("plan_internal_error: {} is both unchanged and changed by the plan", package.name),
        (Some(row), None) => Ok(row.grants.clone()),
        (None, Some(grants)) => Ok(grants.to_json()),
        (None, None) => anyhow::bail!("plan_internal_error: the plan has no grants of the changed package {}", package.name),
    }
}

/// Writes one row of `_packages` for each package of the base set (ruling 19 of plan 4a-1): a package that is new or
/// whose version, manifest, schema or source changed. A start with no change writes no row. Only the packages of origin
/// `app` are written: an operator row keeps its origin and its absolute source (ruling 42 of plan 4c).
fn record_base_set(database: &Database, app: &App) -> Result<(), StartFailure> {
    let rows = app_rows(app).map_err(|error| StartFailure::After(anyhow::anyhow!("cannot write the row of a package: {error:#}")))?;
    let changed = database
        .record_packages(rows)
        .map_err(|error| StartFailure::After(anyhow::anyhow!("cannot record the installed packages: {error}")))?;
    if !changed.is_empty() {
        tracing::info!(packages = %changed.join(", "), "packages_recorded");
    }
    Ok(())
}

/// The build id of a server module that `dev` built: the pool names its generation by it.
const DEV_BUILD_ID: &str = "dev";

/// Builds the server module with the checks of `build` for the generated types (spec 6.9 of part 3): a stale declaration
/// file is one warning, and a stale `server/ferrobase-fields.ts` that server code imports is the error
/// `server_fields_stale`. As `build`, it writes nothing in the app: no file appears in the app directory of `dev`
/// (spec 5d). Then it loads the module once in a scratch pool ([`check_load`]), so that an import, a throw at load or a
/// registration for a collection that the schema does not have fail here, before a database opens. `read` gets the
/// files that the module read, also when it fails. The load runs under `loaded_memory_max` bytes (G148).
///
/// # Errors
///
/// The server code does not build or load.
pub(crate) async fn build_server(app: &App, read: &mut BTreeSet<PathBuf>, loaded_memory_max: usize) -> anyhow::Result<Bundle> {
    let fields_modules = types_command::fields_modules(app)?;
    for warning in types_command::stale_declaration_warnings(app, &app.dir)? {
        tracing::warn!(code = %ferrobase_build::printable(&warning.code), "warning: {}", ferrobase_build::printable(&warning.to_string()));
    }
    let app_argument = app.dir.to_string_lossy();
    // The messages name no path of the machine: the files of the app are named relative to it.
    let (server, files) = build_server_bundle(app, &fields_modules, &app_argument).await;
    read.extend(files);
    let server = server.context("the server code failed to build")?;
    for warning in &server.warnings {
        tracing::warn!(code = %ferrobase_build::printable(&warning.code), "warning: {}", ferrobase_build::printable(&warning.to_string()));
    }
    let bundle = bundle_of(app, &server, DEV_BUILD_ID)?;
    check_load(app, bundle.clone(), None, Some(loaded_memory_max))
        .await
        .with_context(|| format!("the server code of {} failed to load", app.dir.display()))?;
    Ok(bundle)
}

/// The packages of the base set that have server code, with how that code starts (`ferrobase_build::server_entry`, the one
/// rule of each server build). In the order of `app.packages` (the dependency order, the load order of the pool).
fn server_packages(app: &App) -> impl Iterator<Item = (&crate::app::Package, ferrobase_build::ServerEntry)> {
    // A Rust package has no directory: it has no server code to build.
    app.packages.iter().filter_map(|package| {
        let dir = package.local_dir()?;
        ferrobase_build::server_entry(dir, package.manifest.server.as_deref(), package.manifest.seed.as_deref())
            .map(|entry| (package, entry))
    })
}

/// The name and the version of each package with server code, in load order. A prebuilt build must have these packages, with
/// these versions, in this order.
pub(crate) fn server_package_versions(app: &App) -> Vec<(String, String)> {
    server_packages(app).map(|(package, _)| (package.name.to_string(), package.manifest.version.clone())).collect()
}

/// One build of the server code of `app`: an entry module for each package with server code, with the entry file that its
/// manifest names (`server`, ruling 15), and `fields_modules` as the text that the `server/ferrobase-fields.ts` of each
/// package must have (a package with no text is not checked). The map of the installed packages of `app` gives the imports
/// by npm name (spec 14.4). The list has each file that the build read, also when it fails.
pub(crate) async fn build_server_bundle(
    app: &App,
    fields_modules: &std::collections::BTreeMap<String, String>,
    app_argument: &str,
) -> (Result<ferrobase_build::ServerBundle, ferrobase_build::BuildError>, Vec<PathBuf>) {
    let found: Vec<_> = server_packages(app).collect();
    let inputs: Vec<ferrobase_build::ServerPackageInput<'_>> = found
        .iter()
        .filter_map(|(package, entry)| {
            Some(ferrobase_build::ServerPackageInput {
                name: package.name.as_str(),
                dir: package.local_dir()?,
                entry: entry.file(),
                version: package.manifest.version.as_str(),
                fields_module: fields_modules.get(package.name.as_str()).map(String::as_str),
                seed: package.manifest.seed.as_deref(),
            })
        })
        .collect();
    ferrobase_build::build_server_bundle_with_imports(&app.dir, &inputs, &app.package_imports, app_argument).await
}

/// The `server` and the `seed` of the compiled manifest of each package that names one: where the guard of a web build
/// starts.
pub(crate) fn server_entries_of(app: &App) -> ferrobase_build::ServerEntries {
    starts_of(&app.packages)
}

fn starts_of(packages: &[crate::app::Package]) -> ferrobase_build::ServerEntries {
    packages
        .iter()
        .filter(|package| package.manifest.server.is_some() || package.manifest.seed.is_some())
        .map(|package| {
            let start = ferrobase_build::ServerStart::of(package.manifest.server.as_deref(), package.manifest.seed.as_deref());
            (package.name.as_str().to_string(), start)
        })
        .collect()
}

/// Sets the server entries, the client packages and the map of the imports between packages of `app` on `watch`
/// (ruling 2).
pub(crate) fn set_watch_packages(watch: &ferrobase_build::CompileWatch, app: &App) {
    watch.set_server_entries(server_entries_of(app));
    watch.set_client_packages(app.client_packages());
    watch.set_package_imports(app.package_imports());
    watch.set_build_identity(app.build_identity());
}

/// As [`set_watch_packages`], for the app in `dir`: loads the manifests of its packages.
///
/// # Errors
/// The app's manifests do not load (the errors of `app::base_set`); the map of the imports between packages cannot be
/// made (the errors of `app::package_imports_of`); a bad env value of the build identity (`app::build_identity_of`).
pub(crate) async fn watch_packages_at(watch: &ferrobase_build::CompileWatch, dir: &std::path::Path) -> anyhow::Result<()> {
    let rust = crate::rust_packages::compiled_in()?;
    let packages = crate::app::base_set(dir, &mut std::collections::BTreeSet::new(), &rust).await?;
    let imports = crate::app::package_imports_of(dir, &packages)?;
    let build = crate::app::build_identity_of(dir, &packages)?;
    watch.set_server_entries(starts_of(&packages));
    watch.set_client_packages(crate::app::client_packages_of(dir, &packages));
    watch.set_package_imports(imports);
    watch.set_build_identity(build);
    Ok(())
}

/// The packages that the code of a package may address: every package of the base set, with its peers.
pub(crate) fn access_of(app: &App) -> anyhow::Result<ferrobase_data::PackageAccess> {
    app.access()
}

/// The bundle that a pool loads, from one build of the server code: its modules, its packages in load order, and the set
/// of the app.
///
/// # Errors
/// A package name that is not one, or a peer name that is not one: the manifest check refuses both before.
pub(crate) fn bundle_of(app: &App, server: &ferrobase_build::ServerBundle, build_id: &str) -> anyhow::Result<Bundle> {
    let modules = server
        .modules
        .iter()
        .map(|module| ferrobase_js::BundleModule { name: module.file.clone(), code: module.code.clone(), map: Some(module.map.clone()) })
        .collect();
    let mut packages = Vec::new();
    for built in &server.packages {
        let name = &built.name;
        let package = ferrobase_data::PackageName::parse(name).with_context(|| format!("\"{name}\" is not a package name"))?;
        packages.push(ferrobase_js::BundlePackage { package, entry: built.entry.clone() });
    }
    let step_modules = server.step_modules.iter().map(|step| (step.key.clone(), step.code.clone())).collect();
    Ok(Bundle {
        modules,
        packages,
        access: access_of(app)?,
        grants: app.grants(),
        build_id: build_id.to_string(),
        build: app.build_identity(),
        step_modules,
        route_memory: app.route_memory(),
    })
}

/// Loads `bundle` in a scratch pool and drops it: a throw at load, a registration for a collection that the schema
/// of `app` does not have, or two loads that differ fail here. One write runtime for the writes and one for a server
/// session, and one shared thread: two loads, so that `registration_differs` has two tables to compare. The check runs
/// no write; it has one server session all the same, because the pool refuses a bundle with jobs or `after` hooks and
/// none (review 8 of 3a, item 3). `load_limit` is the limit of the load in one runtime (`--runtime-load-limit-ms`);
/// `None` is the default of `serverCode.runtimeLoadLimitMs`. `loaded_memory_max` is `serverCode.loadedMemoryMaxMb` in
/// bytes; `None` is its default.
///
/// # Errors
///
/// The load failed, or the task of the check did not end.
pub(crate) async fn check_load(
    app: &App,
    bundle: Bundle,
    load_limit: Option<Duration>,
    loaded_memory_max: Option<usize>,
) -> anyhow::Result<()> {
    let mut settings = PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 1, ..PoolSettings::default() };
    if let Some(limit) = load_limit {
        settings.runtime.load_limit = limit;
    }
    if let Some(bytes) = loaded_memory_max {
        settings.runtime.loaded_memory_max_bytes = bytes;
    }
    // The catalogue of the Rust packages: server code that provides a registry of one of them must load. The settings of
    // the packages are not needed to load. The check runs no call, so it gets counts of its own; `serve` never runs it.
    let settings = app.pool_settings(settings, Arc::default(), &ferrobase_js::EngineCounts::new())?;
    let pool = start_pool(without_route_memory(bundle), app.schema.clone(), settings, Arc::new(SystemTimer)).await?;
    ferrobase_log::spawn_blocking(move || drop(pool)).await.context("the check of the server code stopped")
}

/// `bundle` for a pool that runs no route call and no `rpc.define` call (the check load, the data steps of
/// `migrate down`): with no route memory. The pool of such a check does not know the operator maximum
/// (`--call-memory-max-mb`), so a cut there would log a false `route_memory_cut`; the serving pool cuts and logs.
pub(crate) fn without_route_memory(bundle: Bundle) -> Bundle {
    Bundle { route_memory: std::collections::BTreeMap::new(), ..bundle }
}

/// The migrations of core, of the app itself (`<app>/migrations`, also with no file: a ledger row of the app with no file
/// stops the start) and of each package of the app, in the dependency order of `app.packages`: the runner keeps this
/// order, so a package runs after each of its peers.
pub(crate) fn migrations_of(app: &App) -> anyhow::Result<Vec<PackageMigrations>> {
    let mut all = vec![core_package::migrations(), crate::app_users::app_migrations(&app.dir)?];
    for package in &app.packages {
        all.push(package_migrations(package)?);
    }
    Ok(all)
}

/// The migrations of one package: the files of its `migrations` directory, or for a Rust package the files that its decl
/// embeds, with its private tables.
pub(crate) fn package_migrations(package: &crate::app::Package) -> anyhow::Result<PackageMigrations> {
    if let Some(rust) = package.rust() {
        let decl = rust.decl();
        return Ok(PackageMigrations {
            package: package.name.clone(),
            files: decl.migrations.iter().map(|file| MigrationFile::new(file.name, file.sql)).collect(),
            private_tables: Some(decl.private_tables.iter().map(|table| (*table).to_string()).collect()),
        });
    }
    let dir = package.local_dir().with_context(|| format!("the package \"{}\" has no directory and no Rust code", package.name))?;
    PackageMigrations::from_dir(package.name.clone(), &dir.join("migrations"))
        .with_context(|| format!("cannot read the migrations of package \"{}\"", package.name))
}

/// The declared private tables of the Rust packages of `app`: the shape check skips the triggers on them.
pub(crate) fn private_tables_of(app: &App) -> BTreeSet<String> {
    app.packages
        .iter()
        .filter_map(crate::app::Package::rust)
        .flat_map(|rust| rust.decl().private_tables.iter().map(|table| (*table).to_string()))
        .collect()
}

/// Compares the tables of the running `database` with the schemas of `inputs` (`check_shape`, a read on the writer
/// thread; it blocks): `Some` with each difference and the command that writes the migration when they differ (the
/// state `pending` of the dev session, spec 15 step 3).
///
/// # Errors
///
/// The writer did not run the check, or the check failed for another reason than a difference.
pub(crate) fn schema_pending(inputs: &BackendInputs, database: &Database) -> anyhow::Result<Option<String>> {
    let schema = inputs.app.schema.clone();
    let private = ferrobase_auth::schema::PRIVATE_OBJECTS;
    // The same set as `after_open` passes, so that serve and dev agree.
    let private_tables = private_tables_of(&inputs.app);
    match database.with_writer(move |conn| check_shape(conn, &schema, private, &private_tables)).context("the tables were not checked")? {
        Ok(()) => Ok(None),
        Err(ShapeCheckError::Mismatch(mismatch)) => {
            let mut text = format!("the schemas have a change with no migration file: {mismatch}");
            for package in mismatch.packages() {
                if !package.is_builtin() {
                    text.push_str(&format!("\nrun: ferrobase migrate generate --app <app> --package {package} --name <name>"));
                }
            }
            Ok(Some(text))
        }
        Err(error) => Err(anyhow::Error::new(error).context("cannot check the tables")),
    }
}

/// The message of a start-up shape check that failed: each difference on its own line, then for each
/// package with a difference the command that writes its migration. A difference in a core table
/// means that the binary and the data directory do not match: core migrations are embedded.
fn mismatch_message(mismatch: &ShapeMismatch, db_dir: &Path) -> String {
    let mut text = format!("the database in {}: {mismatch}", db_dir.display());
    for package in mismatch.packages() {
        if package.is_builtin() {
            text.push_str(
                "\nthe core tables do not match this ferrobase binary: the data directory was made or changed by another version of ferrobase, or by hand",
            );
        } else {
            text.push_str(&format!("\nrun: ferrobase migrate generate --package {package} --name <name>"));
        }
    }
    text
}

/// The rows of the migration ledger as (package, file name, checksum), in order of package and file name.
fn read_ledger(conn: &mut rusqlite::Connection) -> Result<Vec<(String, String, String)>, ferrobase_migrate::RunError> {
    let rows = ferrobase_migrate::ledger(conn)?;
    Ok(rows.into_iter().map(|entry| (entry.package, entry.name, entry.checksum)).collect())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use ferrobase_data::{CollectionName, Op, Value, test_id};
    use ferrobase_sync::test_support::{Client, HANG_GUARD};

    use super::*;

    /// The keys `channels.*` reach the limits of the hub, each in its own field. The twin: the default settings give the
    /// default limits.
    #[test]
    fn the_channel_settings_reach_the_hub_limits() {
        let channels = crate::channel_settings::ChannelSettings {
            max_subscriptions: 3,
            max_message_bytes: 500,
            publish_per_second: 7,
            queue_messages: 9,
        };
        let settings = Settings { sync: crate::SyncSettings { channels, ..crate::SyncSettings::default() }, ..Settings::default() };
        let limits = hub_limits(&settings);
        let fields = (limits.max_channels, limits.channel_message_bytes, limits.channel_publish_per_second, limits.channel_queue);
        assert_eq!(fields, (3, 500, 7, 9));
        let limits = hub_limits(&Settings::default());
        let defaults = Limits::default();
        let fields = (limits.max_channels, limits.channel_message_bytes, limits.channel_publish_per_second, limits.channel_queue);
        assert_eq!(
            fields,
            (defaults.max_channels, defaults.channel_message_bytes, defaults.channel_publish_per_second, defaults.channel_queue)
        );
    }

    /// A directory with `<dir>/mail/` that holds the files `names` (each with a valid template as its text).
    fn app_with_mail(names: &[&str]) -> tempfile::TempDir {
        let app = ferrobase_testlog::private_tempdir();
        std::fs::create_dir(app.path().join("mail")).unwrap();
        for name in names {
            std::fs::write(app.path().join("mail").join(name), "Subject: Hi\n\nHello").unwrap();
        }
        app
    }

    /// Fix round 1, item 1: the dev session watches and compares the files that the loader reads, and no others. A swap
    /// file, a dot file and a backup change on each save of an editor; they must not restart the backend. The twin: the
    /// template itself is in both lists.
    #[test]
    fn mail_files_are_the_files_that_the_loader_reads() {
        let app = app_with_mail(&["welcome.txt", ".welcome.txt.swp", ".DS_Store", "welcome.txt~"]);
        let (watched, kept) = mail_files(app.path());
        assert_eq!(kept.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["welcome.txt"]);
        assert_eq!(watched.len(), 1, "{watched:?}");
        assert!(watched[0].ends_with("mail/welcome.txt"), "{watched:?}");
        assert!(!kept[0].1.is_empty(), "the bytes of the template are kept");
    }

    /// Fix round 1, item 4: a FIFO in `mail/` is not opened (an open would block the load of the dev backend for ever);
    /// the loader refuses it by its type. The entry is still watched. Over the cap of the loader the list is empty and
    /// the load gives the error.
    #[cfg(unix)]
    #[test]
    fn mail_files_open_only_regular_files_and_stop_at_the_cap() {
        let app = app_with_mail(&["welcome.txt"]);
        nix::unistd::mkfifo(&app.path().join("mail/pipe.txt"), nix::sys::stat::Mode::S_IRWXU).unwrap();
        let (done, answer) = std::sync::mpsc::channel();
        let path = app.path().to_path_buf();
        ferrobase_log::spawn_thread(move || {
            let _ = done.send(mail_files(&path));
        });
        let (watched, kept) = answer.recv_timeout(HANG_GUARD).expect("the read of mail/ did not end: a FIFO was opened");
        assert_eq!(watched.len(), 2, "{watched:?}");
        let pipe = kept.iter().find(|(name, _)| name == "pipe.txt").expect("the entry is kept");
        assert!(pipe.1.is_empty(), "no bytes are read from a FIFO");

        let many = app_with_mail(&[]);
        for n in 0..=ferrobase_mail::templates::MAX_TEMPLATE_FILES {
            std::fs::write(many.path().join(format!("mail/m{n}.txt")), "x").unwrap();
        }
        assert_eq!(mail_files(many.path()), (Vec::new(), Vec::new()));
        assert!(Templates::load(Some(&many.path().join("mail")), &[]).is_err(), "the loader names the cap");
    }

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

    /// A copy of the example app's packages (with their server code) and of its `tsconfig.json` (the `tsconfig.json` of
    /// `drive` extends it), with a link to its `node_modules` (the schema builder and the filter module of the server code).
    fn example_app() -> (tempfile::TempDir, PathBuf) {
        let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example").canonicalize().unwrap();
        let dir = ferrobase_testlog::private_tempdir();
        let app = dir.path().canonicalize().unwrap().join("app");
        copy_dir(&example.join("packages"), &app.join("packages"));
        std::fs::copy(example.join("tsconfig.json"), app.join("tsconfig.json")).unwrap();
        std::os::unix::fs::symlink(example.join("node_modules"), app.join("node_modules")).unwrap();
        (dir, app)
    }

    /// `ferrobase types` on the copy: the load writes nothing in the app, and the server code of the example imports
    /// the field module, so a change of the fields of a schema needs it.
    async fn write_types(app: &Path) {
        // No data directory: no operator rows.
        crate::types_command::write_types(&App::load(app, &crate::core_package::ManagerRoles::NONE, compiled_in()).await.unwrap()).unwrap();
    }

    /// The Rust packages of this binary, as a start of the product gives them: the example has peers on them (`drive`
    /// needs `dav`).
    fn compiled_in() -> RustPackages {
        crate::rust_packages::compiled_in().unwrap()
    }

    /// The inputs of [`BackendInputs::load`] with no manager roles. These tests make their data directories fresh, so
    /// they hold no operator rows.
    async fn load(app: &Path) -> anyhow::Result<BackendInputs> {
        let loaded = ferrobase_js::RuntimeSettings::default().loaded_memory_max_bytes;
        BackendInputs::load(app, &crate::core_package::ManagerRoles::NONE, compiled_in(), Arc::default(), &[], None, loaded).await
    }

    /// The auth inputs of a backend on `data`: a public URL on localhost and a master key from the environment, so that
    /// no key file is made (part 1c).
    fn auth_inputs(data: &Path) -> AuthInputs {
        let key = [("FERROBASE_SECRET_KEY".to_string(), "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY".to_string())];
        let env = EnvValues::new(key.into_iter().collect(), std::collections::BTreeMap::new());
        let layers = ferrobase_config::Layers {
            flags: vec![("http.publicUrl".to_string(), "http://localhost".to_string())],
            flag_names: AuthSettings::flag_names(),
            env: env.clone(),
            ..Default::default()
        };
        let settings = AuthSettings::load(&layers, &AuthSettings::test_registry()).unwrap();
        let master = MasterKey::load(data, &env, &[]).unwrap();
        let secret_keys = AuthSettings::test_registry().secret_keys().map(String::from).collect();
        AuthInputs::new(data, settings, env, secret_keys, master, Vec::new(), Arc::new(ferrobase_sync::time::SystemTimer))
    }

    /// The user `u1` of the rows of the tests, made through the auth service, and an access token of it.
    async fn user_token(backend: &Backend) -> String {
        let create = ferrobase_auth::ops::UserCreate {
            id: Some(test_id("u1")),
            email: "u1@example.test".into(),
            name: None,
            username: None,
            role: "member".into(),
            superuser: false,
            // The user needs one way in; the test signs it in with a session of the system, not with the password.
            password: Some("the password of the user of a backend test".into()),
            password_hash: None,
            invite: None,
        };
        let actor = ferrobase_auth::Actor::System;
        ferrobase_auth::ops::user_create(&backend.auth, &actor, create).await.unwrap();
        ferrobase_auth::ops::session_token(&backend.auth, &actor, &test_id("u1"), false).unwrap().access_token
    }

    fn replace(file: &Path, from: &str, to: &str) {
        let text = std::fs::read_to_string(file).unwrap();
        assert!(text.contains(from), "{} has no {from:?}", file.display());
        std::fs::write(file, text.replace(from, to)).unwrap();
    }

    /// A row of `notes/authors` for the user `u1`.
    fn author(id: &str) -> ferrobase_data::Row {
        [
            ("id".to_string(), Value::Text(test_id(id))),
            ("name".to_string(), Value::Text("Ann".into())),
            ("user".to_string(), Value::Text(test_id("u1"))),
        ]
        .into_iter()
        .collect()
    }

    /// A backend whose hook limits are held (`--test-held-limits`): a hook of the example's server code ends by its
    /// work, never by the speed of the machine (a write failed with `hook_timeout` on a loaded machine).
    fn started(inputs: &BackendInputs, data: &Path) -> Backend {
        let settings =
            crate::Settings { test: crate::TestSeams { held_limits: true, ..crate::TestSeams::default() }, ..crate::Settings::default() };
        match start_backend(inputs, data, &auth_inputs(data), &settings) {
            Ok(backend) => backend,
            Err(failure) => panic!("the backend did not start: {:#}", failure.into_error()),
        }
    }

    /// [`started`], with the user `u1` and an access token of it.
    async fn started_with_user(inputs: &BackendInputs, data: &Path) -> (Backend, String) {
        let backend = started(inputs, data);
        let token = user_token(&backend).await;
        (backend, token)
    }

    /// A wrong trigger of a Rust package stops the start before the database opens, so no migration is committed.
    #[cfg(feature = "pkg-fbtest")]
    #[tokio::test]
    async fn a_wrong_rust_trigger_stops_the_start_before_the_database_opens() {
        let (dir, app) = example_app();
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/package.json"), app.join("package.json")).unwrap();
        replace(&app.join("package.json"), "\"ferrobase\": {", "\"ferrobase\": {\n        \"packages\": [\"fbtest\"],");
        write_types(&app).await;
        let mut inputs = load(&app).await.unwrap();
        // The field of the trigger of `fbtest` is not in the schema.
        let docs = ferrobase_data::CollectionName::parse("fbtest/docs").unwrap();
        assert!(inputs.app.schema.collections.remove(&docs).is_some());
        let data = dir.path().join("data");
        std::fs::create_dir(&data).unwrap();
        match start_backend(&inputs, &data, &auth_inputs(&data), &crate::Settings::default()) {
            Err(StartFailure::Unchanged(error)) => assert!(format!("{error:#}").contains("yjs_trigger_field"), "{error:#}"),
            Err(failure) => panic!("the start failed late: {:#}", failure.into_error()),
            Ok(_) => panic!("the backend started"),
        }
        assert!(!data.join("db").exists(), "the database did not open");
    }

    #[tokio::test]
    async fn equal_inputs_are_the_same_and_each_part_makes_them_differ() {
        let (_dir, app) = example_app();
        let notes = app.join("packages/notes");
        let base = load(&app).await.unwrap();
        assert!(base.same_as(&load(&app).await.unwrap()));
        let server = app.join("packages/notes/server/index.ts");
        assert!(base.read.contains(&notes.join("schema.ts")) && base.read.contains(&server), "{:#?}", base.read);
        assert!(
            base.read.contains(&app.join("packages/notes/server/ferrobase-fields.ts")),
            "a module that the server code imports: {:#?}",
            base.read
        );

        replace(&server, "A note needs a title", "A note needs a name");
        assert!(!base.same_as(&load(&app).await.unwrap()), "a changed hook text");
        replace(&server, "A note needs a name", "A note needs a title");
        assert!(base.same_as(&load(&app).await.unwrap()));

        replace(&notes.join("schema.ts"), "eq(user.role, 'admin')", "eq(user.role, 'owner')");
        assert!(!base.same_as(&load(&app).await.unwrap()), "a changed rule");
        replace(&notes.join("schema.ts"), "eq(user.role, 'owner')", "eq(user.role, 'admin')");
        assert!(base.same_as(&load(&app).await.unwrap()));

        std::fs::write(notes.join("migrations/0099_x.sql"), "SELECT 1;\n").unwrap();
        assert!(!base.same_as(&load(&app).await.unwrap()), "a new migration file");
    }

    /// Review of Task 20 (item 4, probe b3): a migration file that keeps its name and gets other bytes is a change.
    #[tokio::test]
    async fn a_migration_with_the_same_name_and_other_bytes_differs() {
        let (_dir, app) = example_app();
        let first = app.join("packages/notes/migrations/0001_init.sql");
        let base = load(&app).await.unwrap();
        let mut bytes = std::fs::read(&first).unwrap();
        bytes.push(b'\n');
        std::fs::write(&first, &bytes).unwrap();
        assert!(!base.same_as(&load(&app).await.unwrap()), "one byte more in 0001_init.sql");
    }

    /// Review of Task 20 (item 2): `stop` closes each sync socket with 1012 and stops the database, so a write on the
    /// old database fails with its "stopped" error. A `stop` that only forgets the backend fails both.
    #[tokio::test]
    async fn stop_closes_each_sync_socket_with_1012_and_stops_the_database() {
        stop_closes_each_sync_socket_with(Stop::Restart, CLOSE_SERVICE_RESTART, "the server restarts").await;
    }

    /// Ruling before Task 27: a final stop is no restart, so each sync socket closes with 1001 ("going away").
    #[tokio::test]
    async fn a_final_stop_closes_each_sync_socket_with_1001_and_stops_the_database() {
        stop_closes_each_sync_socket_with(Stop::Final, CLOSE_GOING_AWAY, "the server stops").await;
    }

    async fn stop_closes_each_sync_socket_with(stop: Stop, code: u16, reason: &str) {
        let (_dir, app) = example_app();
        let data = ferrobase_testlog::private_tempdir();
        let (backend, _) = started_with_user(&load(&app).await.unwrap(), data.path()).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let router = ferrobase_sync::server::router(backend.hub.clone());
        ferrobase_log::spawn(async move { axum::serve(listener, router).await });
        let mut client = Client::connect_raw(port).await;
        backend.hub.until("one open sync socket", |hub| hub.open_sockets() == 1).await;
        let database = backend.database.clone();

        backend.stop_until(stop, std::future::pending()).await.unwrap();

        let writer = ferrobase_data::test_user(test_id("u1"), "member");
        let collection = CollectionName::parse("notes/authors").unwrap();
        // A write that reaches a writer that has stopped is `server_busy`, which a client sends again (part 3a, M4).
        let error = database.write(&writer, vec![Op::Insert { collection, row: author("a2") }]).unwrap_err();
        assert!(matches!(error, ferrobase_data::WriteError::Busy), "{error}");
        assert_eq!(client.read_close().await, Some((code, reason.into())));
    }

    /// Ruling 16 of user-sql-read: the check load of `dev` and `build` (`check_load`) runs no call, so it cuts no route
    /// memory and logs no `route_memory_cut`. The operator maximum of the serving pool (for example
    /// `--call-memory-max-mb 512`) can allow 300 MiB, and the check pool does not know it. The bundle keeps the value of
    /// the manifest for the serving pool.
    #[tokio::test]
    async fn the_check_load_cuts_no_route_memory() {
        let (_dir, app) = example_app();
        replace(
            &app.join("packages/notes/manifest.ts"),
            "server: 'server/index.ts',",
            "server: 'server/index.ts',\n    routeMemoryMb: 300,",
        );
        let log = ferrobase_testlog::Capturing::start();
        let inputs = load(&app).await.unwrap();
        assert_eq!(log.named("route_memory_cut"), Vec::new());
        let notes = ferrobase_data::PackageName::parse("notes").unwrap();
        assert_eq!(inputs.bundle.route_memory.get(&notes), Some(&(300 * 1024 * 1024)));
    }

    /// The twin of the test above for the pool of the data steps of `migrate down` (`migrate::steps_pool`): it runs no
    /// route call, so it cuts no route memory and logs no `route_memory_cut`.
    #[tokio::test]
    async fn the_data_step_pool_of_migrate_down_cuts_no_route_memory() {
        let (_dir, app) = example_app();
        replace(
            &app.join("packages/notes/manifest.ts"),
            "server: 'server/index.ts',",
            "server: 'server/index.ts',\n    routeMemoryMb: 300,",
        );
        let data = ferrobase_testlog::private_tempdir();
        let log = ferrobase_testlog::Capturing::start();
        let pool = crate::migrate::steps_pool(&app, data.path()).await.unwrap();
        ferrobase_log::spawn_blocking(move || drop(pool)).await.unwrap();
        assert_eq!(log.named("route_memory_cut"), Vec::new());
    }

    /// The pool of the data steps of `migrate down` checks and loads the server code under
    /// `serverCode.loadedMemoryMaxMb` of the layers of the data directory (G148).
    #[tokio::test]
    async fn the_data_step_pool_of_migrate_down_loads_under_the_loaded_memory_max() {
        use std::os::unix::fs::PermissionsExt as _;
        let (_dir, app) = example_app();
        let server = app.join("packages/notes/server/index.ts");
        let code = std::fs::read_to_string(&server).unwrap();
        std::fs::write(&server, format!("{code}\n;(globalThis as any).kept = 'x'.repeat(80 << 20)\n")).unwrap();
        let data = ferrobase_testlog::private_tempdir();
        let config = data.path().join("ferrobase.toml");
        std::fs::write(&config, "[serverCode]\nloadedMemoryMaxMb = 128\n").unwrap();
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
        let pool = crate::migrate::steps_pool(&app, data.path()).await.unwrap();
        ferrobase_log::spawn_blocking(move || drop(pool)).await.unwrap();
    }

    /// Part 3a in the backend that `dev` starts again in the process (spec 15 of part 5d): a client write runs the hooks
    /// of the server code on the pool of the backend (the `before` hook of `notes/authors` enqueues the job
    /// `note-digest`), and after a restart the job waits in `_jobs` for the runner of the new backend. The copy delays the
    /// job by an hour, so that no runner takes it during the test.
    #[tokio::test]
    async fn a_backend_runs_its_server_code_and_keeps_its_jobs_across_a_restart() {
        let (_dir, app) = example_app();
        replace(&app.join("packages/notes/server/index.ts"), "delay: 1000", "delay: 3_600_000");
        let data = ferrobase_testlog::private_tempdir();
        let inputs = load(&app).await.unwrap();
        let (backend, token) = started_with_user(&inputs, data.path()).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let router = ferrobase_sync::server::router(backend.hub.clone());
        ferrobase_log::spawn(async move { axum::serve(listener, router).await });
        let (mut client, ready) = Client::connect_with_token(port, &token).await;
        assert_eq!(ready["t"], "ready", "{ready}");
        let row = serde_json::json!({"id": test_id("u1"), "name": "Ann", "user": test_id("u1")});
        let answer = client.write("w1", serde_json::json!([{"op": "insert", "collection": "notes/authors", "row": row}])).await;
        assert_eq!(answer["ok"], true, "{answer}");
        let waiting = |database: &Database| -> i64 {
            database
                .read_for_tests(|conn| {
                    conn.query_row("SELECT count(*) FROM _jobs WHERE name = 'note-digest' AND state = 'waiting'", [], |r| r.get(0))
                })
                .unwrap()
        };
        assert_eq!(waiting(&backend.database), 1, "the hook of the server code enqueued the job");
        drop(client);
        backend.stop_until(Stop::Restart, std::future::pending()).await.unwrap();
        let again = started(&inputs, data.path());
        assert_eq!(waiting(&again.database), 1, "the job waits for the runner of the new backend");
        again.stop_until(Stop::Final, std::future::pending()).await.unwrap();
    }

    /// Review of Task 20 (item 5): a stop whose database cannot stop (a write that does not end) fails with a named
    /// error when its limit fires, and does not wait for the write. The test holds the writer and fires the limit.
    #[tokio::test]
    async fn a_stop_that_cannot_end_fails_with_a_named_error_at_its_limit() {
        let (_dir, app) = example_app();
        let data = ferrobase_testlog::private_tempdir();
        let backend = started(&load(&app).await.unwrap(), data.path());
        let database = backend.database.clone();
        let (entered, on_entered) = std::sync::mpsc::channel();
        let (release, on_release) = std::sync::mpsc::channel::<()>();
        let holder = ferrobase_log::spawn_thread(move || {
            database.with_writer(move |_| {
                entered.send(()).unwrap();
                on_release.recv().unwrap();
            })
        });
        on_entered.recv_timeout(HANG_GUARD).expect("the writer did not take the held job");
        let (fire, limit) = tokio::sync::oneshot::channel::<()>();
        let stopping = ferrobase_log::spawn(backend.stop_until(Stop::Restart, async move {
            let _ = limit.await;
        }));
        fire.send(()).unwrap();
        let result = tokio::time::timeout(HANG_GUARD, stopping).await.expect("the stop did not end at its limit").unwrap();
        match result {
            Err(error @ StopError::Database) => assert!(error.to_string().contains("did not stop"), "{error}"),
            other => panic!("not StopError::Database: {other:?}"),
        }
        release.send(()).unwrap();
        holder.join().unwrap().unwrap();
    }

    /// Review of Task 21 (item 3): a writer thread that panicked makes the stop fail with `StopError::Panicked`.
    #[tokio::test]
    async fn a_stop_after_the_writer_thread_panicked_is_panicked() {
        let (_dir, app) = example_app();
        let data = ferrobase_testlog::private_tempdir();
        let backend = started(&load(&app).await.unwrap(), data.path());
        backend.database.kill_writer_for_tests();
        match backend.stop_until(Stop::Restart, std::future::pending()).await {
            Err(error @ StopError::Panicked) => assert!(error.to_string().contains("panicked"), "{error}"),
            other => panic!("not StopError::Panicked: {other:?}"),
        }
    }

    /// Review of Task 21 (item 4): the stop of the database on the failure path of `start_backend` has the limit and
    /// the errors of `stop`: a held write gives `Database` when the test fires the limit, a writer that panicked gives
    /// `Panicked`, and a database that stops gives `Ok`.
    #[test]
    fn the_stop_of_a_failed_start_has_a_limit_and_names_its_failure() {
        let open = || {
            let dir = ferrobase_testlog::private_tempdir();
            let schema = ferrobase_data::Schema::from_compiled(
                &ferrobase_data::PackageName::parse("demo").unwrap(),
                r#"{"formatVersion":7,"collections":{}}"#,
            )
            .unwrap();
            (Arc::new(Database::open(dir.path(), schema, Options::default()).unwrap()), dir)
        };
        let now = |ended: &std::sync::mpsc::Receiver<_>| ended.recv_timeout(HANG_GUARD);

        let (database, _dir) = open();
        assert!(shutdown_within(database, now).is_ok());

        let (database, _dir) = open();
        database.kill_writer_for_tests();
        assert!(matches!(shutdown_within(database, now), Err(StopError::Panicked)));

        let (database, _dir) = open();
        let held = database.clone();
        let (entered, on_entered) = std::sync::mpsc::channel();
        let (release, on_release) = std::sync::mpsc::channel::<()>();
        let holder = ferrobase_log::spawn_thread(move || {
            held.with_writer(move |_| {
                entered.send(()).unwrap();
                on_release.recv().unwrap();
            })
        });
        on_entered.recv_timeout(HANG_GUARD).expect("the writer did not take the held job");
        // The limit fires at once: the shutdown waits for the held write.
        let fired = |ended: &std::sync::mpsc::Receiver<_>| match ended.try_recv() {
            Ok(result) => Ok(result),
            Err(std::sync::mpsc::TryRecvError::Empty) => Err(std::sync::mpsc::RecvTimeoutError::Timeout),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err(std::sync::mpsc::RecvTimeoutError::Disconnected),
        };
        assert!(matches!(shutdown_within(database, fired), Err(StopError::Database)));
        release.send(()).unwrap();
        holder.join().unwrap().unwrap();
    }

    /// Task 21 follow-up: a stop whose sync connection task does not end (the hub's test hook `hold_task_ends` holds it
    /// at its end) fails with `StopError::Sockets` when its limit fires, and does not wait for the task.
    #[tokio::test]
    async fn a_stop_whose_sync_connection_does_not_end_fails_with_sockets_at_its_limit() {
        let (_dir, app) = example_app();
        let data = ferrobase_testlog::private_tempdir();
        let backend = started(&load(&app).await.unwrap(), data.path());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let router = ferrobase_sync::server::router(backend.hub.clone());
        ferrobase_log::spawn(async move { axum::serve(listener, router).await });
        let mut client = Client::connect_raw(port).await;
        backend.hub.until("one open sync socket", |hub| hub.open_sockets() == 1).await;
        let hub = backend.hub.clone();
        let held = hub.hold_task_ends().await;
        let (fire, limit) = tokio::sync::oneshot::channel::<()>();
        let stopping = ferrobase_log::spawn(backend.stop_until(Stop::Restart, async move {
            let _ = limit.await;
        }));
        // The task sent its close frame and waits at its end: `close_all` cannot end.
        assert_eq!(client.read_close().await, Some((CLOSE_SERVICE_RESTART, "the server restarts".into())));
        assert_eq!(hub.live_tasks(), 1, "the connection task is held at its end");
        fire.send(()).unwrap();
        let result = tokio::time::timeout(HANG_GUARD, stopping).await.expect("the stop did not end at its limit").unwrap();
        match result {
            Err(error @ StopError::Sockets) => assert!(error.to_string().contains("did not end"), "{error}"),
            other => panic!("not StopError::Sockets: {other:?}"),
        }
        drop(held);
        hub.until("the held task ended", |hub| hub.live_tasks() == 0).await;
    }

    /// Review of Task 20 (probes b1 and b2): a start that fails, then a start on the same data in the same process.
    #[tokio::test]
    async fn a_start_that_fails_then_a_start_on_the_same_data_works() {
        let (_dir, app) = example_app();
        let data = ferrobase_testlog::private_tempdir();
        // b2: the database directory is a file.
        std::fs::write(data.path().join("db"), "x").unwrap();
        let inputs = load(&app).await.unwrap();
        match start_backend(&inputs, data.path(), &auth_inputs(data.path()), &crate::Settings::default()) {
            Err(StartFailure::Unchanged(error)) => assert!(format!("{error:#}").contains("db"), "{error:#}"),
            Err(other) => panic!("not Unchanged: {:#}", other.into_error()),
            Ok(_) => panic!("a start with a file in place of the database directory"),
        }
        std::fs::remove_file(data.path().join("db")).unwrap();
        started(&inputs, data.path()).stop_until(Stop::Restart, std::future::pending()).await.unwrap();
        // b1: tables that do not match, then the schema as before.
        let schema = app.join("packages/notes/schema.ts");
        let before = std::fs::read_to_string(&schema).unwrap();
        replace(&schema, "private: bool({ required: true }),", "private: bool({ required: true }),\n            tag: text(),");
        write_types(&app).await;
        let changed = load(&app).await.unwrap();
        let shape = start_backend(&changed, data.path(), &auth_inputs(data.path()), &crate::Settings::default());
        assert!(matches!(shape, Err(StartFailure::Shape(_))));
        std::fs::write(&schema, before).unwrap();
        write_types(&app).await;
        started(&load(&app).await.unwrap(), data.path()).stop_until(Stop::Restart, std::future::pending()).await.unwrap();
    }

    #[tokio::test]
    async fn a_backend_starts_stops_and_starts_again_on_the_same_data() {
        let (_dir, app) = example_app();
        let data = ferrobase_testlog::private_tempdir();
        let inputs = load(&app).await.unwrap();
        let (first, _) = started_with_user(&inputs, data.path()).await;
        let writer = ferrobase_data::test_user(test_id("u1"), "member");
        let collection = CollectionName::parse("notes/authors").unwrap();
        first.database.write(&writer, vec![Op::Insert { collection, row: author("a1") }]).unwrap();
        let seq = first.database.seq().unwrap();
        assert!(seq > first.seq, "the write gave a new seq");
        let version = first.schema_version.clone();
        first.stop_until(Stop::Restart, std::future::pending()).await.unwrap();
        let second = started(&inputs, data.path());
        assert_eq!((second.seq, second.schema_version.as_str()), (seq, version.as_str()));
        second.stop_until(Stop::Restart, std::future::pending()).await.unwrap();
    }

    /// A seed run makes its auth inputs with `auth_inputs_of`: the list secret `packages.npmTokens` is read as two items,
    /// not as one text that holds a token of another host.
    #[tokio::test]
    async fn a_seed_run_reads_two_host_tokens_as_two_items() {
        let (_dir, app) = example_app();
        let data = ferrobase_testlog::private_tempdir();
        let inputs = load(&app).await.unwrap();
        let process = [
            ("FERROBASE_SECRET_KEY".to_string(), "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY".to_string()),
            ("FERROBASE_PACKAGES_NPM_TOKENS".to_string(), "a.test=t1,b.test=t2".to_string()),
        ];
        let env = EnvValues::new(process.into_iter().collect(), std::collections::BTreeMap::new());
        let layers = ferrobase_config::Layers {
            flags: vec![("http.publicUrl".to_string(), "http://localhost".to_string())],
            flag_names: AuthSettings::flag_names(),
            env: env.clone(),
            ..Default::default()
        };
        let settings = AuthSettings::load(&layers, &AuthSettings::test_registry()).unwrap();
        let seed_inputs = crate::seed_run::auth_inputs_of(data.path(), settings, env, vec!["packages.npmTokens".to_string()]).unwrap();
        assert_eq!(seed_inputs.repeat_keys().keys().collect::<Vec<_>>(), ["packages.npmTokens"]);
        let backend = match start_backend(&inputs, data.path(), &seed_inputs, &crate::Settings::default()) {
            Ok(backend) => backend,
            Err(failure) => panic!("the backend did not start: {:#}", failure.into_error()),
        };
        let (items, _) = backend.auth.secrets().items(&backend.auth, "packages.npmTokens").unwrap().unwrap();
        assert_eq!(items.iter().map(|item| item.to_string()).collect::<Vec<_>>(), ["a.test=t1", "b.test=t2"]);
        backend.stop_until(Stop::Restart, std::future::pending()).await.unwrap();
    }

    #[tokio::test]
    async fn a_migration_that_fails_is_unchanged() {
        let (_dir, app) = example_app();
        let data = ferrobase_testlog::private_tempdir();
        let file = app.join("packages/notes/migrations/0099_x.sql");
        std::fs::write(&file, "CREATE TABL x (id TEXT);\n").unwrap();
        let inputs = load(&app).await.unwrap();
        match start_backend(&inputs, data.path(), &auth_inputs(data.path()), &crate::Settings::default()) {
            Err(StartFailure::Unchanged(error)) => assert!(format!("{error:#}").contains("0099_x.sql"), "{error:#}"),
            Err(other) => panic!("not Unchanged: {:#}", other.into_error()),
            Ok(_) => panic!("a migration that fails started a backend"),
        }
        std::fs::remove_file(&file).unwrap();
        let backend = started(&load(&app).await.unwrap(), data.path());
        backend.stop_until(Stop::Restart, std::future::pending()).await.unwrap();
    }

    #[tokio::test]
    async fn tables_that_do_not_match_are_shape_with_the_command() {
        let (_dir, app) = example_app();
        let data = ferrobase_testlog::private_tempdir();
        started(&load(&app).await.unwrap(), data.path()).stop_until(Stop::Restart, std::future::pending()).await.unwrap();
        replace(
            &app.join("packages/notes/schema.ts"),
            "private: bool({ required: true }),",
            "private: bool({ required: true }),\n            tag: text(),",
        );
        write_types(&app).await;
        let inputs = load(&app).await.unwrap();
        match start_backend(&inputs, data.path(), &auth_inputs(data.path()), &crate::Settings::default()) {
            Err(StartFailure::Shape(text)) => {
                assert!(text.contains("ferrobase migrate generate --package notes --name <name>"), "{text}");
                assert!(text.contains("tag"), "{text}");
            }
            Err(other) => panic!("not Shape: {:#}", other.into_error()),
            Ok(_) => panic!("tables that do not match started a backend"),
        }
    }

    /// A package `crm` of `origin` that asks for `fetch: ["api.example.test"]` and `sql`.
    fn crm(origin: crate::app::Origin) -> Package {
        use ferrobase_packages::manifest::{Capabilities, ClientParts, MANIFEST_FORMAT, ManifestCsp, PackageKind};
        let capabilities = Capabilities { fetch: vec!["api.example.test".to_string()], sql: true, listen: Vec::new() };
        let manifest = ferrobase_packages::manifest::CompiledManifest {
            format_version: MANIFEST_FORMAT,
            kind: PackageKind::Js,
            name: "crm".to_string(),
            version: "1.0.0".to_string(),
            description: "a test package".to_string(),
            peer_versions: [("ferrobase".to_string(), "*".to_string())].into(),
            optional_peers: Vec::new(),
            peer_sources: std::collections::BTreeMap::new(),
            schema: None,
            migrations: None,
            server: None,
            seed: None,
            config: std::collections::BTreeMap::new(),
            secrets: std::collections::BTreeMap::new(),
            capabilities,
            csp: ManifestCsp::default(),
            client: ClientParts::default(),
            native_modules: Vec::new(),
            route_memory_mb: None,
        };
        Package {
            name: ferrobase_data::PackageName::parse("crm").unwrap(),
            source: crate::app::PackageSource::Local { dir: PathBuf::from("/srv/crm") },
            manifest,
            origin,
            grants: Grants::default(),
        }
    }

    /// The stored row of `crm` with the grants `grants`.
    fn crm_row(grants: &str) -> PackageRow {
        PackageRow {
            name: "crm".to_string(),
            kind: "js".to_string(),
            origin: "operator".to_string(),
            version: "1.0.0".to_string(),
            source: r#"{"local":"/srv/crm"}"#.to_string(),
            manifest: "{}".to_string(),
            schema: None,
            grants: grants.to_string(),
            installed_at: 0,
            updated_at: 0,
        }
    }

    /// GO9 (rulings 25 and 33): the grants of each row that the binary builds come from one function. A changed operator
    /// package with no `new_grants` entry is `plan_internal_error`, never an empty grant.
    #[test]
    fn a_missing_new_grant_entry_is_an_internal_refusal() {
        use crate::app::Origin;
        let operator = crm(Origin::Operator);
        let missing = row_grants(&operator, None, None).map_err(|error| format!("{error:#}"));
        assert!(missing.as_ref().is_err_and(|text| text.starts_with("plan_internal_error:")), "{missing:?}");

        let given = Grants { fetch: vec!["api.example.test".to_string()], ..Grants::default() };
        assert_eq!(row_grants(&operator, None, Some(&given)).unwrap(), r#"{"fetch":["api.example.test"],"sql":false,"listen":[]}"#);

        let stored = r#"{"fetch":[],"sql":true,"listen":[]}"#;
        assert_eq!(row_grants(&operator, Some(&crm_row(stored)), None).unwrap(), stored, "an untouched row keeps its text");
        let both = row_grants(&operator, Some(&crm_row(stored)), Some(&given)).map_err(|error| format!("{error:#}"));
        assert!(both.as_ref().is_err_and(|text| text.starts_with("plan_internal_error:")), "a package is changed or not: {both:?}");

        let asked = r#"{"fetch":["api.example.test"],"sql":true,"listen":[]}"#;
        assert_eq!(row_grants(&crm(Origin::App), None, None).unwrap(), asked, "an app package gets what it asks");
        assert_eq!(row_grants(&crm(Origin::App), Some(&crm_row("{}")), Some(&given)).unwrap(), asked);
    }

    /// Plan G85, ruling 11: two inputs that differ only in the build identity of the bundle are not the same, so a dev
    /// backend loads the new identity that server code reads. The twin: the same identity is the same.
    #[test]
    fn a_new_build_identity_is_a_change_of_the_inputs() {
        let dir = ferrobase_testlog::private_tempdir();
        let app = App {
            dir: dir.path().to_path_buf(),
            schema: crate::core_package::schema(&[]).unwrap(),
            packages: Vec::new(),
            compiled: vec![("ferrobase".into(), crate::core_package::COMPILED_SCHEMA.into())],
            rust: Default::default(),
            package_imports: Default::default(),
            build: ferrobase_data::BuildIdentity::unknown(),
        };
        let templates = Arc::new(Templates::load(None, ferrobase_auth::mail::AUTH_TEMPLATES).unwrap());
        let old = BackendInputs::of_build(app.clone(), Bundle::empty(), templates, Arc::default()).unwrap();
        assert!(old.same_as(&old.with_grants(app.clone(), Bundle::empty())), "the same identity");
        let mut build = ferrobase_data::BuildIdentity::unknown();
        build.app.commit = Some("0123456789abcdef0123456789abcdef01234567".to_string());
        let new = old.with_grants(app, Bundle { build, ..Bundle::empty() });
        assert!(!old.same_as(&new), "a new identity");
    }
}
