//! The crate harness of `mailproto` (feature `test-support`, plan mail-2 ruling 34): a database with the core schema and
//! the schema of the package, the files service, a test clock and a context of the package with its data, follow, seal,
//! keyed hash and users handles. A test of the crate starts one harness for each test; no state is shared between tests.
//!
//! The database is the one of a `TestAuth` server of `ferrobase-auth` (the auth service gives the seal, the keyed hash and
//! the users handles). The server makes the tables of the collections with the statements of the migration generator;
//! the test `the_migration_is_what_the_generator_gives` of the binary proves that the collection part of `0001_mail.sql`
//! is the same text. The harness then runs the private part of `0001_mail.sql`.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ferrobase_auth::ops::{DeleteAnswer, DeleteRequest};
use ferrobase_auth::test_support::{NewTestUser, SettingsPatch, TEST_PUBLIC_URL, TestAuth, TestUser};
use ferrobase_auth::{AuthResult, Caller};
use ferrobase_convert::service::{BackgroundGate, Convert, ConvertSettings, WorkerCommand};
use ferrobase_data::files::{FileLimits, FileUrlKey, Files};
use ferrobase_data::package_scope::{PackageDb, PackageScope};
use ferrobase_data::seed::SeedSource;
use ferrobase_data::{
    Authority, Busy, CollectionName, Database, DbError, NoServerCode, OffboardPlan, OffboardSource, Op, PackageAccess, PackageName, Peers,
    Row, ServerCode, User, UserId, Value,
};
use ferrobase_js::push::{AppPush, AppPushCounts, AppPushFuture, AppPushRemoveFuture, AppPushTarget};
use ferrobase_js::seed::{
    SeedClockInfo, SeedEnv, SeedFuture, SeedRunInfo, SeedServiceError, SeedServices, SeedUser, SeedUserArgs, SeedUserListed,
};
use ferrobase_js::{Bundle, Catalogue, PackageSecretError, PackageSecrets, Pool, PoolSettings, RegistryDecl};
use ferrobase_packages::Supervisor;
use ferrobase_packages::offboard::rust_offboard_steps;
use ferrobase_packages::package_auth::PackageAuth;
use ferrobase_packages::package_convert::PackageConvert;
use ferrobase_packages::package_data::{DataParts, PackageData};
use ferrobase_packages::package_handles::{PackageMac, PackagePush, PackageSeal, PackageUsers, PushRequest};
use ferrobase_packages::rust::audit_registrations;
use ferrobase_packages::rust_package::{BoundListener, PackageContext, PoolSource, RustPackage, RustPackages, SeedContext, SeedEnd};
use ferrobase_sync::auth::SessionKind;
use tokio::sync::watch;
use zeroize::Zeroizing;

use crate::{DECL, Mail};

/// The manager roles of a harness that [`MailHarness::start`] makes.
pub const MANAGER_ROLES: &[&str] = &["owner", "admin"];

/// The roles that the harness's auth settings know.
const ROLES: &str = "owner,admin,member,guest";

/// The manager marker of the compiled schema, as a JSON text (with its quotes).
const MARKER: &str = "\"$managerRoles\"";

/// The line that starts the private part of each section of `0001_mail.sql`.
pub const PRIVATE_MARK: &str = "-- mailproto: the private tables, written by hand (spec 9.3, rulings 5 and 40)\n";

/// The password of each user of [`MailHarness::signed_user`].
const SIGN_IN_PASSWORD: &str = "a-long-test-password-1";

/// The most bytes of one upload in the harness.
const MAX_UPLOAD_BYTES: u64 = 64 * 1024 * 1024;

/// The statements of the private tables: the private part of the `up` section of `0001_mail.sql`. Empty when the file
/// has no such part (the test of the file then fails).
#[must_use]
pub fn private_up() -> &'static str {
    let sql = DECL.migrations.first().map_or("", |file| file.sql);
    let up = sql.split_once("-- down\n").map_or(sql, |(up, _)| up);
    up.split_once(PRIVATE_MARK).map_or("", |(_, private)| private)
}

/// The secrets of the harness: by key. A key that is not in the map has no value. With `fail`, each read fails as a
/// store that cannot be read.
struct HarnessSecrets {
    values: BTreeMap<String, String>,
    fail: bool,
    /// The thread of each read ([`MailHarness::secret_threads`]).
    threads: Arc<Mutex<Vec<std::thread::ThreadId>>>,
}

impl HarnessSecrets {
    /// The secrets `secrets` (key and value).
    fn of(secrets: &[(&str, &str)]) -> HarnessSecrets {
        let values = secrets.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())).collect();
        HarnessSecrets { values, fail: false, threads: Arc::default() }
    }
}

impl PackageSecrets for HarnessSecrets {
    fn get(&self, _package: &PackageName, key: &str) -> Result<Option<Zeroizing<String>>, PackageSecretError> {
        self.threads.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(std::thread::current().id());
        if self.fail {
            return Err(PackageSecretError::Unavailable("the test store fails".to_string()));
        }
        Ok(self.values.get(key).map(|value| Zeroizing::new(value.clone())))
    }
}

/// A fixed MAC key of the signed file URLs.
struct FixedUrlKey;

impl FileUrlKey for FixedUrlKey {
    fn file_url_mac(&self, _parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        Ok([7; 32])
    }
}

/// The harness of one test: see the module text.
pub struct MailHarness {
    /// The auth server: the database, the auth service, the clock and the data directory.
    auth: TestAuth,
    /// The directory of the files service (mode 0700).
    files_dir: tempfile::TempDir,
    cx: Arc<PackageContext>,
    /// The role of each user that [`MailHarness::make_user`] made, by id.
    roles: Mutex<BTreeMap<String, String>>,
    /// The JS pool of [`MailHarness::with_registry`].
    js_pool: Option<Arc<Pool>>,
    /// The files service of the context ([`MailHarness::trim_files`]).
    files: Arc<Files>,
    /// The push service of the context.
    push: Arc<RecordingPush>,
    /// The crash seam of [`MailHarness::with_after_commit_paused`].
    after_commit_paused: bool,
    /// The threads of the reads of the secret store ([`MailHarness::secret_threads`]).
    secret_threads: Arc<Mutex<Vec<std::thread::ThreadId>>>,
}

/// The registries of the catalogue of [`MailHarness::with_registry`].
pub const DEFAULT_CATALOGUE: [RegistryDecl; 3] = [crate::EXTRACT, crate::DELIVERED, crate::FILTERS];

/// A push service of the tests: it records each request, and answers `sent` = the number of target users that have a
/// device ([`RecordingPush::add_device`]); a user with no device gets `sent == 0` and no error (as the push service).
#[derive(Default)]
pub struct RecordingPush {
    sent: watch::Sender<Vec<PushRequest>>,
    devices: Mutex<std::collections::BTreeSet<String>>,
    /// When true, the future of each send panics ([`RecordingPush::set_panics`]).
    panics: std::sync::atomic::AtomicBool,
    /// Each send future that panics holds a clone until its drop ([`RecordingPush::live_sends`]).
    live: Arc<()>,
}

impl std::fmt::Debug for RecordingPush {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordingPush").field("sent", &self.sent.borrow().len()).finish_non_exhaustive()
    }
}

impl RecordingPush {
    /// Gives `user` one device.
    pub fn add_device(&self, user: &str) {
        self.devices.lock().unwrap_or_else(PoisonError::into_inner).insert(user.to_string());
    }

    /// Each request so far, in order.
    #[must_use]
    pub fn requests(&self) -> Vec<PushRequest> {
        self.sent.borrow().clone()
    }

    /// The requests, as a watch: a test waits on it.
    #[must_use]
    pub fn watch(&self) -> watch::Receiver<Vec<PushRequest>> {
        self.sent.subscribe()
    }

