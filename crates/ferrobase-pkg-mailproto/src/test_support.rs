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

use ferrobase_auth::test_support::{NewTestUser, SettingsPatch, TEST_PUBLIC_URL, TestAuth};
use ferrobase_convert::service::{BackgroundGate, Convert, ConvertSettings, WorkerCommand};
use ferrobase_data::files::{FileLimits, FileUrlKey, Files};
use ferrobase_data::package_scope::{PackageDb, PackageScope};
use ferrobase_data::seed::SeedSource;
use ferrobase_data::{
    Authority, CollectionName, Database, DbError, NoServerCode, Op, PackageAccess, PackageName, Peers, Row, ServerCode, User, UserId, Value,
};
use ferrobase_js::seed::{
    SeedClockInfo, SeedEnv, SeedFuture, SeedRunInfo, SeedServiceError, SeedServices, SeedUser, SeedUserArgs, SeedUserListed,
};
use ferrobase_js::{Bundle, Catalogue, PackageSecretError, PackageSecrets, Pool, PoolSettings};
use ferrobase_packages::package_auth::PackageAuth;
use ferrobase_packages::package_convert::PackageConvert;
use ferrobase_packages::package_data::{DataParts, PackageData};
use ferrobase_packages::package_handles::{PackageMac, PackageSeal, PackageUsers};
use ferrobase_packages::rust::audit_registrations;
use ferrobase_packages::rust_package::{PackageContext, PoolSource, SeedContext, SeedEnd};
use zeroize::Zeroizing;

use crate::DECL;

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

/// No secret has a value in the harness.
struct NoSecrets;

impl PackageSecrets for NoSecrets {
    fn get(&self, _package: &PackageName, _key: &str) -> Result<Option<Zeroizing<String>>, PackageSecretError> {
        Ok(None)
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
        MailHarness::build(settings, managers, None, None).await
    }

    /// As [`MailHarness::start`], with a JS pool whose bundle is the package `crm` with the code `code` (plain JS that
    /// imports `ferrobase:server`), and whose catalogue has the registry `mailproto.extract`. The context gives the pool.
    ///
    /// # Panics
    /// When a part does not start: this is a test helper.
    pub async fn with_registry(settings: &[(&str, &str)], code: &str) -> MailHarness {
        MailHarness::build(settings, MANAGER_ROLES, Some((code, false)), None).await
    }

    /// As [`MailHarness::with_registry`], with one place for the registry calls and no wait for it: a call while another
    /// call holds the place is `Busy` at once. A test holds the place with `__test.wait(gate)` in the code and opens it
    /// with `Pool::open_for_tests` on [`MailHarness::js_pool`].
    ///
    /// # Panics
    /// When a part does not start: this is a test helper.
    pub async fn with_one_registry_place(settings: &[(&str, &str)], code: &str) -> MailHarness {
        MailHarness::build(settings, MANAGER_ROLES, Some((code, true)), None).await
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
        MailHarness::build(settings, MANAGER_ROLES, None, Some(test_convert())).await
    }

    /// The harness of each constructor.
    /// `registry`: the code of the JS pool, and whether the registry calls have one place and no wait.
    async fn build(
        settings: &[(&str, &str)],
        managers: &[&str],
        registry: Option<(&str, bool)>,
        convert: Option<PackageConvert>,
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
        let auth = TestAuth::start(patch).await;
        let database = auth.database().clone();
        database.with_writer(|conn| conn.execute_batch(private_up())).expect("the writer").expect("the private tables of 0001_mail.sql");
        let files_dir = ferrobase_testlog::private_tempdir();
        let limits =
            FileLimits { max_upload_bytes: MAX_UPLOAD_BYTES, url_life: Duration::from_secs(3600), unattached: Duration::from_secs(86_400) };
        // The path of `MailHarness::files_root`.
        let files = Files::open(&files_dir.path().join("files"), database.clone(), Arc::new(FixedUrlKey), limits, TEST_PUBLIC_URL.into())
            .expect("the files service");
        let access = Arc::new(PackageAccess::new(BTreeMap::from([(package.clone(), Peers::default())])));
        let scope = PackageScope {
            package: package.clone(),
            private_tables: DECL.private_tables.iter().map(|table| table.to_ascii_lowercase()).collect(),
            access: access.clone(),
        };
        let service = auth.auth().clone();
        let js_pool = registry.map(|(code, one_place)| registry_pool(&database, code, one_place));
        let pool = js_pool.clone();
        let pool_source: PoolSource = Arc::new(move || pool.clone());
        let cx = PackageContext::new(
            package.clone(),
            PackageDb::new(database.clone(), scope.clone()),
            pool_source,
            settings_map(settings),
            Arc::new(NoSecrets),
            BTreeMap::new(),
        )
        .with_seal(PackageSeal::new(package.clone(), service.clone(), database.clone(), scope))
        .with_mac(PackageMac::new(package.clone(), service.clone()))
        .with_users(PackageUsers::new(package, service.clone()))
        .with_auth(PackageAuth::new(service))
        .with_follow(database.clone())
        .with_data(DataParts {
            database,
            access,
            code: Arc::new(|| Some(Arc::new(NoServerCode) as Arc<dyn ServerCode>)),
            entries: Arc::new(|| None),
            files: Some(Arc::new(files)),
        });
        let cx = match convert {
            Some(convert) => cx.with_convert(convert),
            None => cx,
        };
        MailHarness { auth, files_dir, cx: Arc::new(cx), roles: Mutex::default(), js_pool }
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

/// A JS pool of the package [`REGISTRY_APP`] with `code`, whose catalogue has `mailproto.extract`: one shared thread.
/// With `one_place`, the registry calls have one place and no wait for it.
fn registry_pool(database: &Arc<Database>, code: &str, one_place: bool) -> Arc<Pool> {
    let app = PackageName::parse(REGISTRY_APP).expect("the package name");
    let bundle = Bundle::single(app, code, None, "mailproto-test");
    let mut settings = PoolSettings {
        registries: Catalogue::new(&[crate::EXTRACT]).expect("the catalogue"),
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
