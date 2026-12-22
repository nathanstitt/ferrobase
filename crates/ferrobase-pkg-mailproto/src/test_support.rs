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
use ferrobase_js::seed::{SeedEnv, SeedFuture, SeedRunInfo, SeedServiceError, SeedServices, SeedUser, SeedUserArgs, SeedUserListed};
use ferrobase_js::{Bundle, Catalogue, PackageSecretError, PackageSecrets, Pool, PoolSettings};
use ferrobase_packages::package_auth::PackageAuth;
use ferrobase_packages::package_convert::PackageConvert;
use ferrobase_packages::package_data::{DataParts, PackageData};
use ferrobase_packages::package_handles::{PackageMac, PackageSeal, PackageUsers};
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
    _files_dir: tempfile::TempDir,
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
        let mut patch = SettingsPatch::default().set("auth.roles", ROLES).app_package_schema(DECL.name, &schema);
        if !managers.is_empty() {
            patch = patch.set("auth.managerRoles", &managers.join(","));
        }
        let auth = TestAuth::start(patch).await;
        let database = auth.database().clone();
        database.with_writer(|conn| conn.execute_batch(private_up())).expect("the writer").expect("the private tables of 0001_mail.sql");
        let files_dir = ferrobase_testlog::private_tempdir();
        let limits =
            FileLimits { max_upload_bytes: MAX_UPLOAD_BYTES, url_life: Duration::from_secs(3600), unattached: Duration::from_secs(86_400) };
        let files = Files::open(&files_dir.path().join("files"), database.clone(), Arc::new(FixedUrlKey), limits, TEST_PUBLIC_URL.into())
            .expect("the files service");
        let package = PackageName::parse(DECL.name).expect("the package name");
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
        MailHarness { auth, _files_dir: files_dir, cx: Arc::new(cx), roles: Mutex::default(), js_pool }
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
        let info = SeedRunInfo { env: SeedEnv::parse(env).expect("the environment"), run };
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

pub mod state_rows {
    //! The measurement of state rows in a large shared mailbox (plan mail-2, Task 15, ruling 35; spec 32, risk 9). Not a
    //! test: the example `state_rows` prints its numbers, and the test of the crate checks only its counts.
    use std::time::Instant;

    use bytes::Bytes;
    use ferrobase_data::{Row, Value, test_id};
    use ferrobase_packages::package_data::DataOp;

    use super::MailHarness;
    use crate::MailSettings;
    use crate::backfill::backfill_mailbox_with_hook;
    use crate::ids::{ClockIds, RowIds};
    use crate::model::{Direction, SpecialFolder, Verdict};
    use crate::rows::{MAILBOXES, MEMBERS};
    use crate::store::blob::{RawSource, put_raw};
    use crate::store::deliver::{CopyMeta, CopyOutcome, CopyTarget, QuotaMode, StateTarget, Store, store_copy};
    use crate::store::parse::{ParseLimits, parse_message};

    /// The result of one [`run`].
    #[derive(Debug, Clone, PartialEq)]
    pub struct Report {
        /// The members of the shared mailbox before the backfill.
        pub members: usize,
        /// The deliveries to the shared mailbox.
        pub messages: usize,
        /// The state rows of the mailbox after the deliveries, before the backfill.
        pub state_rows: u64,
        /// The state rows of the mailbox after the backfill of the new member.
        pub state_rows_after_backfill: u64,
        /// The median time of one `store_copy` (ms).
        pub delivery_ms_p50: f64,
        /// The 99th percentile of the time of one `store_copy` (ms).
        pub delivery_ms_p99: f64,
        /// The time of the backfill of the new member (ms).
        pub backfill_ms: f64,
        /// The time of each page of the backfill (ms), in page order.
        pub backfill_ms_per_page: Vec<f64>,
        /// The bytes of the files of the data directory (the database and its WAL) after the backfill.
        pub db_bytes: u64,
    }

    impl Report {
        /// The JSON form of the report, with `machine`, the name of the machine of the run. The times of the pages are
        /// also given as their median and their largest value.
        #[must_use]
        pub fn json(&self, machine: &str) -> serde_json::Value {
            let mut pages = self.backfill_ms_per_page.clone();
            pages.sort_by(f64::total_cmp);
            serde_json::json!({
                "machine": machine,
                "members": self.members,
                "messages": self.messages,
                "state_rows": self.state_rows,
                "state_rows_after_backfill": self.state_rows_after_backfill,
                "delivery_ms_p50": self.delivery_ms_p50,
                "delivery_ms_p99": self.delivery_ms_p99,
                "backfill_ms": self.backfill_ms,
                "backfill_pages": pages.len(),
                "backfill_page_ms_p50": percentile(&pages, 500),
                "backfill_page_ms_max": pages.last().copied().unwrap_or(0.0),
                "backfill_ms_per_page": self.backfill_ms_per_page,
                "db_bytes": self.db_bytes,
            })
        }
    }