    /// When `panics` is true, the future of each later send panics, and it records no request.
    pub fn set_panics(&self, panics: bool) {
        self.panics.store(panics, std::sync::atomic::Ordering::Relaxed);
    }

    /// The number of send futures that panic and are not dropped yet: 0 when no task of a send is left.
    #[must_use]
    pub fn live_sends(&self) -> usize {
        Arc::strong_count(&self.live).saturating_sub(1)
    }
}

/// A send of [`RecordingPush`] that panics; it holds `live` until its drop.
///
/// # Panics
/// Always: this is the panic of the test.
async fn failing_send(live: Arc<()>) -> Result<AppPushCounts, ferrobase_js::push::AppPushRefusal> {
    let _live = live;
    panic!("the test push service fails")
}

/// The handle of the context over a shared [`RecordingPush`].
struct PushHandle(Arc<RecordingPush>);

impl AppPush for PushHandle {
    fn send(&self, request: PushRequest) -> AppPushFuture {
        if self.0.panics.load(std::sync::atomic::Ordering::Relaxed) {
            return Box::pin(failing_send(Arc::clone(&self.0.live)));
        }
        let devices = self.0.devices.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let sent = match &request.target {
            AppPushTarget::Users(users) => users.iter().filter(|user| devices.contains(*user)).count(),
            AppPushTarget::Devices(ids) => ids.len(),
        };
        self.0.sent.send_modify(|requests| requests.push(request));
        let sent = u32::try_from(sent).unwrap_or(u32::MAX);
        // The package reads the counts only, so the fake gives no entry for each device.
        Box::pin(std::future::ready(Ok(AppPushCounts { sent, failed: 0, disabled: 0, devices: Vec::new() })))
    }

    fn remove(&self, target: AppPushTarget) -> AppPushRemoveFuture {
        let mut devices = self.0.devices.lock().unwrap_or_else(PoisonError::into_inner);
        let named = match target {
            AppPushTarget::Users(users) | AppPushTarget::Devices(users) => users,
        };
        let removed = named.iter().filter(|id| devices.remove(*id)).count();
        Box::pin(std::future::ready(Ok(u64::try_from(removed).unwrap_or(u64::MAX))))
    }
}

impl std::fmt::Debug for MailHarness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MailHarness").finish_non_exhaustive()
    }
}

/// The settings of the package: the default of each key of the decl, then `hostname` and `outbound` (the required keys),
/// then `settings`. A value of `settings` that is JSON is that value; another text is a JSON string.
fn settings_map(settings: &[(&str, &str)]) -> BTreeMap<String, Option<serde_json::Value>> {
    let mut map: BTreeMap<String, Option<serde_json::Value>> =
        DECL.config.iter().map(|key| (key.key.to_string(), key.default.and_then(|text| serde_json::from_str(text).ok()))).collect();
    map.insert("hostname".into(), Some(serde_json::json!("mx.example.test")));
    map.insert("outbound".into(), Some(serde_json::json!("direct")));
    for (key, value) in settings {
        let value = serde_json::from_str(value).unwrap_or_else(|_| serde_json::Value::String((*value).to_string()));
        map.insert((*key).to_string(), Some(value));
    }
    map
}

impl MailHarness {
    /// A harness with [`MANAGER_ROLES`] as the manager roles and `settings` as the settings of the package.
    ///
    /// # Panics
    /// When a part does not start: this is a test helper.
    pub async fn start(settings: &[(&str, &str)]) -> MailHarness {
        MailHarness::start_with_managers(settings, MANAGER_ROLES).await
    }

    /// As [`MailHarness::start`], with `managers` as the manager roles (`auth.managerRoles`); an empty list makes no user
    /// a manager.
    ///
    /// # Panics
    /// When a part does not start: this is a test helper.
    pub async fn start_with_managers(settings: &[(&str, &str)], managers: &[&str]) -> MailHarness {
        MailHarness::build(settings, managers, None, None, None, HarnessSecrets::of(&[]), None).await
    }

    /// As [`MailHarness::start`], with `bytes` as the cap of the captured changes of one write
    /// (`Options::max_change_bytes`, default 256 MiB): a test proves that a write stays under a small cap without writing
    /// 256 MiB.
    ///
    /// # Panics
    /// When a part does not start: this is a test helper.
    pub async fn with_change_cap(settings: &[(&str, &str)], bytes: u64) -> MailHarness {
        MailHarness::build(settings, MANAGER_ROLES, None, None, None, HarnessSecrets::of(&[]), Some(bytes)).await
    }

    /// As [`MailHarness::start`], with the secrets `secrets` (key and value; each other secret has no value).
    ///
    /// # Panics
    /// When a part does not start: this is a test helper.
    pub async fn with_secrets(settings: &[(&str, &str)], secrets: &[(&str, &str)]) -> MailHarness {
        MailHarness::build(settings, MANAGER_ROLES, None, None, None, HarnessSecrets::of(secrets), None).await
    }

    /// As [`MailHarness::start`], with a secret store whose each read fails (`secret_unavailable`).
    ///
    /// # Panics
    /// When a part does not start: this is a test helper.
    pub async fn with_failing_secrets(settings: &[(&str, &str)]) -> MailHarness {
        let secrets = HarnessSecrets { values: BTreeMap::new(), fail: true, threads: Arc::default() };
        MailHarness::build(settings, MANAGER_ROLES, None, None, None, secrets, None).await
    }

    /// As [`MailHarness::start`], with a JS pool whose bundle is the package `crm` with the code `code` (plain JS that
    /// imports `ferrobase:server`), and whose catalogue has the registries [`DEFAULT_CATALOGUE`]. The context gives the
    /// pool.
    ///
    /// # Panics
    /// When a part does not start: this is a test helper.
    pub async fn with_registry(settings: &[(&str, &str)], code: &str) -> MailHarness {
        MailHarness::with_registry_catalogue(settings, code, &DEFAULT_CATALOGUE).await
    }

    /// As [`MailHarness::with_registry`], with the registries `catalogue` in the catalogue of the pool (for example only
    /// `mailproto.extract`, so that a call of `mailproto.filters` is a `RegistryError`).
    ///
    /// # Panics
    /// When a part does not start: this is a test helper.
    pub async fn with_registry_catalogue(settings: &[(&str, &str)], code: &str, catalogue: &[RegistryDecl]) -> MailHarness {
        MailHarness::build(settings, MANAGER_ROLES, Some((code, false, catalogue)), None, None, HarnessSecrets::of(&[]), None).await
    }

    /// As [`MailHarness::with_registry`], with one place for the registry calls and no wait for it: a call while another
    /// call holds the place is `Busy` at once. A test holds the place with `__test.wait(gate)` in the code and opens it
    /// with `Pool::open_for_tests` on [`MailHarness::js_pool`].
    ///
    /// # Panics
    /// When a part does not start: this is a test helper.
    pub async fn with_one_registry_place(settings: &[(&str, &str)], code: &str) -> MailHarness {
        MailHarness::build(settings, MANAGER_ROLES, Some((code, true, &DEFAULT_CATALOGUE)), None, None, HarnessSecrets::of(&[]), None).await
    }

    /// The harness with the crash seam of the after-commit work (plan mail-3, Task 12): each instance of
    /// [`MailHarness::offline_instance`] has its runner paused, so its task does not start and its `wake` does nothing
    /// (the cut between the commit and the run). [`MailHarness::restart`] makes an instance with no seam.
    #[must_use]
    pub fn with_after_commit_paused(mut self) -> MailHarness {
        self.after_commit_paused = true;
        self
    }

