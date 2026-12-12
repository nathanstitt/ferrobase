//! The backend of an app as one value (spec 15): the compiled schemas, the server bundle, the `Database`, the `Hub` and
//! the schema version. `serve` and `dev` make it with the same function, and `dev` stops it and starts a new one in the
//! process.
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, bail};
use ferrobase_data::{CollectionName, Database, Options, User, UserId, WriterPanicked};
use ferrobase_js::HookRuntime;
use ferrobase_migrate::{PackageMigrations, ShapeCheckError, ShapeMismatch, check_shape, up};
use ferrobase_sync::{
    limits::{HubConfig, Limits},
    server::{CLOSE_GOING_AWAY, CLOSE_SERVICE_RESTART, Hub},
};

use crate::{Settings, app::App, core_package, dev_users, dev_users::DevUser, hooks, schema_version};

/// The time that one hook may run.
pub(crate) const HOOK_TIME_LIMIT: Duration = Duration::from_millis(100);

/// What a backend is made from: all that can fail with no database.
pub(crate) struct BackendInputs {
    /// The app: its packages and the merged schema.
    pub app: App,
    /// The server bundle, which loaded once in a scratch runtime.
    pub bundle: String,
    /// The migrations of core and of each package.
    pub migrations: Vec<PackageMigrations>,
    /// Each file that the schema bundles and the server bundle read, canonical (with the paths that a missing
    /// relative import would have read).
    pub read: BTreeSet<PathBuf>,
}

impl BackendInputs {
    /// Evaluates the schemas, builds the server bundle and loads it once in a scratch runtime, and reads the migration
    /// files.
    ///
    /// # Errors
    ///
    /// The errors of `serve` before it opens the database: an app that does not load, server code that does not
    /// build or load, migrations that cannot be read.
    pub(crate) async fn load(app_dir: &Path) -> anyhow::Result<BackendInputs> {
        BackendInputs::load_reading(app_dir, &mut BTreeSet::new()).await
    }

    /// As [`BackendInputs::load`]; `read` gets each file that the bundles read, also when the load fails (the dev
    /// session watches them, so that their fix loads the backend again).
    ///
    /// # Errors
    ///
    /// As [`BackendInputs::load`].
    pub(crate) async fn load_reading(app_dir: &Path, read: &mut BTreeSet<PathBuf>) -> anyhow::Result<BackendInputs> {
        let app = App::load_with_files(app_dir, read).await?;
        let bundle = build_server(&app, read).await?;
        let migrations = migrations_of(&app)?;
        Ok(BackendInputs { app, bundle, migrations, read: read.clone() })
    }