    /// Why a run stopped.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct RunError(pub String);

    impl std::fmt::Display for RunError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(&self.0)
        }
    }

    impl std::error::Error for RunError {}

    /// A step that failed: `what` and the error.
    fn failed<E: std::fmt::Debug>(what: &'static str) -> impl FnOnce(E) -> RunError {
        move |error| RunError(format!("{what}: {error:?}"))
    }

    /// The fixture of each delivery.
    const FIXTURE: &str = include_str!("../tests/fixtures/plain.eml");

    /// The `Message-ID` line of [`FIXTURE`].
    const FIXTURE_ID: &str = "Message-ID: <plain-1@example.test>";

    /// The `Subject` line of [`FIXTURE`].
    const FIXTURE_SUBJECT: &str = "Subject: =?UTF-8?Q?Re:_Caf=C3=A9_meeting?=";

    /// The time of the first delivery (ms).
    const T0: i64 = 1_800_000_000_000;

    /// The most bytes of one raw blob (the default `maxMessageBytes`, 25 MiB).
    const BLOB_LIMIT: u64 = 26_214_400;

    /// The parse limits of production (256 parts, 25 MiB) with 1 MiB of body text.
    const LIMITS: ParseLimits = ParseLimits { max_parts: 256, max_text_bytes: 1 << 20, max_message_bytes: 26_214_400 };

    /// The id of the shared mailbox.
    const MAILBOX_NAME: &str = "box-shared";

    /// The name of the new member of the backfill (a name that no `u<number>` member has).
    const NEW_MEMBER: &str = "new-member";

    /// The bytes of [`FIXTURE`] with its own `Message-ID` and `Subject` for the delivery `number`: the same bytes would be a
    /// duplicate (spec 10.1), and the same subject would put each message in one thread.
    fn delivery_bytes(number: usize) -> Result<Vec<u8>, RunError> {
        if !FIXTURE.contains(FIXTURE_ID) || !FIXTURE.contains(FIXTURE_SUBJECT) {
            return Err(RunError("the fixture plain.eml has other headers".into()));
        }
        let raw = FIXTURE.replace(FIXTURE_ID, &format!("Message-ID: <plain-{number}@example.test>"));
        Ok(raw.replace(FIXTURE_SUBJECT, &format!("Subject: Topic {number}")).into_bytes())
    }

    /// The milliseconds of `since` to now.
    fn ms_since(since: Instant) -> f64 {
        since.elapsed().as_secs_f64() * 1000.0
    }

    /// The value at `per_mille` thousandths of `sorted` (nearest rank, rounded down); 0 for an empty list.
    fn percentile(sorted: &[f64], per_mille: usize) -> f64 {
        let index = sorted.len().saturating_sub(1).saturating_mul(per_mille) / 1000;
        sorted.get(index).copied().unwrap_or(0.0)
    }

    /// The state rows of `mailbox` (static SQL with a bound value).
    fn state_count(harness: &MailHarness, mailbox: &str) -> Result<u64, RunError> {
        let mailbox = mailbox.to_string();
        let count = harness.database().with_writer(move |conn| {
            conn.query_row("SELECT count(*) FROM mailproto_states WHERE mailbox = ?1", [mailbox], |row| row.get::<_, i64>(0))
        });
        let count = count.map_err(failed("the writer"))?.map_err(failed("the count of state rows"))?;
        u64::try_from(count).map_err(failed("the count of state rows"))
    }

    /// The bytes of the regular files of `dir` and of its directories.
    fn dir_bytes(dir: &std::path::Path) -> Result<u64, RunError> {
        let mut total = 0;
        for entry in std::fs::read_dir(dir).map_err(failed("the data directory"))? {
            let entry = entry.map_err(failed("the data directory"))?;
            let meta = std::fs::symlink_metadata(entry.path()).map_err(failed("a file of the data directory"))?;
            if meta.is_dir() {
                total += dir_bytes(&entry.path())?;
            } else if meta.is_file() {
                total += meta.len();
            }
        }
        Ok(total)
    }

    /// The time of each page of a backfill from the calls of its hook: `calls` holds the time and the batch count of each
    /// call. A page starts at a call whose batch count is that of the call before it (the run found no more work in the
    /// page before and read the next page); the first page starts at `start` and the last ends at `end`. So each time
    /// holds the work of one page and the read of the next page.
    fn page_times(start: Instant, calls: &[(Instant, usize)], end: Instant) -> Vec<f64> {
        let mut marks = vec![start];
        marks.extend(calls.windows(2).filter(|pair| pair[0].1 == pair[1].1).map(|pair| pair[1].0));
        marks.push(end);
        marks.windows(2).map(|pair| pair[1].duration_since(pair[0]).as_secs_f64() * 1000.0).collect()
    }

    /// A harness with one shared mailbox of `members` members (role `member`), `messages` deliveries of the fixture
    /// `plain.eml` through `store_copy` (each with its own `Message-ID` and subject, each an unread inbox state for each
    /// member), then one new member and its `backfill_mailbox`. The database is on disk, in the data directory of the
    /// harness (a private directory, mode 0700). The time of a delivery is the time of `store_copy` alone: the blob is
    /// stored before it.
    ///
    /// # Errors
    /// A step that fails.
    pub async fn run(members: usize, messages: usize) -> Result<Report, RunError> {
        let harness = MailHarness::start(&[]).await;
        harness.clock().set(T0);
        let settings = MailSettings::from_context(harness.cx()).map_err(failed("the settings"))?;
        let files = harness.cx().files().ok_or_else(|| RunError("the harness has no files service".into()))?;
        let ids = ClockIds::new(harness.cx().clock());
        let system = harness.system();
        let mailbox = test_id(MAILBOX_NAME);
        let text = |value: &str| Value::Text(value.to_string());
        let fields = |pairs: Vec<(&str, Value)>| -> Row { pairs.into_iter().map(|(key, value)| (key.to_string(), value)).collect() };
        system
            .insert(MAILBOXES, fields(vec![("id", text(&mailbox)), ("kind", text("shared")), ("name", text("shared"))]))
            .map_err(failed("the mailbox"))?;
        let mut users = Vec::with_capacity(members);
        let mut ops = Vec::with_capacity(members);
        for number in 0..members {
            let user = harness.make_user(&format!("u{number}"), "member");
            let row = vec![
                ("id", text(&test_id(&format!("m{number}")))),
                ("mailbox", text(&mailbox)),
                ("user", text(&user)),
                ("role", text("member")),
            ];
            ops.push(DataOp::Insert { collection: MEMBERS.to_string(), row: fields(row) });
            users.push(user);
        }
        if !ops.is_empty() {
            system.batch(ops).map_err(failed("the members"))?;
        }
        let target = CopyTarget {
            mailbox: mailbox.clone(),
            delivered_to: None,
            users: users
                .iter()
                .map(|user| StateTarget { user: user.clone(), folder: SpecialFolder::Inbox, seen: false, flagged: false })
                .collect(),
        };

        let mut delivery_ms = Vec::with_capacity(messages);
        for number in 0..messages {
            let raw = delivery_bytes(number)?;
            let blob =
                put_raw(&files, None, RawSource::Bytes(Bytes::copy_from_slice(&raw)), BLOB_LIMIT).await.map_err(failed("the blob"))?;
            let parsed = parse_message(&raw, &LIMITS);
            let offset = i64::try_from(number).map_err(failed("the delivery number"))?;
            let meta = CopyMeta {
                id: ids.new_id().map_err(failed("the message id"))?,
                direction: Direction::In,
                verdict: Verdict::Accept,
                score: 0.0,
                reasons: Vec::new(),
                auth: None,
                envelope_from: None,
                sent_by: None,
                received_at: T0 + offset,
                quota: QuotaMode::Grace,
            };
            let store = Store { data: &system, files: &files, settings: &settings, ids: &ids };
            let started = Instant::now();
            let outcome = store_copy(store, &blob, &parsed, &target, &meta, &[]).map_err(failed("a delivery"))?;
            delivery_ms.push(ms_since(started));
            if !matches!(outcome, CopyOutcome::Stored { .. }) {
                return Err(RunError(format!("the delivery {number} was not stored: {outcome:?}")));
            }
        }
        let state_rows = state_count(&harness, &mailbox)?;

        let new_member = harness.make_user(NEW_MEMBER, "member");
        let row = vec![("id", text(&test_id("m-new"))), ("mailbox", text(&mailbox)), ("user", text(&new_member)), ("role", text("member"))];
        system.insert(MEMBERS, fields(row)).map_err(failed("the new member"))?;
        let mut calls = Vec::new();
        let started = Instant::now();
        backfill_mailbox_with_hook(&system, &ids, &mailbox, &mut |batches| calls.push((Instant::now(), batches)))
            .map_err(failed("the backfill"))?;
        let ended = Instant::now();
        let state_rows_after_backfill = state_count(&harness, &mailbox)?;

        delivery_ms.sort_by(f64::total_cmp);
        Ok(Report {
            members,
            messages,
            state_rows,
            state_rows_after_backfill,
            delivery_ms_p50: percentile(&delivery_ms, 500),
            delivery_ms_p99: percentile(&delivery_ms, 990),
            backfill_ms: ended.duration_since(started).as_secs_f64() * 1000.0,
            backfill_ms_per_page: page_times(started, &calls, ended),
            db_bytes: dir_bytes(harness.data_dir())?,
        })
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