    /// The push service of the context: it records each send (plan mail-3, Task 12).
    #[must_use]
    pub fn push(&self) -> &Arc<RecordingPush> {
        &self.push
    }

    /// Stops `old`, waits for each of its `tasks`, and makes a new instance on the same context, database and files, with
    /// the hooks of `old`, no crash seam and an empty `FakeDns`; then starts its after-commit tasks
    /// ([`crate::MailInstance::start_after_commit`]) and gives them. The offboard source of the harness build stays set.
    ///
    /// # Panics
    /// When a task of `old` does not end in the hang guard or panics, or the settings do not parse: this is a test helper.
    pub async fn restart(
        &self,
        old: &Arc<crate::MailInstance>,
        tasks: Vec<tokio::task::JoinHandle<()>>,
    ) -> (Arc<crate::MailInstance>, Vec<tokio::task::JoinHandle<()>>) {
        old.stop();
        for task in tasks {
            tokio::time::timeout(CLIENT_HANG_GUARD, task).await.expect("the task ends at the stop").expect("the task does not panic");
        }
        let inst = self.instance_of(old.after_commit_hooks.clone(), false);
        let tasks = inst.start_after_commit();
        (inst, tasks)
    }

    /// As [`MailHarness::offline_instance`], with the after-commit hooks `hooks`.
    ///
    /// # Panics
    /// When the settings do not parse or a hook kind is not valid: this is a test helper.
    #[must_use]
    pub fn offline_instance_with(&self, hooks: Vec<Arc<dyn crate::after_commit::AfterCommitHook>>) -> Arc<crate::MailInstance> {
        self.instance_of(hooks, self.after_commit_paused)
    }

    /// An instance with an empty `FakeDns`, `hooks`, and the crash seam when `paused`.
    fn instance_of(&self, hooks: Vec<Arc<dyn crate::after_commit::AfterCommitHook>>, paused: bool) -> Arc<crate::MailInstance> {
        let dns = crate::dns::FakeDns::from_json(&serde_json::json!({})).expect("the empty DNS table");
        let settings = crate::MailSettings::from_context(&self.cx).expect("the settings");
        let inst = crate::MailInstance::with_hooks(Arc::clone(&self.cx), settings, Arc::new(dns), hooks).expect("valid hooks");
        inst.after_commit.set_paused(paused);
        inst
    }

    /// The JS pool of [`MailHarness::with_registry`]; `None` for another harness.
    #[must_use]
    pub fn js_pool(&self) -> Option<Arc<Pool>> {
        self.js_pool.clone()
    }

    /// As [`MailHarness::start`], with the convert service [`test_convert`] in the context, so that the package starts.
    ///
    /// # Panics
    /// When a part does not start: this is a test helper.
    pub async fn with_convert(settings: &[(&str, &str)]) -> MailHarness {
        MailHarness::build(settings, MANAGER_ROLES, None, Some((test_convert(), BTreeMap::new())), None, HarnessSecrets::of(&[]), None)
            .await
    }

    /// As [`MailHarness::start`], with no settings and with `supervisor` as the supervisor of the context.
    ///
    /// # Panics
    /// When a part does not start: this is a test helper.
    pub async fn start_with_supervisor(supervisor: Arc<dyn Supervisor>) -> MailHarness {
        MailHarness::build(&[], MANAGER_ROLES, None, None, Some(supervisor), HarnessSecrets::of(&[]), None).await
    }

    /// As [`MailHarness::with_convert`], with the bound listeners `bound` in the context, so that the start of the
    /// package serves them (C-M7 of the final review: a test of the stop order).
    ///
    /// # Panics
    /// When a part does not start: this is a test helper.
    pub async fn with_bound(settings: &[(&str, &str)], bound: BTreeMap<String, BoundListener>) -> MailHarness {
        MailHarness::build(settings, MANAGER_ROLES, None, Some((test_convert(), bound)), None, HarnessSecrets::of(&[]), None).await
    }

    /// The harness of each constructor.
    /// `registry`: the code of the JS pool, whether the registry calls have one place and no wait, and the registries of
    /// the catalogue. `convert`: the convert service and the bound listeners of a context that starts. `supervisor`: the
    /// supervisor of the context. `secrets`: the secret store of the context. `change_cap`: the cap of the captured
    /// changes of one write, `None` for the default.
    async fn build(
        settings: &[(&str, &str)],
        managers: &[&str],
        registry: Option<(&str, bool, &[RegistryDecl])>,
        convert: Option<(PackageConvert, BTreeMap<String, BoundListener>)>,
        supervisor: Option<Arc<dyn Supervisor>>,
        secrets: HarnessSecrets,
        change_cap: Option<u64>,
    ) -> MailHarness {
        let compiled = DECL.schema.expect("the decl has a schema");
        let roles: Vec<String> = managers.iter().map(|role| format!("\"{role}\"")).collect();
        // The server fills the marker at start (plan mail-2, Task 1c); the harness fills it the same way.
        let schema = compiled.replace(MARKER, &roles.join(","));
        let package = PackageName::parse(DECL.name).expect("the package name");
        // The audit decls of the package, checked against the merged schema as the start of the server checks them.
        let mut patch = SettingsPatch::default()
            .set("auth.roles", ROLES)
            .app_package_schema(DECL.name, &schema)
            .audit_registered(audit_registrations(&package, &DECL));
        if !managers.is_empty() {
            patch = patch.set("auth.managerRoles", &managers.join(","));
        }
        if let Some(bytes) = change_cap {
            patch = patch.max_change_bytes(bytes);
        }
        let auth = TestAuth::start(patch).await;
        let database = auth.database().clone();
        database.with_writer(|conn| conn.execute_batch(private_up())).expect("the writer").expect("the private tables of 0001_mail.sql");
        let files_dir = ferrobase_testlog::private_tempdir();
        let limits =
            FileLimits { max_upload_bytes: MAX_UPLOAD_BYTES, url_life: Duration::from_secs(3600), unattached: Duration::from_secs(86_400) };
        // The path of `MailHarness::files_root`.
        let files = Arc::new(
            Files::open(&files_dir.path().join("files"), database.clone(), Arc::new(FixedUrlKey), limits, TEST_PUBLIC_URL.into())
                .expect("the files service"),
        );
        let access = Arc::new(PackageAccess::new(BTreeMap::from([(package.clone(), Peers::default())])));
        let scope = PackageScope {
            package: package.clone(),
            private_tables: DECL.private_tables.iter().map(|table| table.to_ascii_lowercase()).collect(),
            access: access.clone(),
        };
        let offboard_scope = scope.clone();
        let service = auth.auth().clone();
        let js_pool = registry.map(|(code, one_place, catalogue)| registry_pool(&database, code, one_place, catalogue));
        let pool = js_pool.clone();
        let pool_source: PoolSource = Arc::new(move || pool.clone());
        let push = Arc::new(RecordingPush::default());
        let secret_threads = Arc::clone(&secrets.threads);
        let cx = PackageContext::new(
            package.clone(),
            PackageDb::new(database.clone(), scope.clone()),
            pool_source,
            settings_map(settings),
            Arc::new(secrets),
            BTreeMap::new(),
        )
        .with_seal(PackageSeal::new(package.clone(), service.clone(), database.clone(), scope))
        .with_mac(PackageMac::new(package.clone(), service.clone()))
        .with_users(PackageUsers::new(package, service.clone()))
        .with_auth(PackageAuth::new(service))
        .with_push(PackagePush::new(Arc::new(PushHandle(Arc::clone(&push)))))
        .with_follow(database.clone())
        .with_data(DataParts {
            database,
            access,
            code: Arc::new(|| Some(Arc::new(NoServerCode) as Arc<dyn ServerCode>)),
            entries: Arc::new(|| None),
            files: Some(Arc::clone(&files)),
        });
        let cx = match convert {
            Some((convert, bound)) => cx.with_convert(convert).with_bound(bound),
            None => cx,
        };
        let cx = Arc::new(match supervisor {
            Some(supervisor) => cx.with_supervisor(supervisor),
            None => cx,
        });
        register_offboard(&auth, &cx, offboard_scope);
        MailHarness { auth, files_dir, cx, roles: Mutex::default(), js_pool, files, push, after_commit_paused: false, secret_threads }
    }