    /// True when the compiled schemas, the server bundle and the list of migration files (package, name, text) are
    /// equal.
    pub(crate) fn same_as(&self, other: &BackendInputs) -> bool {
        self.app.compiled == other.app.compiled
            && self.bundle == other.bundle
            && migration_files(&self.migrations) == migration_files(&other.migrations)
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

/// Each migration file as (package, name, bytes), sorted.
fn migration_files(migrations: &[PackageMigrations]) -> Vec<(String, &str, &[u8])> {
    let mut files: Vec<(String, &str, &[u8])> = migrations
        .iter()
        .flat_map(|package| package.files.iter().map(|file| (package.package.to_string(), file.name.as_str(), file.bytes.as_slice())))
        .collect();
    files.sort_unstable();
    files
}

/// A backend that runs: the hub has the database.
pub(crate) struct Backend {
    /// The sync hub, attached to the database.
    pub hub: Arc<Hub>,
    /// The database.
    pub database: Arc<Database>,
    /// The schema version that the hub gives its clients.
    pub schema_version: String,
    /// The `seq` of the database when the backend started.
    pub seq: u64,
}

/// The longest time that the stop of a backend ([`Backend::stop_until`]) waits for the sync sockets and the database.
pub(crate) const STOP_LIMIT: Duration = Duration::from_secs(30);

/// Why [`Backend::stop_until`] did not stop the backend. After it the data directory must not open again in the process: the
/// old database can still commit.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StopError {
    /// A connection task of the hub did not end in the limit.
    #[error("the sync connections did not end in {} s", STOP_LIMIT.as_secs())]
    Sockets,
    /// The writer thread or a read of the database did not end in the limit.
    #[error("the database did not stop in {} s: a write or a read still runs", STOP_LIMIT.as_secs())]
    Database,
    /// The writer thread of the database, or the thread that stopped it, panicked.
    #[error("the database did not stop cleanly: a thread of it panicked")]
    Panicked,
}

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
    /// Closes each sync socket with the code of `stop` and stops the database (its writer thread and its readers), so
    /// that the same data directory can open again in the process. It waits until `limit` ends: the dev session gives
    /// the end of [`STOP_LIMIT`] (and a test hook that fires it), a test of this file gives a limit that it fires.
    ///
    /// # Errors
    ///
    /// [`StopError`]: the backend did not stop, and its data directory must not open again in the process.
    pub(crate) async fn stop_until(self, stop: Stop, limit: impl Future<Output = ()>) -> Result<(), StopError> {
        tokio::pin!(limit);
        let (code, reason) = stop.close();
        tokio::select! {
            biased;
            () = self.hub.close_all(code, reason) => {}
            () = &mut limit => return Err(StopError::Sockets),
        }
        let database = self.database;
        // `shutdown` waits for the writer thread and for each read that runs: not on an async worker thread. At the
        // limit the thread goes on, with no one to wait for it.
        let shutdown = tokio::task::spawn_blocking(move || database.shutdown());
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

/// What `shutdown_within` waits on: the end of the thread that stops the database.
type ShutdownEnd = std::sync::mpsc::Receiver<Result<(), WriterPanicked>>;

/// Stops `database` on a thread of its own and waits for it with `wait` ([`STOP_LIMIT`] in the product; a test gives a
/// wait that it ends): the failure path of [`start_backend`], which is not async. At the limit the thread goes on, with no
/// one to wait for it.
fn shutdown_within(
    database: Arc<Database>,
    wait: impl FnOnce(&ShutdownEnd) -> Result<Result<(), WriterPanicked>, std::sync::mpsc::RecvTimeoutError>,
) -> Result<(), StopError> {
    let (ended, end) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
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

/// The start sequence of `serve` with no web build and no listener: open, load the hooks, migrate, compare, add the
/// dev users, attach. A database that opened is stopped again when a later step fails, so that a next start in the
/// process can open it.
///
/// # Errors
///
/// [`StartFailure`], by what the database is now.
pub(crate) fn start_backend(
    inputs: &BackendInputs,
    data: &Path,
    dev_users: &[DevUser],
    settings: &Settings,
) -> Result<Backend, StartFailure> {
    start_backend_with(inputs, data, dev_users, settings, |_| {})
}

/// [`start_backend`] that gives the database to `opened` as soon as it is open, before its migrations: the dev session
/// keeps a weak reference to it, so that a last close at a second signal reaches a start that still runs (review 29).
pub(crate) fn start_backend_with(
    inputs: &BackendInputs,
    data: &Path,
    dev_users: &[DevUser],
    settings: &Settings,
    opened: impl FnOnce(&Arc<Database>),
) -> Result<Backend, StartFailure> {
    // The native side is `serve`'s, before the backend starts (`ota::release_at_start`).
    let Settings { retention, sync, native: _ } = settings;
    let limits = Limits {
        max_connections: sync.max_connections,
        max_connections_per_user: sync.max_connections_per_user,
        max_closing_sockets: sync.max_closing_sockets,
        ping_interval: sync.ping_interval,
        idle_timeout: sync.idle_timeout,
        aggregate_interval: sync.aggregate_interval,
        ..Limits::default()
    };
    let hub = Hub::with_config(HubConfig {
        limits,
        allowed_origins: sync.allowed_origins.clone(),
        local_origins: sync.local_origins,
        write_key_retention: retention.write_keys,
    });
    let (hooks, load_failure) = hooks::factory(inputs.bundle.clone(), HOOK_TIME_LIMIT);
    let options = Options {
        hooks,
        on_commit: hub.on_commit(),
        tombstone_retention: retention.tombstones,
        write_key_retention: retention.write_keys,
        ..Options::default()
    };
    let db_dir = data.join("db");
    std::fs::create_dir_all(&db_dir).with_context(|| format!("cannot create {}", db_dir.display())).map_err(StartFailure::Unchanged)?;
    let database = Database::open(&db_dir, inputs.app.schema.clone(), options)
        .with_context(|| format!("cannot open the database in {}", db_dir.display()))
        .map_err(StartFailure::Unchanged)?;
    let database = Arc::new(database);
    opened(&database);
    let started = (|| {
        // `open` returns before the writer thread runs the hooks factory; the writer answers this empty batch only
        // after the factory has run, so the failure slot is final after it. An empty batch checks no rule, so its user
        // has no id and no role.
        database
            .write(&User { id: UserId::default(), role: String::new() }, Vec::new())
            .map_err(|e| StartFailure::Unchanged(anyhow::anyhow!("the database writer is not ready: {e}")))?;
        if let Some(message) = load_failure.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            return Err(StartFailure::Unchanged(anyhow::anyhow!(
                "the server code of {} failed to load: {message}",
                inputs.app.dir.display()
            )));
        }
        tracing::info!(db = %db_dir.display(), "database open");
        after_open(inputs, &database, &db_dir, dev_users)
    })();
    match started {
        Ok((schema_version, seq)) => {
            hub.attach(database.clone(), schema_version.clone());
            Ok(Backend { hub, database, schema_version, seq })
        }
        Err(failure) => match shutdown_within(database, |end| end.recv_timeout(STOP_LIMIT)) {
            Ok(()) => Err(failure),
            Err(stop) => Err(StartFailure::NotStopped(Box::new(failure), stop)),
        },
    }
}

/// The steps of [`start_backend`] after the hooks loaded: migrate, compare, add the dev users, read the schema version
/// and the `seq`.
fn after_open(inputs: &BackendInputs, database: &Database, db_dir: &Path, dev_users: &[DevUser]) -> Result<(String, u64), StartFailure> {
    let app = &inputs.app;
    // No client is connected yet: `with_writer` runs these with change capture off. The migrations run in one
    // transaction: a failure leaves the database as it was.
    let migrations = inputs.migrations.clone();
    database
        .with_writer(move |conn| up(conn, &migrations))
        .context("the migrations did not run")
        .map_err(StartFailure::Unchanged)?
        .with_context(|| format!("the migrations of the database in {} failed", db_dir.display()))
        .map_err(StartFailure::Unchanged)?;
    let schema = app.schema.clone();
    match database
        .with_writer(move |conn| check_shape(conn, &schema))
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
    if !dev_users.is_empty() {
        let users = dev_users.to_vec();
        let applied = database
            .with_writer(move |conn| dev_users::apply(conn, &users))
            .context("the dev users were not added")
            .map_err(StartFailure::After)?
            .context("cannot add the dev users")
            .map_err(StartFailure::After)?;
        // Counts only: an id or a role is a value of a row.
        tracing::info!(given = dev_users.len(), added = applied.added, roles_changed = applied.changed, "dev users");
        // These rows have no `_seq` (the writes bypass the write batch): `with_writer` raised the horizon itself.
    }

    // After the migrations and the dev users: the version covers the ledger as it is when clients connect.
    let ledger = database
        .with_writer(read_ledger)
        .context("the migration ledger was not read")
        .map_err(StartFailure::After)?
        .context("cannot read the migration ledger")
        .map_err(StartFailure::After)?;
    let version = schema_version::schema_version(&app.compiled, &ledger);
    tracing::info!(schema_version = %version, "schema version");
    let seq = database.seq().map_err(|e| StartFailure::After(anyhow::anyhow!("cannot read the sequence number: {e}")))?;
    Ok((version, seq))
}

/// Builds the server bundle and loads it once, so that an import, a throw at load, a wrong export
/// shape or hooks for a collection that the package's schema does not declare fail here. The writer
/// thread could not report a bundle that fails to load. `read` gets the files that the bundle read, also when it fails.
pub(crate) async fn build_server(app: &App, read: &mut BTreeSet<PathBuf>) -> anyhow::Result<String> {
    // The messages name no path of the machine: the files of the app are named relative to it.
    let (bundle, files) = ferrobase_build::build_server_bundle_with_files(&app.dir).await;
    read.extend(files);
    let bundle = bundle.context("the server code failed to build")?;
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

/// Compares the tables of the running `database` with the schemas of `inputs` (`check_shape`, a read on the writer
/// thread; it blocks): `Some` with each difference and the command that writes the migration when they differ (the
/// state `pending` of the dev session, spec 15 step 3).
///
/// # Errors
///
/// The writer did not run the check, or the check failed for another reason than a difference.
pub(crate) fn schema_pending(inputs: &BackendInputs, database: &Database) -> anyhow::Result<Option<String>> {
    let schema = inputs.app.schema.clone();
    match database.with_writer(move |conn| check_shape(conn, &schema)).context("the tables were not checked")? {
        Ok(()) => Ok(None),
        Err(ShapeCheckError::Mismatch(mismatch)) => {
            let mut text = format!("the schemas have a change with no migration file: {mismatch}");
            for package in mismatch.packages() {
                if !package.is_core() {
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

/// The rows of the migration ledger as (package, file name, checksum), in order of package and file name.
fn read_ledger(conn: &mut rusqlite::Connection) -> rusqlite::Result<Vec<(String, String, String)>> {
    conn.prepare("SELECT package, name, checksum FROM _migrations ORDER BY package, name")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use ferrobase_data::{CollectionName, Op, User, UserId, Value, test_id};
    use ferrobase_sync::test_support::{Client, HANG_GUARD};

    use super::*;
    use crate::dev_users::DevUser;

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

    /// A copy of the example app's packages, with a link to its `node_modules` (the schema builder).
    fn example_app() -> (tempfile::TempDir, PathBuf) {
        let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example").canonicalize().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().canonicalize().unwrap().join("app");
        copy_dir(&example.join("packages"), &app.join("packages"));
        std::os::unix::fs::symlink(example.join("node_modules"), app.join("node_modules")).unwrap();
        (dir, app)
    }

    fn replace(file: &Path, from: &str, to: &str) {
        let text = std::fs::read_to_string(file).unwrap();
        assert!(text.contains(from), "{} has no {from:?}", file.display());
        std::fs::write(file, text.replace(from, to)).unwrap();
    }

    fn user() -> DevUser {
        DevUser::parse(&test_id("u1")).unwrap()
    }

    /// A row of `notes/authors` for the dev user.
    fn author(id: &str) -> ferrobase_data::Row {
        [
            ("id".to_string(), Value::Text(test_id(id))),
            ("name".to_string(), Value::Text("Ann".into())),
            ("user".to_string(), Value::Text(test_id("u1"))),
        ]
        .into_iter()
        .collect()
    }

    fn started(inputs: &BackendInputs, data: &Path) -> Backend {
        match start_backend(inputs, data, &[user()], &crate::Settings::default()) {
            Ok(backend) => backend,
            Err(failure) => panic!("the backend did not start: {:#}", failure.into_error()),
        }
    }

    #[tokio::test]
    async fn equal_inputs_are_the_same_and_each_part_makes_them_differ() {
        let (_dir, app) = example_app();
        let notes = app.join("packages/notes");
        let base = BackendInputs::load(&app).await.unwrap();
        assert!(base.same_as(&BackendInputs::load(&app).await.unwrap()));
        assert!(base.read.contains(&notes.join("schema.ts")) && base.read.contains(&notes.join("server.ts")), "{:#?}", base.read);

        replace(&notes.join("server.ts"), "A note needs a title", "A note needs a name");
        assert!(!base.same_as(&BackendInputs::load(&app).await.unwrap()), "a changed hook text");
        replace(&notes.join("server.ts"), "A note needs a name", "A note needs a title");
        assert!(base.same_as(&BackendInputs::load(&app).await.unwrap()));

        replace(&notes.join("schema.ts"), "eq(user.role, 'admin')", "eq(user.role, 'owner')");
        assert!(!base.same_as(&BackendInputs::load(&app).await.unwrap()), "a changed rule");
        replace(&notes.join("schema.ts"), "eq(user.role, 'owner')", "eq(user.role, 'admin')");
        assert!(base.same_as(&BackendInputs::load(&app).await.unwrap()));

        std::fs::write(notes.join("migrations/0099_x.sql"), "SELECT 1;\n").unwrap();
        assert!(!base.same_as(&BackendInputs::load(&app).await.unwrap()), "a new migration file");
    }

    /// Review of Task 20 (item 4, probe b3): a migration file that keeps its name and gets other bytes is a change.
    #[tokio::test]
    async fn a_migration_with_the_same_name_and_other_bytes_differs() {
        let (_dir, app) = example_app();
        let first = app.join("packages/notes/migrations/0001_init.sql");
        let base = BackendInputs::load(&app).await.unwrap();
        let mut bytes = std::fs::read(&first).unwrap();
        bytes.push(b'\n');
        std::fs::write(&first, &bytes).unwrap();
        assert!(!base.same_as(&BackendInputs::load(&app).await.unwrap()), "one byte more in 0001_init.sql");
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
        let data = tempfile::tempdir().unwrap();
        let backend = started(&BackendInputs::load(&app).await.unwrap(), data.path());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let router = ferrobase_sync::server::router(backend.hub.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        let mut client = Client::connect_raw(port).await;
        backend.hub.until("one open sync socket", |hub| hub.open_sockets() == 1).await;
        let database = backend.database.clone();

        backend.stop_until(stop, std::future::pending()).await.unwrap();

        let writer = User { id: UserId::from(test_id("u1").as_str()), role: String::new() };
        let collection = CollectionName::parse("notes/authors").unwrap();
        let error = database.write(&writer, vec![Op::Insert { collection, row: author("a2") }]).unwrap_err();
        assert!(error.to_string().contains("stopped"), "{error}");
        assert_eq!(client.read_close().await, Some((code, reason.into())));
    }

    /// Review of Task 20 (item 5): a stop whose database cannot stop (a write that does not end) fails with a named
    /// error when its limit fires, and does not wait for the write. The test holds the writer and fires the limit.
    #[tokio::test]
    async fn a_stop_that_cannot_end_fails_with_a_named_error_at_its_limit() {
        let (_dir, app) = example_app();
        let data = tempfile::tempdir().unwrap();
        let backend = started(&BackendInputs::load(&app).await.unwrap(), data.path());
        let database = backend.database.clone();
        let (entered, on_entered) = std::sync::mpsc::channel();
        let (release, on_release) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            database.with_writer(move |_| {
                entered.send(()).unwrap();
                on_release.recv().unwrap();
            })
        });
        on_entered.recv_timeout(HANG_GUARD).expect("the writer did not take the held job");
        let (fire, limit) = tokio::sync::oneshot::channel::<()>();
        let stopping = tokio::spawn(backend.stop_until(Stop::Restart, async move {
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
        let data = tempfile::tempdir().unwrap();
        let backend = started(&BackendInputs::load(&app).await.unwrap(), data.path());
        backend.database.panic_writer();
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
            let dir = tempfile::tempdir().unwrap();
            let schema = ferrobase_data::Schema::from_compiled(
                &ferrobase_data::PackageName::parse("app").unwrap(),
                r#"{"formatVersion":5,"collections":{}}"#,
            )
            .unwrap();
            (Arc::new(Database::open(dir.path(), schema, Options::default()).unwrap()), dir)
        };
        let now = |ended: &std::sync::mpsc::Receiver<_>| ended.recv_timeout(HANG_GUARD);

        let (database, _dir) = open();
        assert!(shutdown_within(database, now).is_ok());

        let (database, _dir) = open();
        database.panic_writer();
        assert!(matches!(shutdown_within(database, now), Err(StopError::Panicked)));

        let (database, _dir) = open();
        let held = database.clone();
        let (entered, on_entered) = std::sync::mpsc::channel();
        let (release, on_release) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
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
        let data = tempfile::tempdir().unwrap();
        let backend = started(&BackendInputs::load(&app).await.unwrap(), data.path());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let router = ferrobase_sync::server::router(backend.hub.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        let mut client = Client::connect_raw(port).await;
        backend.hub.until("one open sync socket", |hub| hub.open_sockets() == 1).await;
        let hub = backend.hub.clone();
        let held = hub.hold_task_ends().await;
        let (fire, limit) = tokio::sync::oneshot::channel::<()>();
        let stopping = tokio::spawn(backend.stop_until(Stop::Restart, async move {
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
        let data = tempfile::tempdir().unwrap();
        // b2: the database directory is a file.
        std::fs::write(data.path().join("db"), "x").unwrap();
        let inputs = BackendInputs::load(&app).await.unwrap();
        match start_backend(&inputs, data.path(), &[user()], &crate::Settings::default()) {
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
        let changed = BackendInputs::load(&app).await.unwrap();
        assert!(matches!(start_backend(&changed, data.path(), &[user()], &crate::Settings::default()), Err(StartFailure::Shape(_))));
        std::fs::write(&schema, before).unwrap();
        started(&BackendInputs::load(&app).await.unwrap(), data.path()).stop_until(Stop::Restart, std::future::pending()).await.unwrap();
    }

    #[tokio::test]
    async fn a_backend_starts_stops_and_starts_again_on_the_same_data() {
        let (_dir, app) = example_app();
        let data = tempfile::tempdir().unwrap();
        let inputs = BackendInputs::load(&app).await.unwrap();
        let first = started(&inputs, data.path());
        let writer = User { id: UserId::from(test_id("u1").as_str()), role: String::new() };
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

    #[tokio::test]
    async fn a_migration_that_fails_is_unchanged() {
        let (_dir, app) = example_app();
        let data = tempfile::tempdir().unwrap();
        let file = app.join("packages/notes/migrations/0099_x.sql");
        std::fs::write(&file, "CREATE TABL x (id TEXT);\n").unwrap();
        let inputs = BackendInputs::load(&app).await.unwrap();
        match start_backend(&inputs, data.path(), &[user()], &crate::Settings::default()) {
            Err(StartFailure::Unchanged(error)) => assert!(format!("{error:#}").contains("0099_x.sql"), "{error:#}"),
            Err(other) => panic!("not Unchanged: {:#}", other.into_error()),
            Ok(_) => panic!("a migration that fails started a backend"),
        }
        std::fs::remove_file(&file).unwrap();
        let backend = started(&BackendInputs::load(&app).await.unwrap(), data.path());
        backend.stop_until(Stop::Restart, std::future::pending()).await.unwrap();
    }

    #[tokio::test]
    async fn tables_that_do_not_match_are_shape_with_the_command() {
        let (_dir, app) = example_app();
        let data = tempfile::tempdir().unwrap();
        started(&BackendInputs::load(&app).await.unwrap(), data.path()).stop_until(Stop::Restart, std::future::pending()).await.unwrap();
        replace(
            &app.join("packages/notes/schema.ts"),
            "private: bool({ required: true }),",
            "private: bool({ required: true }),\n            tag: text(),",
        );
        let inputs = BackendInputs::load(&app).await.unwrap();
        match start_backend(&inputs, data.path(), &[user()], &crate::Settings::default()) {
            Err(StartFailure::Shape(text)) => {
                assert!(text.contains("ferrobase migrate generate --package notes --name <name>"), "{text}");
                assert!(text.contains("tag"), "{text}");
            }
            Err(other) => panic!("not Shape: {:#}", other.into_error()),
            Ok(_) => panic!("tables that do not match started a backend"),
        }
    }
}
