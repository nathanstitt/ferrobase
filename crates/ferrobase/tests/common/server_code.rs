//! A test server for the server code of a fixture app, built in process: the server module of the app (with its source
//! map), the compiled schema of its package `notes`, a pool on held limits, its `after` listener and its job runner.
use std::{path::Path, sync::Arc};

use ferrobase_data::{HookTimer, TestClock};
use ferrobase_js::{Bundle, JobSettings, Jobs, Pool, PoolSettings};
use ferrobase_sync::test_support::{PACKAGE, TestServer, start_with_bundle_of};

#[path = "package_server.rs"]
pub mod package_server;

/// The time of the job clock at the start: 2026-01-01, in ms.
pub const START_MS: i64 = 1_767_225_600_000;

/// The clock of the limits of the pool and of the hooks. It holds each limit (`HookTimer::held`): no limit comes by
/// real time, and a test that wants one moves the clock with `advance`.
pub struct LimitTimer {
    base: std::time::Instant,
    offset: std::sync::Mutex<std::time::Duration>,
}

impl LimitTimer {
    fn new() -> Arc<LimitTimer> {
        Arc::new(LimitTimer { base: std::time::Instant::now(), offset: std::sync::Mutex::default() })
    }

    /// Moves the time forward by `by`.
    pub fn advance(&self, by: std::time::Duration) {
        *self.offset.lock().unwrap() += by;
    }
}

impl HookTimer for LimitTimer {
    fn now(&self) -> std::time::Instant {
        self.base + *self.offset.lock().unwrap()
    }

    /// Moves with the wall clock on a runtime thread (named `ferrobase-js`) only: the CPU clock of a serving thread does
    /// not move, so a move counts once.
    fn thread_cpu(&self) -> Option<std::time::Duration> {
        let on_runtime = std::thread::current().name().is_some_and(|name| name.starts_with("ferrobase-js"));
        Some(if on_runtime { *self.offset.lock().unwrap() } else { std::time::Duration::ZERO })
    }

    fn held(&self) -> bool {
        true
    }
}

/// A server of a built fixture app.
pub struct Built {
    pub server: TestServer,
    pub pool: Arc<Pool>,
    pub jobs: Arc<Jobs>,
    /// The after runner (plan g88, ruling 8): the attempts and the delays of `job_settings`, the places of the pool.
    pub after: Arc<Jobs>,
    /// The clock of the writer and of the jobs; only the test moves it.
    pub clock: Arc<TestClock>,
    /// The clock of the limits of the hooks and of the calls; only the test moves it.
    pub timer: Arc<LimitTimer>,
    /// The copy of the fixture that was built (with a link to the example's `node_modules`).
    pub app: tempfile::TempDir,
    /// What `restart` needs to start the same app again.
    bundle: Bundle,
    pool_settings: PoolSettings,
    job_settings: JobSettings,
}

impl Built {
    /// The bundle that the pool runs (to swap the pool to a copy of it).
    pub fn bundle(&self) -> Bundle {
        self.bundle.clone()
    }

    /// An orderly stop and a start of the same data directory with the same bundle: the job runner, the pool and the
    /// server go, and the database closes in order, so it keeps its id. A client must have dropped its socket first.
    /// The clock of the jobs and the clock of the limits go on. The gates and the counts of the pool start again.
    pub async fn restart(self) -> Built {
        let Built { server, pool, jobs, after, clock, timer, app, bundle, pool_settings, job_settings } = self;
        // The runners and the pool each hold the database and each other: the runners go first.
        drop(jobs);
        drop(after);
        drop(pool);
        let (server, pool) = server
            .restart_with_bundle(ferrobase_sync::test_support::TEST_SCHEMA_VERSION, bundle.clone(), pool_settings.clone(), timer.clone())
            .await;
        pool.hold_limits_for_tests();
        let (jobs, after) = runners(&pool, &server.database, &pool_settings, job_settings);
        Built { server, pool, jobs, after, clock, timer, app, bundle, pool_settings, job_settings }
    }
}

impl Built {
    /// As `restart`, with the server code `bundle` (a build of the app after an edit).
    pub async fn restart_with(mut self, bundle: Bundle) -> Built {
        self.bundle = bundle;
        self.restart().await
    }
}