    /// The thread of each read of the secret store of the context, in order (B-I3 of the final review: a test checks
    /// that no read runs on the thread of the async code).
    #[must_use]
    pub fn secret_threads(&self) -> Vec<std::thread::ThreadId> {
        self.secret_threads.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// An instance of the context whose resolver is an empty `FakeDns`: each lookup is `NXDOMAIN`, so a test that ends
    /// the data of a message (the auth checks of Task 11) does no real network lookup.
    ///
    /// # Panics
    /// When the settings do not parse: this is a test helper.
    #[must_use]
    pub fn offline_instance(&self) -> Arc<crate::MailInstance> {
        self.offline_instance_with(Vec::new())
    }

    /// Runs the trim of the files service (`Files::trim`): each unattached file older than the `unattached` limit of
    /// the harness (one day of the test clock) goes. Gives the number of rows that went.
    ///
    /// # Panics
    /// When the trim fails: this is a test helper.
    pub async fn trim_files(&self) -> usize {
        self.files.trim().await.expect("the files trim").rows
    }

    /// The context of the package.
    #[must_use]
    pub fn cx(&self) -> &Arc<PackageContext> {
        &self.cx
    }

    /// The database.
    #[must_use]
    pub fn database(&self) -> &Arc<Database> {
        self.auth.database()
    }

    /// The data directory: the database file and its WAL are there.
    #[must_use]
    pub fn data_dir(&self) -> &std::path::Path {
        self.auth.data_dir()
    }

    /// The root of the files service of the harness.
    #[must_use]
    pub fn files_root(&self) -> std::path::PathBuf {
        self.files_dir.path().join("files")
    }

    /// The test clock of the database.
    #[must_use]
    pub fn clock(&self) -> &ferrobase_sync::test_support::TestClock {
        self.auth.clock()
    }

    /// Makes a `users` row with full authority: its id is `test_id(name)` (`name` has 1 to 12 bytes), with `role`.
    ///
    /// # Panics
    /// When the write fails: this is a test helper.
    pub fn make_user(&self, name: &str, role: &str) -> String {
        let id = ferrobase_data::test_id(name);
        let row: Row = [("id", Value::Text(id.clone())), ("name", Value::Text(name.into())), ("role", Value::Text(role.into()))]
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect();
        let users = CollectionName::parse("users").expect("the users collection");
        self.database().write_as(&Authority::Full, vec![Op::Insert { collection: users, row }]).expect("the user is written");
        self.roles.lock().unwrap_or_else(PoisonError::into_inner).insert(id.clone(), role.into());
        id
    }

    /// As [`MailHarness::make_user`], with the `email` and the `username` of the user. Those columns of `users` are written
    /// in the auth scope, as the auth service writes them.
    ///
    /// # Panics
    /// When the write fails: this is a test helper.
    pub fn make_user_with(&self, name: &str, role: &str, email: Option<&str>, username: Option<&str>) -> String {
        let id = ferrobase_data::test_id(name);
        let optional = |value: Option<&str>| value.map_or(Value::Null, |value| Value::Text(value.to_string()));
        let row: Row = [
            ("id", Value::Text(id.clone())),
            ("name", Value::Text(name.into())),
            ("role", Value::Text(role.into())),
            ("email", optional(email)),
            ("username", optional(username)),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect();
        let users = CollectionName::parse("users").expect("the users collection");
        self.database().system_write(vec![Op::Insert { collection: users, row }], |_| Ok(())).expect("the user is written");
        self.roles.lock().unwrap_or_else(PoisonError::into_inner).insert(id.clone(), role.into());
        id
    }

    /// Deletes the user `id` with the core op `user.delete` (core spec 6a): the row stays in the state "deleted", and the
    /// rows of the package that name the user stay.
    ///
    /// # Panics
    /// When the delete fails: this is a test helper.
    pub async fn delete_user(&self, id: &str) {
        let (service, id) = (self.auth.auth().clone(), id.to_string());
        ferrobase_spawn::spawn_blocking(move || ferrobase_auth::ops::user_delete(&service, &ferrobase_auth::Actor::Cli { uid: 0 }, &id))
            .await
            .expect("the task ends")
            .expect("the user delete");
    }

    /// The admin delete of the user `id` with `request` (plan offboard, D4, C1, C5), as the CLI: the offboard step of
    /// the package runs in the transaction.
    ///
    /// # Errors
    /// The error of the op (`ferrobase_auth::ops::user_delete_to`), for example `offboard_refused`.
    ///
    /// # Panics
    /// When the task of the delete panics: this is a test helper.
    pub async fn delete_user_to(&self, id: &str, request: DeleteRequest) -> AuthResult<DeleteAnswer> {
        let (service, id) = (self.auth.auth().clone(), id.to_string());
        ferrobase_spawn::spawn_blocking(move || {
            ferrobase_auth::ops::user_delete_to(&service, &ferrobase_auth::Actor::Cli { uid: 0 }, &id, &request)
        })
        .await
        .expect("the task ends")
    }

    /// A user with `role` and a password, signed in: its id and the caller of its session. A sign-in is a fresh proof,
    /// so the caller can delete its own account at once ([`MailHarness::delete_own_account`]).
    ///
    /// # Panics
    /// When the write or the sign-in fails: this is a test helper.
    pub async fn signed_caller(&self, role: &str) -> (String, Caller) {
        let new = NewTestUser { role: role.into(), password: Some(SIGN_IN_PASSWORD.into()), ..NewTestUser::default() };
        let user = self.auth.make_user_with(new).await;
        let signed = self.auth.sign_in(&user).await;
        self.roles.lock().unwrap_or_else(PoisonError::into_inner).insert(user.id.clone(), role.into());
        let caller = Caller { user: UserId::from(user.id.clone()), session: signed.session, kind: SessionKind::User, scopes: None };
        (user.id, caller)
    }

    /// The self-delete of `caller` (plan offboard, C6) with `request`: Keep mode.
    ///
    /// # Errors
    /// The error of the op (`ferrobase_auth::ops::account_delete`).
    ///
    /// # Panics
    /// When the task of the delete panics: this is a test helper.
    pub async fn delete_own_account(&self, caller: Caller, request: DeleteRequest) -> AuthResult<DeleteAnswer> {
        let service = self.auth.auth().clone();
        ferrobase_spawn::spawn_blocking(move || ferrobase_auth::ops::account_delete(&service, &caller, &request, &Default::default()))
            .await
            .expect("the task ends")
    }

    /// Removes the row of the user `id`, as the seeds do (core spec 6a): the state "deleted", then the purge of the row in
    /// the auth scope. The foreign keys of the package then act (cascade, set null).
    ///
    /// # Panics
    /// When the delete or the purge fails: this is a test helper.
    pub async fn purge_user(&self, id: &str) {
        self.delete_user(id).await;
        let (service, id) = (self.auth.auth().clone(), id.to_string());
        ferrobase_spawn::spawn_blocking(move || ferrobase_auth::ops::user_purge(&service, &id))
            .await
            .expect("the task ends")
            .expect("the user purge");
    }

    /// A user with `role` and a password, signed in: its id and the value of an `Authorization` header with its access
    /// token (`Bearer <token>`). The sign-in goes to the auth server of the harness (a loopback port of the system).
    ///
    /// # Panics
    /// When the write or the sign-in fails: this is a test helper.
    pub async fn signed_user(&self, role: &str) -> (String, String) {
        let new = NewTestUser { role: role.into(), password: Some(SIGN_IN_PASSWORD.into()), ..NewTestUser::default() };
        let user = self.auth.make_user_with(new).await;
        let signed = self.auth.sign_in(&user).await;
        self.roles.lock().unwrap_or_else(PoisonError::into_inner).insert(user.id.clone(), role.into());
        (user.id, format!("Bearer {}", signed.access_token))
    }

    /// A user with `role` and a password, and an API token of it with `scopes`: its id and the value of an
    /// `Authorization` header with the token.
    ///
    /// # Panics
    /// When the write, the sign-in or the token fails: this is a test helper.
    pub async fn token_user(&self, role: &str, scopes: &[&str]) -> (String, String) {
        let new = NewTestUser { role: role.into(), password: Some(SIGN_IN_PASSWORD.into()), ..NewTestUser::default() };
        let user = self.auth.make_user_with(new).await;
        let token = self.auth.api_token(&user, scopes).await;
        self.roles.lock().unwrap_or_else(PoisonError::into_inner).insert(user.id.clone(), role.into());
        (user.id, format!("Bearer {token}"))
    }

    /// Disables the user `id` through the auth crate, as the CLI of the operator does: the sessions of the user end.
    ///
    /// # Panics
    /// When the disable fails: this is a test helper.
    pub async fn disable_user(&self, id: &str) {
        let actor = ferrobase_auth::Actor::Cli { uid: ferrobase_auth::control::own_uid() };
        self.auth.patch_user(&actor, id, &serde_json::json!({"disabled": true})).await.expect("the disable");
    }

    /// The value of an `Authorization` header of an impersonation session (spec 21) on the user `target` by a new
    /// superuser: a route sees a caller with a mark.
    ///
    /// # Panics
    /// When the writes fail: this is a test helper.
    pub async fn impersonation_bearer(&self, target: &str) -> String {
        let actor = self.auth.make_superuser().await;
        let target = TestUser { id: target.to_string(), email: String::new(), username: None, password: String::new() };
        let signed = self.auth.impersonation_session(&target, &actor).await;
        format!("Bearer {}", signed.access_token)
    }

    /// A sync client of the `/ws` endpoint of the harness's server, signed in with `bearer` (the `Authorization` value of
    /// [`MailHarness::signed_user`]), and the answer to its `hello`.
    ///
    /// # Panics
    /// When `bearer` is not a `Bearer` value: this is a test helper.
    pub async fn socket(&self, bearer: &str) -> (ferrobase_sync::test_support::Client, serde_json::Value) {
        let token = bearer.strip_prefix("Bearer ").expect("a Bearer value");
        self.auth.socket(token).await
    }

    /// A data handle of `user` (an id of [`MailHarness::make_user`]), as server code that acts as the user: the rules,
    /// the field rules and the guards apply.
    ///
    /// # Panics
    /// When the harness did not make `user`, or the context has no data parts.
    #[must_use]
    pub fn as_user(&self, user: &str) -> PackageData {
        let role = self.roles.lock().unwrap_or_else(PoisonError::into_inner).get(user).cloned().expect("a user of make_user");
        self.cx.as_user(User::server(UserId::from(user), role)).expect("the data parts")
    }

    /// A data handle with full authority: no rule runs.
    ///
    /// # Panics
    /// When the context has no data parts.
    #[must_use]
    pub fn system(&self) -> PackageData {
        self.cx.system().expect("the data parts")
    }

    /// Makes the core group `name` (1 to 8 bytes) with each of `users` as a member, with full authority. Gives the id of
    /// the group, `test_id(name)`; the member rows have the ids `test_id("<name>-<index>")`.
    ///
    /// # Panics
    /// When a write fails: this is a test helper.
    pub fn make_group(&self, name: &str, users: &[&str]) -> String {
        let id = ferrobase_data::test_id(name);
        let text = |value: &str| Value::Text(value.to_string());
        let groups = CollectionName::parse("user_groups").expect("the groups collection");
        let row: Row = [("id".to_string(), text(&id)), ("name".to_string(), text(name))].into_iter().collect();
        let mut ops = vec![Op::Insert { collection: groups, row }];
        for (index, user) in users.iter().enumerate() {
            let members = CollectionName::parse("group_members").expect("the group members collection");
            let member = ferrobase_data::test_id(&format!("{name}-{index}"));
            let row: Row = [("id", text(&member)), ("group_id", text(&id)), ("user", text(user))]
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect();
            ops.push(Op::Insert { collection: members, row });
        }
        self.database().write_as(&Authority::Full, ops).expect("the group is written");
        id
    }

    /// Sets the `role` of the user `id` with full authority (for example a member made a guest).
    ///
    /// # Panics
    /// When the write fails: this is a test helper.
    pub fn set_role(&self, id: &str, role: &str) {
        let users = CollectionName::parse("users").expect("the users collection");
        let set: Row = [("role".to_string(), Value::Text(role.to_string()))].into_iter().collect();
        let op = Op::Update { collection: users, id: ferrobase_data::RowId::from(id.to_string()), set };
        self.database().write_as(&Authority::Full, vec![op]).expect("the role is written");
        self.roles.lock().unwrap_or_else(PoisonError::into_inner).insert(id.to_string(), role.into());
    }

    /// A context of the seed of the package for the environment `env`, in a new run of `_seed_runs`, with the seed clock
    /// at [`SEED_START_MS`]; it has the files service of the harness when `with_files` is true (as the seed run gives it).
    /// Its calls block.
    ///
    /// # Panics
    /// When the run cannot start: this is a test helper.
    #[must_use]
    pub fn seed_context(&self, env: &str, with_files: bool) -> (SeedContext, SeedEnd) {
        self.seed_context_at(env, SEED_START_MS, with_files)
    }

    /// As [`MailHarness::seed_context`], with the seed clock at `start_ms`: an in-place run has a clock of the system, so
    /// a second run starts at another time.
    ///
    /// # Panics
    /// When the run cannot start: this is a test helper.
    #[must_use]
    pub fn seed_context_at(&self, env: &str, start_ms: i64, with_files: bool) -> (SeedContext, SeedEnd) {
        let database = self.database().clone();
        let run = database.begin_seed_run(env).expect("the seed run starts");
        let package = PackageName::parse(DECL.name).expect("the package name");
        let access = Arc::new(PackageAccess::new(BTreeMap::from([(package.clone(), Peers::default())])));
        let scope = PackageScope {
            package: package.clone(),
            private_tables: DECL.private_tables.iter().map(|table| table.to_ascii_lowercase()).collect(),
            access,
        };
        // The anchor of a run with no `seed.utcOffsetMinutes`: the UTC day of the start.
        let clock = SeedClockInfo { day: ferrobase_data::seed::day_text(start_ms), utc_offset_minutes: 0 };
        let info = SeedRunInfo { env: SeedEnv::parse(env).expect("the environment"), run, clock };
        let source = Arc::new(SeedSource::new(start_ms, env));
        let (cx, end) =
            SeedContext::new(package, PackageDb::new(database.clone(), scope), database, info, source, Arc::new(NoSeedServices));
        match self.cx.files() {
            Some(files) if with_files => (cx.with_files(files), end),
            _ => (cx, end),
        }
    }

    /// Makes each later read of the database fail, as a read that a stop round stopped: a handle then gets `Busy` for
    /// each read. A test of the path of a database fault (spec 11.1: `451 4.3.0`).
    pub fn break_reads(&self) {
        self.database().script_reads_for_tests(&[true; BROKEN_READS]);
    }
}

impl Drop for MailHarness {
    /// The offboard source holds the package, whose instance holds the context, which holds the auth service: without
    /// the clear, the auth service and its database are never freed.
    fn drop(&mut self) {
        self.auth.auth().clear_offboard();
    }
}

/// The offboard source of a harness: the steps of a started `mailproto` (plan offboard, Task 6), as the backend gives
/// them, with no JS session.
struct HarnessOffboard {
    packages: RustPackages,
    started: BTreeMap<PackageName, Arc<PackageScope>>,
}

impl OffboardSource for HarnessOffboard {
    fn plan(&self) -> Result<OffboardPlan, Busy> {
        Ok(OffboardPlan { session: None, rust: rust_offboard_steps(&self.packages, &self.started) })
    }
}

/// Sets the offboard source of the harness on its auth service: a `Mail` with the instance of `cx` (the ids of its
/// new rows come from that instance's clock), started with `scope`. A harness whose settings do not parse has no
/// instance; its step then fails only when it makes a row.
fn register_offboard(auth: &TestAuth, cx: &Arc<PackageContext>, scope: PackageScope) {
    let mail = Arc::new(Mail::default());
    if let Err(error) = mail.state_for(cx) {
        tracing::debug!(event = "mail_harness_no_instance", code = error.code, "the offboard step of the harness has no instance");
    }
    let packages = RustPackages::new(vec![mail as Arc<dyn RustPackage>]).expect("the Rust packages of the harness");
    let started = BTreeMap::from([(scope.package.clone(), Arc::new(scope))]);
    auth.auth().set_offboard(Arc::new(HarnessOffboard { packages, started }));
}

/// The reads that [`MailHarness::break_reads`] makes fail: more than one test makes.
const BROKEN_READS: usize = 4096;

/// The start of the seed clock of [`MailHarness::seed_context`] (ms).
pub const SEED_START_MS: i64 = 1_798_000_000_000;

/// The services of a seed context of the harness: the seed of the package uses none of them.
struct NoSeedServices;

impl SeedServices for NoSeedServices {
    fn create_user(&self, _package: PackageName, _run: SeedRunInfo, _args: SeedUserArgs) -> SeedFuture<Result<SeedUser, SeedServiceError>> {
        Box::pin(async { Err(SeedServiceError::new("unavailable", "the harness has no seed users")) })
    }

    fn user(&self, _email: String) -> SeedFuture<Result<Option<SeedUser>, SeedServiceError>> {
        Box::pin(async { Ok(None) })
    }

    fn users(
        &self,
        _seeded: Option<bool>,
        _after: Option<String>,
        _limit: u16,
    ) -> SeedFuture<Result<Vec<SeedUserListed>, SeedServiceError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn delete_user(&self, _package: PackageName, _run: SeedRunInfo, _email: String) -> SeedFuture<Result<bool, SeedServiceError>> {
        Box::pin(async { Ok(false) })
    }

    fn asset(&self, _package: PackageName, _path: String) -> SeedFuture<Result<bytes::Bytes, SeedServiceError>> {
        Box::pin(async { Err(SeedServiceError::new("not_found", "the harness has no seed assets")) })
    }
}

/// The name of the JS package of [`MailHarness::with_registry`].
const REGISTRY_APP: &str = "crm";

/// A JS pool of the package [`REGISTRY_APP`] with `code`, whose catalogue has the registries `catalogue`: one shared
/// thread. With `one_place`, the registry calls have one place and no wait for it.
fn registry_pool(database: &Arc<Database>, code: &str, one_place: bool, catalogue: &[RegistryDecl]) -> Arc<Pool> {
    let app = PackageName::parse(REGISTRY_APP).expect("the package name");
    let bundle = Bundle::single(app, code, None, "mailproto-test");
    let mut settings = PoolSettings {
        registries: Catalogue::new(catalogue).expect("the catalogue"),
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        ..PoolSettings::default()
    };
    if one_place {
        settings.registry_calls = 1;
        settings.registry_wait = Duration::ZERO;
    }
    Pool::start(bundle, database.schema(), settings).expect("the pool starts")
}

/// A convert service whose worker never starts (a program that does not exist): the start of the package needs a
/// convert service, and the tests of the job use [`crate::extract::fake::FakeExtractor`]. `convert.requireLandlock`
/// keeps its default, true.
#[must_use]
pub fn test_convert() -> PackageConvert {
    let command = WorkerCommand { program: std::path::PathBuf::from("/nonexistent/ferrobase-convert-worker"), args: Vec::new() };
    PackageConvert::new(Arc::new(Convert::new(ConvertSettings::default(), command)), BackgroundGate::new())
}

/// The limit of one read of [`SmtpClient`]: it fires only when the server does not answer (a failure of the test).
const CLIENT_HANG_GUARD: Duration = Duration::from_secs(60);

/// The stream of an [`SmtpClient`].
enum ClientStream {
    Plain(tokio::net::TcpStream),
    /// A TLS stream after `STARTTLS`, over a TCP stream or a pipe.
    Tls(Box<tokio_rustls::client::TlsStream<Box<dyn ClientIo>>>),
    /// One end of an in-memory pipe whose other end a test gives to a listener (`ChannelAccept`).
    Pipe(tokio::io::DuplexStream),
}

/// A byte stream of the client.
trait ClientIo: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}

impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> ClientIo for T {}

impl ClientStream {
    fn io(&mut self) -> &mut dyn ClientIo {
        match self {
            ClientStream::Plain(stream) => stream,
            ClientStream::Tls(stream) => stream.as_mut(),
            ClientStream::Pipe(stream) => stream,
        }
    }
}

/// An SMTP client of the tests (mail-3 Task 2): it sends bytes as they are and reads one reply at a time.
pub struct SmtpClient {
    stream: ClientStream,
    /// The bytes that the server sent and the client did not read yet.
    buffer: Vec<u8>,
}

impl std::fmt::Debug for SmtpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmtpClient").field("buffered", &self.buffer.len()).finish_non_exhaustive()
    }
}

impl SmtpClient {
    /// A plain connection to `addr`. It reads nothing: the greeting is the first [`SmtpClient::reply`].
    ///
    /// # Panics
    /// When the connection fails: this is a test helper.
    pub async fn connect(addr: std::net::SocketAddr) -> SmtpClient {
        let stream = tokio::net::TcpStream::connect(addr).await.expect("the client connects");
        SmtpClient { stream: ClientStream::Plain(stream), buffer: Vec::new() }
    }

    /// Sends `bytes` in one write and flushes them.
    ///
    /// # Panics
    /// When the write fails: this is a test helper.
    pub async fn send(&mut self, bytes: &[u8]) {
        use tokio::io::AsyncWriteExt as _;
        let stream = self.stream.io();
        let written = async {
            stream.write_all(bytes).await?;
            stream.flush().await
        };
        tokio::time::timeout(CLIENT_HANG_GUARD, written).await.expect("the write ends in the hang guard").expect("the client writes");
    }

    /// A client over `stream`, one end of a pipe whose other end the test gives to a listener. It reads nothing.
    #[must_use]
    pub fn over(stream: tokio::io::DuplexStream) -> SmtpClient {
        SmtpClient { stream: ClientStream::Pipe(stream), buffer: Vec::new() }
    }

    /// Closes the write side of the client: the server reads the end of the stream, and the client can still read.
    ///
    /// # Panics
    /// When the close fails: this is a test helper.
    pub async fn finish(&mut self) {
        use tokio::io::AsyncWriteExt as _;
        self.stream.io().shutdown().await.expect("the client closes its write side");
    }