/// The directory of the fixture `name` (`tests/fixtures/<name>`).
pub fn fixture_dir(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

/// A copy of the fixture `fixture` with a link to the example's `node_modules` (the schema imports
/// `@ferrobase/client/schema`).
pub fn fixture_copy(fixture: &str) -> tempfile::TempDir {
    fixture_copy_of(&fixture_dir(fixture))
}

/// A copy of the fixture app in the directory `dir`, as `fixture_copy`. The fixture's own `node_modules` stays out (CI
/// installs the packages of the boards fixture, and its links are relative): the copy links the example's, which has
/// the same packages.
pub fn fixture_copy_of(dir: &Path) -> tempfile::TempDir {
    let app = ferrobase_testlog::private_tempdir();
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() == "node_modules" {
            continue;
        }
        let target = app.path().join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
    std::os::unix::fs::symlink(modules, app.path().join("node_modules")).unwrap();
    app
}

pub fn copy_dir(from: &Path, to: &Path) {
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

/// The server code of `app` as the pool loads it: the entry module of each package with server code, and their source maps.
pub async fn built_bundle(app: &Path) -> Bundle {
    package_server::built_bundle(app).await
}

/// The compiled schema of the package `notes` of `app`, as JSON text.
pub async fn compiled_schema(app: &Path) -> String {
    let script = ferrobase_build::build_schema_bundle(app, "notes").await.unwrap_or_else(|error| panic!("{error}"));
    ferrobase_log::spawn_blocking(move || ferrobase_js::evaluate_pure(&script, ferrobase_js::LOAD_LIMIT))
        .await
        .unwrap()
        .unwrap_or_else(|error| panic!("the schema does not evaluate: {error}"))
}

/// Builds the fixture app in process (`build_server_module`, the schema of the app) and starts a `TestServer` with its
/// pool, its job runner and its after runner. The limits of the pool and of the hooks are held (a frozen timer
/// and `hold_limits_for_tests`): no limit comes by real time.
pub async fn start_built(fixture: &str, pool: PoolSettings, jobs: JobSettings) -> Built {
    start_built_at(&fixture_dir(fixture), pool, jobs).await
}

/// As `start_built`, for the fixture app in the directory `dir` (a fixture of another crate).
pub async fn start_built_at(dir: &Path, pool_settings: PoolSettings, job_settings: JobSettings) -> Built {
    let app = fixture_copy_of(dir);
    let bundle = built_bundle(app.path()).await;
    let schema_json = compiled_schema(app.path()).await;
    start_built_with(app, &schema_json, bundle, pool_settings, job_settings).await
}

/// As `start_built_at`, for a fixture copy `app` that the test changed after the copy, and its `bundle`.
pub async fn start_built_with(
    app: tempfile::TempDir,
    schema_json: &str,
    bundle: Bundle,
    pool_settings: PoolSettings,
    job_settings: JobSettings,
) -> Built {
    start_built_of(app, &[(PACKAGE, schema_json)], bundle, pool_settings, job_settings).await
}

/// As `start_built_with`, with the compiled schema of each package of `schemas`.
pub async fn start_built_of(
    app: tempfile::TempDir,
    schemas: &[(&str, &str)],
    bundle: Bundle,
    pool_settings: PoolSettings,
    job_settings: JobSettings,
) -> Built {
    let clock = Arc::new(TestClock::at(START_MS));
    let timer = LimitTimer::new();
    let (server, pool) = start_with_bundle_of(schemas, bundle.clone(), pool_settings.clone(), clock.clone(), timer.clone()).await;
    pool.hold_limits_for_tests();
    let (jobs, after) = runners(&pool, &server.database, &pool_settings, job_settings);
    Built { server, pool, jobs, after, clock, timer, app, bundle, pool_settings, job_settings }
}

/// The job runner and the after runner of `pool` on `database`, as the backend starts them (`Jobs::start_pair`).
fn runners(
    pool: &Arc<Pool>,
    database: &Arc<ferrobase_data::Database>,
    pool_settings: &PoolSettings,
    job_settings: JobSettings,
) -> (Arc<Jobs>, Arc<Jobs>) {
    let source: ferrobase_js::JobsPoolSource = {
        let pool = pool.clone();
        Arc::new(move || pool.clone())
    };
    let after = job_settings.for_after_of(pool_settings);
    Jobs::start_pair(source, database.clone(), job_settings, after).unwrap_or_else(|error| panic!("{error}"))
}