    /// Reads more bytes into the buffer; 0 at the end of the stream. A reset of the connection is an end too: the server
    /// closed with bytes of the client that it did not read.
    async fn fill(&mut self) -> usize {
        use tokio::io::AsyncReadExt as _;
        let mut chunk = [0_u8; 4096];
        let read = self.stream.io().read(&mut chunk);
        let count = match tokio::time::timeout(CLIENT_HANG_GUARD, read).await.expect("the server answers in the hang guard") {
            Ok(count) => count,
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => 0,
            Err(error) => panic!("the client read failed: {error}"),
        };
        self.buffer.extend_from_slice(&chunk[..count]);
        count
    }

    /// The next reply: its code, and the text of each of its lines (after the code and the separator) with a `\n`
    /// between.
    ///
    /// # Panics
    /// When the stream ends before a full reply, or a line is not a reply line: this is a test helper.
    pub async fn reply(&mut self) -> (u16, String) {
        let mut texts = Vec::new();
        loop {
            let line = loop {
                if let Some(end) = self.buffer.windows(2).position(|pair| pair == b"\r\n") {
                    let line: Vec<u8> = self.buffer.drain(..end + 2).collect();
                    break String::from_utf8(line[..end].to_vec()).expect("a reply line is UTF-8");
                }
                assert!(
                    self.fill().await > 0,
                    "the stream ended before a full reply; it holds {:?}",
                    String::from_utf8_lossy(&self.buffer)
                );
            };
            let code: u16 = line.get(..3).and_then(|code| code.parse().ok()).unwrap_or_else(|| panic!("not a reply line: {line:?}"));
            let separator = line.as_bytes().get(3).copied();
            texts.push(line.get(4..).unwrap_or_default().to_string());
            match separator {
                Some(b'-') => {}
                None | Some(b' ') => return (code, texts.join("\n")),
                Some(_) => panic!("not a reply line: {line:?}"),
            }
        }
    }

    /// The bytes that the server sends up to the end of the stream (empty when it closed with nothing more).
    pub async fn rest(&mut self) -> Vec<u8> {
        while self.fill().await > 0 {}
        std::mem::take(&mut self.buffer)
    }

    /// [`SmtpClient::rest`], but a reset of the connection is `Err(ConnectionReset)`, not an end of the stream.
    ///
    /// # Errors
    /// `ConnectionReset` when the server reset the connection.
    ///
    /// # Panics
    /// The server does not end the stream in the hang guard, or the read fails in another way.
    pub async fn rest_or_reset(&mut self) -> Result<Vec<u8>, std::io::ErrorKind> {
        use tokio::io::AsyncReadExt as _;
        loop {
            let mut chunk = [0_u8; 4096];
            let read = self.stream.io().read(&mut chunk);
            match tokio::time::timeout(CLIENT_HANG_GUARD, read).await.expect("the server ends the stream in the hang guard") {
                Ok(0) => return Ok(std::mem::take(&mut self.buffer)),
                Ok(count) => self.buffer.extend_from_slice(&chunk[..count]),
                Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => return Err(error.kind()),
                Err(error) => panic!("the client read failed: {error}"),
            }
        }
    }

    /// Sends `STARTTLS`, then runs [`SmtpClient::upgrade`].
    ///
    /// # Panics
    /// As [`SmtpClient::upgrade`]: this is a test helper.
    pub async fn starttls(mut self, ca: &[u8], name: &str) -> SmtpClient {
        self.send(b"STARTTLS\r\n").await;
        self.upgrade(ca, name).await
    }

    /// Reads the `220` reply to a `STARTTLS` that the client sent, and runs the handshake for `name`, with the root `ca`
    /// (a DER certificate).
    ///
    /// # Panics
    /// When the reply is not `220`, the server sent more than its reply, the client is TLS already, or the handshake
    /// fails: this is a test helper.
    pub async fn upgrade(mut self, ca: &[u8], name: &str) -> SmtpClient {
        let (code, text) = self.reply().await;
        assert_eq!(code, 220, "the STARTTLS reply: {text}");
        assert!(self.buffer.is_empty(), "the server sent bytes after the STARTTLS reply");
        let plain: Box<dyn ClientIo> = match self.stream {
            ClientStream::Plain(tcp) => Box::new(tcp),
            ClientStream::Pipe(pipe) => Box::new(pipe),
            ClientStream::Tls(_) => panic!("the client is TLS already"),
        };
        let mut roots = rustls::RootCertStore::empty();
        roots.add(rustls_pki_types::CertificateDer::from(ca.to_vec())).expect("the root certificate");
        let config = rustls::ClientConfig::builder_with_provider(ferrobase_tls::provider())
            .with_safe_default_protocol_versions()
            .expect("the protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        let server = rustls_pki_types::ServerName::try_from(name.to_string()).expect("a server name");
        let connect = tokio_rustls::TlsConnector::from(Arc::new(config)).connect(server, plain);
        let tls =
            tokio::time::timeout(CLIENT_HANG_GUARD, connect).await.expect("the handshake ends in the hang guard").expect("the handshake");
        SmtpClient { stream: ClientStream::Tls(Box::new(tls)), buffer: Vec::new() }
    }
}

/// The EICAR test text: each virus scanner finds it as a virus (mail-3 Task 9).
pub const EICAR: &str = r"X5O!P%@AP[4\PZX54(P^)7CC)7}$EICAR-STANDARD-ANTIVIRUS-TEST-FILE!$H+H*";

/// The most bytes of one `INSTREAM` chunk that [`FakeClamd`] takes (ruling 18).
const FAKE_CLAMD_MAX_CHUNK: usize = 64 * 1024;

/// What [`FakeClamd`] read of one scan.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClamdScan {
    /// True when the first bytes were `zINSTREAM\0`.
    pub command_ok: bool,
    /// The length of each chunk, in order (the zero length of the end not included).
    pub chunks: Vec<usize>,
    /// True when the zero length of the end came.
    pub ended: bool,
    /// The bytes of the chunks.
    pub bytes: Vec<u8>,
}

/// How [`FakeClamd`] answers.
#[derive(Debug, Clone, Copy)]
enum ClamdMode {
    /// As clamd: `stream: OK`, or `stream: Eicar-Test-Signature FOUND` when the bytes hold [`EICAR`]; an error text
    /// for a command or a chunk that the protocol does not permit.
    Answer,
    /// It reads the scan and never answers.
    Silent,
    /// It reads the scan and answers this text (with the `\0` end).
    Text(&'static str),
    /// It reads the scan and closes the connection with no answer.
    Close,
}

/// An in-process clamd of the tests on loopback, port 0 (mail-3 Task 9). It records each scan. Its drop stops it and
/// closes each connection.
pub struct FakeClamd {
    scans: Arc<Mutex<Vec<ClamdScan>>>,
    task: tokio::task::JoinHandle<()>,
}

impl std::fmt::Debug for FakeClamd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeClamd").finish_non_exhaustive()
    }
}

impl Drop for FakeClamd {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FakeClamd {
    /// A clamd that answers as clamd does, and its address.
    ///
    /// # Panics
    /// When the bind fails: this is a test helper.
    pub async fn start() -> (FakeClamd, std::net::SocketAddr) {
        FakeClamd::tcp(ClamdMode::Answer).await
    }

    /// A clamd that reads each scan and never answers.
    ///
    /// # Panics
    /// When the bind fails: this is a test helper.
    pub async fn silent() -> (FakeClamd, std::net::SocketAddr) {
        FakeClamd::tcp(ClamdMode::Silent).await
    }

    /// A clamd that answers `text` to each scan (for example `INSTREAM size limit exceeded`).
    ///
    /// # Panics
    /// When the bind fails: this is a test helper.
    pub async fn answering(text: &'static str) -> (FakeClamd, std::net::SocketAddr) {
        FakeClamd::tcp(ClamdMode::Text(text)).await
    }

    /// A clamd that reads each scan up to its end and then closes the connection with no answer.
    ///
    /// # Panics
    /// When the bind fails: this is a test helper.
    pub async fn closing() -> (FakeClamd, std::net::SocketAddr) {
        FakeClamd::tcp(ClamdMode::Close).await
    }

    /// A clamd that answers as clamd does on the unix socket `path`.
    ///
    /// # Panics
    /// When the bind fails: this is a test helper.
    #[must_use]
    pub fn start_unix(path: &std::path::Path) -> FakeClamd {
        let listener = tokio::net::UnixListener::bind(path).expect("the fake clamd binds its socket");
        let scans = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&scans);
        let task = ferrobase_spawn::spawn(async move {
            let mut connections = tokio::task::JoinSet::new();
            while let Ok((stream, _)) = listener.accept().await {
                ferrobase_spawn::spawn_in(&mut connections, fake_clamd_session(stream, ClamdMode::Answer, Arc::clone(&recorded)));
            }
        });
        FakeClamd { scans, task }
    }

    async fn tcp(mode: ClamdMode) -> (FakeClamd, std::net::SocketAddr) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("the fake clamd binds");
        let addr = listener.local_addr().expect("the address of the fake clamd");
        let scans = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&scans);
        let task = ferrobase_spawn::spawn(async move {
            let mut connections = tokio::task::JoinSet::new();
            while let Ok((stream, _)) = listener.accept().await {
                ferrobase_spawn::spawn_in(&mut connections, fake_clamd_session(stream, mode, Arc::clone(&recorded)));
            }
        });
        (FakeClamd { scans, task }, addr)
    }

    /// Each scan that the fake read up to its end or the close of the client, in order. The fake records a scan before
    /// it answers, so a scan that got its answer is in the list.
    #[must_use]
    pub fn scans(&self) -> Vec<ClamdScan> {
        self.scans.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// One connection of [`FakeClamd`].
async fn fake_clamd_session<S>(mut stream: S, mode: ClamdMode, scans: Arc<Mutex<Vec<ClamdScan>>>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let mut scan = ClamdScan::default();
    let mut command = [0_u8; 10];
    let mut framing_ok = stream.read_exact(&mut command).await.is_ok() && command == *b"zINSTREAM\0";
    scan.command_ok = framing_ok;
    while framing_ok {
        let mut length = [0_u8; 4];
        if stream.read_exact(&mut length).await.is_err() {
            break;
        }
        let length = usize::try_from(u32::from_be_bytes(length)).unwrap_or(usize::MAX);
        if length == 0 {
            scan.ended = true;
            break;
        }
        scan.chunks.push(length);
        framing_ok = length <= FAKE_CLAMD_MAX_CHUNK;
        let mut chunk = vec![0_u8; length.min(FAKE_CLAMD_MAX_CHUNK)];
        if !framing_ok || stream.read_exact(&mut chunk).await.is_err() {
            break;
        }
        scan.bytes.extend_from_slice(&chunk);
    }
    let answer = match mode {
        ClamdMode::Silent | ClamdMode::Close => None,
        ClamdMode::Text(text) => Some(text.to_string()),
        ClamdMode::Answer if !scan.command_ok => Some("UNKNOWN COMMAND".to_string()),
        ClamdMode::Answer if !framing_ok || !scan.ended => Some("INSTREAM: framing error".to_string()),
        ClamdMode::Answer if scan.bytes.windows(EICAR.len()).any(|window| window == EICAR.as_bytes()) => {
            Some("stream: Eicar-Test-Signature FOUND".to_string())
        }
        ClamdMode::Answer => Some("stream: OK".to_string()),
    };
    scans.lock().unwrap_or_else(PoisonError::into_inner).push(scan);
    let Some(answer) = answer else {
        if matches!(mode, ClamdMode::Close) {
            // The fake read every byte of the scan, so the close is a clean end of the stream, not a reset.
            let _ = stream.shutdown().await;
            return;
        }
        // Silent: the connection stays open until the client closes it or the fake stops.
        let mut rest = Vec::new();
        let _ = stream.read_to_end(&mut rest).await;
        return;
    };
    let _ = stream.write_all(format!("{answer}\0").as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// One request that [`FakeRspamd`] got.
#[derive(Debug, Clone, Default)]
pub struct RspamdRequest {
    /// The method.
    pub method: String,
    /// The path.
    pub path: String,
    /// Each header, in order: the name in lower case and the value.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
}

impl RspamdRequest {
    /// Each value of the header `name` (lower case), in order.
    #[must_use]
    pub fn values(&self, name: &str) -> Vec<&str> {
        self.headers.iter().filter(|(key, _)| key == name).map(|(_, value)| value.as_str()).collect()
    }
}

/// How [`FakeRspamd`] answers.
#[derive(Debug, Clone)]
enum RspamdMode {
    /// `200` with this body.
    Body(String),
    /// It records the request and never answers.
    Silent,
}

/// An in-process rspamd of the tests on loopback, port 0 (mail-3 Task 9). It records each request. Its drop stops it.
pub struct FakeRspamd {
    requests: Arc<Mutex<Vec<RspamdRequest>>>,
    task: tokio::task::JoinHandle<()>,
}

impl std::fmt::Debug for FakeRspamd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeRspamd").finish_non_exhaustive()
    }
}

impl Drop for FakeRspamd {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FakeRspamd {
    /// An rspamd that answers each request with the JSON `{"action": action, "score": score}`, and its address.
    ///
    /// # Panics
    /// When the bind fails: this is a test helper.
    pub async fn start(action: &str, score: f64) -> (FakeRspamd, std::net::SocketAddr) {
        let body = serde_json::json!({ "action": action, "score": score, "required_score": 15.0 }).to_string();
        FakeRspamd::serve(RspamdMode::Body(body)).await
    }

    /// An rspamd that answers each request with `body` as it is (for example a body that is not JSON).
    ///
    /// # Panics
    /// When the bind fails: this is a test helper.
    pub async fn answering(body: &str) -> (FakeRspamd, std::net::SocketAddr) {
        FakeRspamd::serve(RspamdMode::Body(body.to_string())).await
    }

    /// An rspamd that records each request and never answers.
    ///
    /// # Panics
    /// When the bind fails: this is a test helper.
    pub async fn silent() -> (FakeRspamd, std::net::SocketAddr) {
        FakeRspamd::serve(RspamdMode::Silent).await
    }

    async fn serve(mode: RspamdMode) -> (FakeRspamd, std::net::SocketAddr) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("the fake rspamd binds");
        let addr = listener.local_addr().expect("the address of the fake rspamd");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        let handler = move |method: axum::http::Method, uri: axum::http::Uri, headers: axum::http::HeaderMap, body: bytes::Bytes| {
            let recorded = Arc::clone(&recorded);
            let mode = mode.clone();
            async move {
                let request = RspamdRequest {
                    method: method.to_string(),
                    path: uri.path().to_string(),
                    headers: headers
                        .iter()
                        .map(|(name, value)| (name.as_str().to_string(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
                        .collect(),
                    body: body.to_vec(),
                };
                recorded.lock().unwrap_or_else(PoisonError::into_inner).push(request);
                match mode {
                    RspamdMode::Body(body) => body,
                    RspamdMode::Silent => std::future::pending().await,
                }
            }
        };
        let router = axum::Router::new().fallback(handler);
        let task = ferrobase_spawn::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (FakeRspamd { requests, task }, addr)
    }

    /// Each request that the fake got, in order. The fake records a request before it answers.
    #[must_use]
    pub fn requests(&self) -> Vec<RspamdRequest> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}
