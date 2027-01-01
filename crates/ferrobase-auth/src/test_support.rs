//! The test helpers of the auth crate (feature `test-support`): [`TestAuth`], a server of `/api/auth` on a free port
//! with a database in a temporary directory, a hub and a [`TestClock`]; and a raw HTTP client, so that a test can send
//! any bytes (a header that is not UTF-8, a body with chunks). Later tasks add to it.
use std::{
    net::SocketAddr,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use ferrobase_config::Layers;
use ferrobase_data::{
    Clock as _, CollectionName, Database, Op, Options, PackageName, Row, Schema, UserChange, Value as DataValue, test_id,
};
use ferrobase_sync::{
    limits::{AllowedOrigin, HubConfig},
    server::Hub,
    test_support::{CORE_SCHEMA, Client, TEST_SCHEMA_VERSION, TestClock},
};
use rusqlite::OptionalExtension as _;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{
    http::{HttpState, api_with},
    mail::{CaptureMailer, DroppedMail, Mail, MailError, Mailer},
    names,
    secrets::{EnvValues, MasterKey},
    service::{Auth, AuthParts},
    settings::AuthSettings,
    user_changes::UserChanges,
};

/// The hold of [`TestAuth::hold_mails`]: each send says that it came, on `reached`, then waits for one value of
/// `release` (or for its drop, which lets each send go).
type MailGate = (std::sync::mpsc::Sender<()>, Arc<Mutex<std::sync::mpsc::Receiver<()>>>);

/// The mailer of a test server: the capture mailer, which refuses each mail while `failing` is true, and holds each
/// mail while a test holds the mails. It keeps each note of a mail that auth did not send.
struct SwitchMailer {
    capture: Arc<CaptureMailer>,
    failing: Arc<AtomicBool>,
    gate: Arc<Mutex<Option<MailGate>>>,
    dropped: Arc<Mutex<Vec<DroppedMail>>>,
}

impl Mailer for SwitchMailer {
    fn send(&self, mail: Mail) -> Result<(), MailError> {
        let gate = self.gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if let Some((reached, release)) = gate {
            let _ = reached.send(());
            let _ = release.lock().unwrap_or_else(std::sync::PoisonError::into_inner).recv();
        }
        if self.failing.load(Ordering::SeqCst) {
            return Err(MailError("the test mailer refuses each mail".to_string()));
        }
        self.capture.send(mail)
    }

    fn dropped(&self, mail: DroppedMail) {
        self.dropped.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(mail);
    }
}

/// The mails of a test server held by [`TestAuth::hold_mails`].
#[derive(Debug)]
pub struct MailHold {
    /// One value for each send that came to the mailer and waits.
    pub reached: std::sync::mpsc::Receiver<()>,
    /// One value lets one waiting send go; the drop lets each go, also each later one.
    pub release: std::sync::mpsc::Sender<()>,
}

/// The password hashes of a test server held by [`TestAuth::hold_hashes`] (plan dav-1a, Task 4): each hash says that
/// it reached the gate, then waits on its blocking thread until [`HashHold::open`]. The drop opens the gate, so a test
/// that fails does not leave a hash that waits.
#[derive(Debug)]
pub struct HashHold {
    reached: tokio::sync::mpsc::UnboundedReceiver<()>,
    open: Arc<(Mutex<bool>, std::sync::Condvar)>,
}

impl HashHold {
    /// Ends when one more hash reached the gate.
    ///
    /// # Panics
    ///
    /// When the gate is gone: this is a test helper.
    pub async fn reached(&mut self) {
        self.reached.recv().await.expect("a hash reaches the gate");
    }

    /// Opens the gate: each held hash runs, and each later hash passes.
    pub fn open(&self) {
        let (open, opened) = &*self.open;
        *open.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        opened.notify_all();
    }
}

impl Drop for HashHold {
    fn drop(&mut self) {
        self.open();
    }
}

/// The public URL of a test server when the patch gives none.
pub const TEST_PUBLIC_URL: &str = "https://app.example.test";

/// The installed packages of a [`TestAuth`]: a start of another package is `not_found`.
pub const TEST_SESSION_PACKAGES: [&str; 2] = ["demo", "other"];

/// The start-time settings of a test server, as flags: (key, value), and the variables of its process environment.
#[derive(Debug, Clone, Default)]
pub struct SettingsPatch {
    /// The flags, in order; a later one wins.
    pub flags: Vec<(String, String)>,
    /// The `FERROBASE_` variables of the process environment of the settings (such as a provider's client secret).
    pub env: Vec<(String, String)>,
    /// The compiled schema of the package `demo` in place of [`APP_SCHEMA`]: a test of the routes of an app gives the
    /// collections that its server code uses.
    pub app_schema: Option<String>,
    /// The name of the package of [`SettingsPatch::app_schema`] in place of `demo`: a test of the rules of a real package
    /// gives the name that the package has in an app, and a test of a fixture app gives the package that its server code
    /// writes.
    pub app_package: Option<String>,
    /// The directory of the mail templates of the app (`<app>/mail/`), over the defaults.
    pub mail_dir: Option<std::path::PathBuf>,
    /// The secret keys of a package, with true for a key that a `required` list names (the secrets of the test registry
    /// are in each server).
    pub secret_keys: Vec<(String, bool)>,
    /// The secret keys that hold a list of items (a stored item is one `set`; the env gives all as one value).
    pub repeat_secret_keys: Vec<(String, crate::config_secrets::ItemKey)>,
    /// The wrapped tables of the Rust packages (ruling 5 of plan mail-1b): the key load, the key check and the rotation
    /// of the server see them.
    pub package_wrapped: Vec<crate::secrets::PackageWrapped>,
    /// The collections that the audit log records (design `docs/specs/2026-12-22-audit-core-design.md`), each with its
    /// fields: the server sets them from the registrations; this test server from the patch.
    pub audit: Vec<(String, Vec<String>)>,
    /// The audit registrations of a package (a Rust decl), checked against the merged schema at start as the server
    /// checks them (`AuditSet::add`): a refused one stops the start of the test server.
    pub audit_registrations: Vec<ferrobase_data::AuditRegistration>,
    /// The cap of the captured changes of one write ([`Options::max_change_bytes`]); `None` keeps the default of the
    /// database.
    pub max_change_bytes: Option<u64>,
}

impl SettingsPatch {
    /// The patch with `bytes` as the cap of the captured changes of one write (see
    /// [`SettingsPatch::max_change_bytes`]).
    #[must_use]
    pub fn max_change_bytes(mut self, bytes: u64) -> SettingsPatch {
        self.max_change_bytes = Some(bytes);
        self
    }

    /// The patch with the audit log on `collection` (an address), for its `fields`, with no parent.
    #[must_use]
    pub fn audit(mut self, collection: &str, fields: &[&str]) -> SettingsPatch {
        self.audit.push((collection.to_string(), fields.iter().map(ToString::to_string).collect()));
        self
    }

    /// The patch with `registrations` added to the audit log, with their checks (see
    /// [`SettingsPatch::audit_registrations`]).
    #[must_use]
    pub fn audit_registered(mut self, registrations: Vec<ferrobase_data::AuditRegistration>) -> SettingsPatch {
        self.audit_registrations.extend(registrations);
        self
    }

    /// The patch with `tables` as the wrapped tables of the Rust packages.
    #[must_use]
    pub fn package_wrapped(mut self, tables: Vec<crate::secrets::PackageWrapped>) -> SettingsPatch {
        self.package_wrapped = tables;
        self
    }

    /// The patch with one more secret key of a package; `restart` is true when a `required` list names the key.
    #[must_use]
    pub fn secret_key(mut self, key: &str, restart: bool) -> SettingsPatch {
        self.secret_keys.push((key.to_string(), restart));
        self
    }

    /// The patch with one more secret key that holds a list of items; `item_key` is the key of the host of an item.
    #[must_use]
    pub fn repeat_secret_key(mut self, key: &str, item_key: crate::config_secrets::ItemKey) -> SettingsPatch {
        self.repeat_secret_keys.push((key.to_string(), item_key));
        self
    }

    /// The patch with `dir` as the directory of the mail templates of the app.
    #[must_use]
    pub fn mail_dir(mut self, dir: &std::path::Path) -> SettingsPatch {
        self.mail_dir = Some(dir.to_path_buf());
        self
    }

    /// The patch with `schema` (compiled JSON) as the package `demo`.
    #[must_use]
    pub fn app_schema(mut self, schema: &str) -> SettingsPatch {
        self.app_schema = Some(schema.to_string());
        self
    }

    /// The patch with `name` as the name of the package of the app schema.
    #[must_use]
    pub fn app_package(mut self, name: &str) -> SettingsPatch {
        self.app_package = Some(name.to_string());
        self
    }

    /// The patch with `schema` (compiled JSON) as the package `package`.
    #[must_use]
    pub fn app_package_schema(self, package: &str, schema: &str) -> SettingsPatch {
        self.app_package(package).app_schema(schema)
    }

    /// The patch with one more flag.
    #[must_use]
    pub fn set(mut self, key: &str, value: &str) -> SettingsPatch {
        self.flags.push((key.to_string(), value.to_string()));
        self
    }

    /// The patch with one more variable of the process environment.
    #[must_use]
    pub fn env(mut self, name: &str, value: &str) -> SettingsPatch {
        self.env.push((name.to_string(), value.to_string()));
        self
    }

    fn settings(&self) -> AuthSettings {
        let mut flags = self.flags.clone();
        if !flags.iter().any(|(key, _)| key == "http.publicUrl") {
            flags.push(("http.publicUrl".to_string(), TEST_PUBLIC_URL.to_string()));
        }
        let process = self.env.iter().cloned().collect();
        let layers =
            Layers { flags, flag_names: AuthSettings::flag_names(), env: EnvValues::new(process, Default::default()), ..Layers::default() };
        AuthSettings::load(&layers, &AuthSettings::test_registry())
            .unwrap_or_else(|error| panic!("the test settings do not load: {}", error.message))
    }
}

pub use crate::control::ControlGate;

/// A home directory of the tests (the ruling after Task 20): no test binds a socket in the real home. Each test that
/// starts a server or a CLI sets `HOME`, and `XDG_RUNTIME_DIR` (read on Linux), to such a directory
/// ([`TestHome::apply`]), and an in-process server takes its short directories ([`TestHome::short_dirs`]). It is in
/// `/tmp`, so that the socket of a long data path fits below it, and it is removed with the value.
#[derive(Debug)]
pub struct TestHome {
    dir: tempfile::TempDir,
}

impl TestHome {
    /// A new home directory, with the runtime directory in it (mode 0700).
    ///
    /// # Panics
    ///
    /// When the directory cannot be made.
    #[must_use]
    pub fn new() -> TestHome {
        let dir = ferrobase_testlog::private_tempdir_in_with_prefix(std::path::Path::new("/tmp"), "fbhome");
        let home = TestHome { dir };
        std::fs::create_dir(home.runtime_dir()).expect("the runtime directory of the test");
        std::fs::set_permissions(home.runtime_dir(), std::os::unix::fs::PermissionsExt::from_mode(0o700)).expect("chmod");
        home
    }

    /// The value of `HOME`.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// The value of `XDG_RUNTIME_DIR`.
    #[must_use]
    pub fn runtime_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("run")
    }

    /// The short directories of a server or a CLI with this home ([`crate::control::short_dirs_in`]).
    #[must_use]
    pub fn short_dirs(&self) -> Vec<std::path::PathBuf> {
        crate::control::short_dirs_in(Some(self.path()), Some(&self.runtime_dir()))
    }

    /// Sets `HOME` and `XDG_RUNTIME_DIR` of `command` to this home.
    pub fn apply<'c>(&self, command: &'c mut std::process::Command) -> &'c mut std::process::Command {
        command.env("HOME", self.path()).env("XDG_RUNTIME_DIR", self.runtime_dir())
    }
}

impl Default for TestHome {
    fn default() -> TestHome {
        TestHome::new()
    }
}

/// The home of the processes that the tests of this process start ([`TestHome`]): one for the process, so that a CLI
/// finds the socket of a server that another command of the same test started. It stays until the process ends.
#[must_use]
pub fn process_home() -> &'static TestHome {
    static HOME: std::sync::OnceLock<TestHome> = std::sync::OnceLock::new();
    HOME.get_or_init(TestHome::new)
}

/// The running server of a [`TestAuth`]: its task and the signal that stops it, and the same for its control socket.
struct Running {
    task: tokio::task::JoinHandle<()>,
    stop: tokio::sync::oneshot::Sender<()>,
    control: tokio::task::JoinHandle<()>,
    stop_control: tokio::sync::oneshot::Sender<()>,
}

/// A server of `/api/auth` for a test. Dropping it stops the server.
pub struct TestAuth {
    address: SocketAddr,
    clock: TestClock,
    patch: SettingsPatch,
    with_test_routes: bool,
    database: Arc<Database>,
    auth: Arc<Auth>,
    hub: Arc<Hub>,
    mailer: Arc<CaptureMailer>,
    mail_fails: Arc<AtomicBool>,
    mail_gate: Arc<Mutex<Option<MailGate>>>,
    dropped_mails: Arc<Mutex<Vec<DroppedMail>>>,
    user_changes: Arc<Mutex<Vec<UserChange>>>,
    cell: Arc<UserChanges>,
    users_made: AtomicUsize,
    server: Option<Running>,
    dir: Option<tempfile::TempDir>,
    /// The master key as the value of `FERROBASE_SECRET_KEY`, when a test gave one.
    env_key: Option<String>,
    /// The home of the control socket: its short directories are below it, never in the real home.
    home: TestHome,
}

/// A stopped [`TestAuth`] (plan Task 12): its directory, clock and settings. [`StoppedAuth::start`] starts it again,
/// and gives back the reason when the start fails, so that a test can prove that a start fails.
pub struct StoppedAuth {
    dir: tempfile::TempDir,
    clock: TestClock,
    /// Boxed: the error of [`StoppedAuth::start`] holds this value and stays small.
    patch: Box<SettingsPatch>,
    with_test_routes: bool,
    users_made: usize,
    env_key: Option<String>,
}

impl std::fmt::Debug for StoppedAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoppedAuth").field("dir", &self.dir.path()).finish_non_exhaustive()
    }
}

impl StoppedAuth {
    /// The data directory.
    #[must_use]
    pub fn data_dir(&self) -> &Path {
        self.dir.path()
    }

    /// The next start has the settings of `patch` in place of the old ones: an operator who edits the settings and
    /// starts the server again.
    #[must_use]
    pub fn with_settings(mut self, patch: SettingsPatch) -> StoppedAuth {
        self.patch = Box::new(patch);
        self
    }

    /// The next start reads the master key from `FERROBASE_SECRET_KEY` with this value.
    #[must_use]
    pub fn with_env_key(mut self, key: &str) -> StoppedAuth {
        self.env_key = Some(key.to_string());
        self
    }

    /// The database of the directory with the core `users`, the auth tables and the guard, as the direct path of the
    /// CLI opens it, and the clock of the server.
    ///
    /// # Panics
    ///
    /// When the database does not open.
    #[must_use]
    pub fn open_database(&self) -> (Arc<Database>, TestClock) {
        (Arc::new(open_database(self.dir.path(), &self.clock, Arc::default(), &self.patch)), self.clock.clone())
    }

    /// Starts the server again on the directory.
    ///
    /// # Errors
    ///
    /// The message of a start that fails (the key source, the key check, the signing keys), with this value back.
    ///
    /// # Panics
    ///
    /// When another part does not start: this is a test helper.
    pub async fn start(self) -> Result<TestAuth, (String, StoppedAuth)> {
        let StoppedAuth { dir, clock, patch, with_test_routes, users_made, env_key } = self;
        match TestAuth::start_in(dir, clock.clone(), (*patch).clone(), with_test_routes, env_key.clone(), None).await {
            Ok(started) => {
                started.users_made.store(users_made, Ordering::SeqCst);
                Ok(started)
            }
            Err((message, dir)) => Err((message, StoppedAuth { dir, clock, patch, with_test_routes, users_made, env_key })),
        }
    }
}

/// A user that [`TestAuth::make_user_with`] makes. `None` takes the default.
#[derive(Debug, Clone)]
pub struct NewTestUser {
    /// The role.
    pub role: String,
    /// The email; `None` makes `user<n>@example.test`.
    pub email: Option<String>,
    /// The username.
    pub username: Option<String>,
    /// The password; `None` for a user with no password.
    pub password: Option<String>,
    /// A stored PHC text in place of the hash of the password.
    pub phc: Option<String>,
    /// True for a disabled user.
    pub disabled: bool,
    /// True for a superuser.
    pub superuser: bool,
}

impl Default for NewTestUser {
    fn default() -> NewTestUser {
        NewTestUser {
            role: "member".to_string(),
            email: None,
            username: None,
            password: Some("a long test password of this user".to_string()),
            phc: None,
            disabled: false,
            superuser: false,
        }
    }
}

/// A user of a test: its id, its email (the normal form), its username and its password (empty for none).
#[derive(Debug, Clone)]
pub struct TestUser {
    /// The id.
    pub id: String,
    /// The email.
    pub email: String,
    /// The username.
    pub username: Option<String>,
    /// The password.
    pub password: String,
}

/// A row of `_auth_events`, as [`TestAuth::events`] reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct TestEvent {
    /// The row id.
    pub id: i64,
    /// The time, in milliseconds.
    pub at: i64,
    /// The event name.
    pub event: String,
    /// The user.
    pub user: Option<String>,
    /// The actor.
    pub actor: Option<String>,
    /// The session.
    pub session: Option<String>,
    /// The API token.
    pub api_token: Option<String>,
    /// The cut address.
    pub ip: String,
    /// The user agent.
    pub user_agent: String,
    /// The detail.
    pub detail: Value,
}

/// The `gen` claim of `access`, read from its middle part.
///
/// # Panics
///
/// When `access` is not a JWT.
#[must_use]
pub fn generation_of(access: &str) -> Option<i64> {
    let claims = access.split('.').nth(1).expect("the claims part");
    let claims: Value = serde_json::from_slice(&data_encoding::BASE64URL_NOPAD.decode(claims.as_bytes()).expect("b64")).expect("json");
    claims["gen"].as_i64()
}

/// A session of a test sign-in (R2 with no `Origin`).
#[derive(Debug, Clone)]
pub struct Signed {
    /// The access token.
    pub access_token: String,
    /// The refresh token.
    pub refresh_token: String,
    /// The session id.
    pub session: String,
    /// The whole answer.
    pub body: Value,
}

impl TestAuth {
    /// Starts the database (core `users`, the auth tables and the guard) in a temporary directory, the auth service
    /// (a master key file in the directory, the capture mailer, no sockets), the hub, and the router of
    /// [`api`](crate::http::api) on a free port of 127.0.0.1, with a [`TestClock`] at a fixed time. With the feature
    /// `test-routes`, the router also has the test routes (`POST /api/auth/_test/echo` and `/_test/whoami`).
    ///
    /// # Panics
    ///
    /// When a part does not start: this is a test helper.
    pub async fn start(patch: SettingsPatch) -> TestAuth {
        let dir = ferrobase_testlog::private_tempdir();
        TestAuth::start_in(dir, TestClock::at(1_700_000_000_000), patch, true, None, None)
            .await
            .unwrap_or_else(|(message, _)| panic!("the test server does not start: {message}"))
    }

    /// As [`TestAuth::start`], with `mailer` as the mailer of the service in place of the capture mailer. A later
    /// [`StoppedAuth::start`] has the capture mailer again. [`TestAuth::fail_mails`] and [`TestAuth::hold_mails`] have no
    /// effect on it.
    ///
    /// # Panics
    ///
    /// As [`TestAuth::start`].
    pub async fn start_with_mailer(patch: SettingsPatch, mailer: Arc<dyn Mailer>) -> TestAuth {
        let dir = ferrobase_testlog::private_tempdir();
        TestAuth::start_in(dir, TestClock::at(1_700_000_000_000), patch, true, None, Some(mailer))
            .await
            .unwrap_or_else(|(message, _)| panic!("the test server does not start: {message}"))
    }

    /// As [`TestAuth::start`], with the router of [`api`](crate::http::api) alone, as the binary serves it: never the test route.
    ///
    /// # Panics
    ///
    /// As [`TestAuth::start`].
    pub async fn start_without_test_routes(patch: SettingsPatch) -> TestAuth {
        let dir = ferrobase_testlog::private_tempdir();
        TestAuth::start_in(dir, TestClock::at(1_700_000_000_000), patch, false, None, None)
            .await
            .unwrap_or_else(|(message, _)| panic!("the test server does not start: {message}"))
    }

    async fn start_in(
        dir: tempfile::TempDir,
        clock: TestClock,
        patch: SettingsPatch,
        with_test_routes: bool,
        env_key: Option<String>,
        mailer_override: Option<Arc<dyn Mailer>>,
    ) -> Result<TestAuth, (String, tempfile::TempDir)> {
        let settings = patch.settings();
        let user_changes: Arc<Mutex<Vec<UserChange>>> = Arc::default();
        // As `serve`: each `users` change reaches the auth service through the cell (plan Task 15).
        let cell = UserChanges::new();
        let origin = AllowedOrigin::parse(&settings.public_origin()).expect("the public origin");
        let hub = Hub::with_config(HubConfig { allowed_origins: vec![origin], ..HubConfig::default() });
        // The commits reach the subscribed sockets, as in `serve`.
        let database =
            Arc::new(open_database_with(dir.path(), &clock, user_changes.clone(), Some((cell.callback(), hub.on_commit())), &patch));
        let timer: Arc<dyn ferrobase_sync::time::Timer> = Arc::new(clock.clone());
        let process = env_key.iter().map(|key| (crate::secrets::SECRET_KEY_ENV.to_string(), key.clone())).collect();
        let env = EnvValues::new(process, Default::default());
        // As `serve`: the key source, then the crash window of a master key rotation (spec 10), then `Auth::open`.
        let master = MasterKey::load(dir.path(), &env, &patch.package_wrapped)
            .and_then(|(master, source)| master.settle(dir.path(), &database, &source));
        let master = match master {
            Ok(master) => master,
            Err(error) => {
                drop(database);
                return Err((error.message, dir));
            }
        };
        let mailer = Arc::new(CaptureMailer::new(dir.path()).expect("the capture mailer"));
        let mail_fails = Arc::new(AtomicBool::new(false));
        let mail_gate: Arc<Mutex<Option<MailGate>>> = Arc::default();
        let dropped_mails: Arc<Mutex<Vec<DroppedMail>>> = Arc::default();
        let templates = match ferrobase_mail::templates::Templates::load(patch.mail_dir.as_deref(), crate::mail::AUTH_TEMPLATES) {
            Ok(templates) => Arc::new(templates),
            Err(error) => {
                drop(database);
                return Err((error.to_string(), dir));
            }
        };
        let opened = Auth::open(AuthParts {
            db: database.clone(),
            data: dir.path().to_path_buf(),
            settings,
            master,
            timer,
            mailer: mailer_override.unwrap_or_else(|| {
                Arc::new(SwitchMailer {
                    capture: mailer.clone(),
                    failing: mail_fails.clone(),
                    gate: mail_gate.clone(),
                    dropped: dropped_mails.clone(),
                })
            }),
            templates,
            sockets: hub.sockets(),
            secret_keys: ferrobase_config::test_keys()
                .into_iter()
                .filter(|spec| spec.place == ferrobase_config::Place::Secret)
                .map(|spec| spec.key.to_string())
                .chain(patch.secret_keys.iter().map(|(key, _)| key.clone()))
                .chain(patch.repeat_secret_keys.iter().map(|(key, _)| key.clone()))
                .collect(),
            restart_keys: patch.secret_keys.iter().filter(|(_, restart)| *restart).map(|(key, _)| key.clone()).collect(),
            repeat_keys: patch.repeat_secret_keys.iter().cloned().collect::<std::collections::BTreeMap<_, _>>(),
            env: EnvValues::new(patch.env.iter().cloned().collect(), Default::default()),
            package_wrapped: patch.package_wrapped.clone(),
            throttles: crate::throttle::Throttles::Counted,
        });
        let auth = match opened {
            Ok(auth) => auth,
            Err(error) => {
                drop(database);
                return Err((error.message, dir));
            }
        };
        cell.attach(&auth).expect("the user changes reach the auth service");
        // As the start of `serve` sets the packages of its app: the packages of the tests are installed. At a restart the
        // sweep ends each live package session of another package, as the start of `serve` does.
        let packages = TEST_SESSION_PACKAGES.iter().map(ToString::to_string).collect();
        auth.set_installed_packages(&packages).expect("the packages of package sessions");
        // No package step: a user delete runs the core reassign only (plan offboard, F7). A test sets its own source.
        auth.set_offboard(Arc::new(NoOffboardSteps));
        // The sync endpoint `/ws` beside the routes, as `serve` has it (plan Task 13): the hub has the database and the
        // authenticator of the auth service.
        hub.attach(database.clone(), TEST_SCHEMA_VERSION.to_string());
        hub.attach_authenticator(Arc::new(crate::authenticator::AuthAuthenticator::new(auth.clone())), Arc::new(clock.clone()));
        let state = HttpState::new(auth.clone(), hub.clone());
        let extra = if with_test_routes { test_routes() } else { axum::Router::new() };
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.expect("a port");
        let address = listener.local_addr().expect("the address");
        let service =
            api_with(state, extra).merge(ferrobase_sync::server::router(hub.clone())).into_make_service_with_connect_info::<SocketAddr>();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let task = ferrobase_spawn::spawn(async move {
            let _ = axum::serve(listener, service)
                .with_graceful_shutdown(async move {
                    let _ = stopped.await;
                })
                .await;
        });
        let (stop_control, control_stopped) = tokio::sync::oneshot::channel::<()>();
        // The socket exists when `start` returns: `serve` binds before its first await.
        let (bound, is_bound) = tokio::sync::oneshot::channel::<()>();
        let home = TestHome::new();
        let control = ferrobase_spawn::spawn({
            let (auth, data, dirs) = (auth.clone(), dir.path().to_path_buf(), home.short_dirs());
            async move {
                let served = crate::control::serve_with(auth, &data, &dirs, async move {
                    let _ = bound.send(());
                    let _ = control_stopped.await;
                });
                if let Err(error) = served.await {
                    panic!("the control socket of the test server: {error}");
                }
            }
        });
        let _ = is_bound.await;
        Ok(TestAuth {
            address,
            clock,
            patch,
            with_test_routes,
            database,
            auth,
            hub,
            mailer,
            mail_fails,
            mail_gate,
            dropped_mails,
            user_changes,
            cell,
            users_made: AtomicUsize::new(0),
            server: Some(Running { task, stop, control, stop_control }),
            dir: Some(dir),
            env_key,
            home,
        })
    }

    /// Stops the server, closes the database, and starts again on the same directory with the same clock and
    /// settings: the throttle and the in-memory state start again; the database, the key file and the capture file
    /// stay.
    ///
    /// # Panics
    ///
    /// As [`TestAuth::start`].
    pub async fn restart(self) -> TestAuth {
        self.stop().await.start().await.unwrap_or_else(|(message, _)| panic!("the test server does not start again: {message}"))
    }

    /// Stops the server and closes the database; the directory stays for [`StoppedAuth::start`].
    ///
    /// # Panics
    ///
    /// When the directory is gone: this is a test helper.
    pub async fn stop(mut self) -> StoppedAuth {
        if let Some(Running { task, stop, control, stop_control }) = self.server.take() {
            let _ = stop.send(());
            let _ = task.await;
            let _ = stop_control.send(());
            let _ = control.await;
        }
        let dir = self.dir.take().expect("the directory");
        let (clock, patch, with_test_routes, env_key) =
            (self.clock.clone(), Box::new(self.patch.clone()), self.with_test_routes, self.env_key.clone());
        let users_made = self.users_made.load(Ordering::SeqCst);
        // The database closes when its last holder goes: this value and the auth service.
        drop(self);
        StoppedAuth { dir, clock, patch, with_test_routes, users_made, env_key }
    }

    /// The auth service.
    #[must_use]
    pub fn auth(&self) -> &Arc<Auth> {
        &self.auth
    }

    /// The provider requests of this server reach `provider` too (its plain HTTP origin), on the server's clock; the
    /// provider signs its ID tokens with the times of the server's clock.
    pub fn use_test_provider(&self, provider: &crate::test_provider::TestProvider) {
        self.auth.set_provider_http(provider.http(Arc::new(self.clock.clone())));
        provider.use_clock(Arc::new(self.clock.clone()));
    }

    /// The `oidc` provider row `id` of `provider` (through the control socket), with the client id `client-<id>`.
    ///
    /// # Panics
    ///
    /// When the row is not stored.
    pub async fn oidc_provider(&self, provider: &crate::test_provider::TestProvider, id: &str) {
        let args = json!({"id": id, "kind": "oidc", "name": id, "issuer": provider.issuer(), "clientId": format!("client-{id}"), "clientSecret": "a test client secret"});
        let answer = self.control(&json!({"v": 1, "op": "provider.set", "args": args})).await;
        assert_eq!(answer["ok"], true, "the provider row: {answer}");
    }

    /// The `github` provider row `id` (through the control socket), with the client id `client-<id>`. The requests go
    /// to the GitHub-like endpoints of the test provider of [`TestAuth::use_test_provider`].
    ///
    /// # Panics
    ///
    /// When the row is not stored.
    pub async fn github_provider(&self, id: &str) {
        let args =
            json!({"id": id, "kind": "github", "name": id, "clientId": format!("client-{id}"), "clientSecret": "a test client secret"});
        let answer = self.control(&json!({"v": 1, "op": "provider.set", "args": args})).await;
        assert_eq!(answer["ok"], true, "the provider row: {answer}");
    }

    /// A whole provider flow in a new [`Browser`](crate::test_provider::Browser) with a new PKCE pair: R34 (the body
    /// `{provider, purpose, clientChallenge}` and the fields of `start`, with `bearer`), R35, the provider, R36, and R37
    /// (the body `{code, clientVerifier}` and the fields of `exchange`, with `bearer`). The answer of R37.
    ///
    /// # Panics
    ///
    /// When a step before R37 fails.
    pub async fn oauth_run(&self, provider: &str, purpose: &str, bearer: Option<&str>, start: Value, exchange: Value) -> Reply {
        let (verifier, challenge) = crate::test_provider::pkce();
        let mut body = json!({"provider": provider, "purpose": purpose, "clientChallenge": challenge});
        merge(&mut body, start);
        let with_bearer = |client: HttpClient| match bearer {
            Some(bearer) => client.with_bearer(bearer),
            None => client,
        };
        let started = with_bearer(self.http()).post("/api/auth/oauth/start", &body).await;
        assert_eq!(started.status, 200, "R34: {started:?}");
        let go = started.json()["url"].as_str().expect("the URL of R35").to_string();
        let mut browser = crate::test_provider::Browser::new();
        let back = browser.follow(self, &go).await;
        let code = back.get("code").unwrap_or_else(|| panic!("R36 gives a code: {back:?}"));
        let mut body = json!({"code": code, "clientVerifier": verifier});
        merge(&mut body, exchange);
        with_bearer(self.http()).post("/api/auth/oauth/exchange", &body).await
    }

    /// Ends when the auth service has handled each `users` change that the writer gave so far (review 15, item 3): a
    /// test then sees the effect of a write that it made, with no wait on a time.
    pub async fn user_changes_settled(&self) {
        self.cell.settled().await;
    }

    /// The hub of `/ws`.
    #[must_use]
    pub fn hub(&self) -> &Arc<Hub> {
        &self.hub
    }

    /// The mails that the capture mailer kept (the last 100), after each mail task that started so far has ended.
    pub async fn mails(&self) -> Vec<Mail> {
        self.auth.mails_settled().await;
        self.mailer.last()
    }

    /// Ends when each event of a mail that was dropped over the cap of the queue is written (review 23, item 2): a test
    /// that holds the workers cannot wait with [`TestAuth::mails`].
    pub async fn mail_events_settled(&self) {
        self.auth.mail_events_settled().await;
    }

    /// With `true`, the mailer refuses each mail after this call (spec 15.1: a failed mail is one warning).
    pub fn fail_mails(&self, on: bool) {
        self.mail_fails.store(on, Ordering::SeqCst);
    }

    /// Holds each mail after this call in the mailer (a mailer that hangs), until the test releases it.
    #[must_use]
    pub fn hold_mails(&self) -> MailHold {
        let (reached_tx, reached) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        *self.mail_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((reached_tx, Arc::new(Mutex::new(release_rx))));
        MailHold { reached, release }
    }

    /// The setup token of this start (spec 16.2), from the line that the binary writes to stderr: once; `None` when a
    /// superuser exists or the line was taken.
    ///
    /// # Panics
    ///
    /// When the database cannot be read.
    #[must_use]
    pub fn setup_token(&self) -> Option<String> {
        let line = self.auth.setup_token_line().expect("the setup line")?;
        let shown = line.strip_prefix(crate::setup::SETUP_LINE_PREFIX).expect("the prefix of the setup line");
        Some(shown.rsplit("token=").next().unwrap_or(shown).to_string())
    }

    /// A user with the role `role` and a password.
    ///
    /// # Panics
    ///
    /// When the user cannot be written.
    pub async fn make_user(&self, role: &str) -> TestUser {
        self.make_user_with(NewTestUser { role: role.to_string(), ..NewTestUser::default() }).await
    }

    /// A superuser with a password.
    ///
    /// # Panics
    ///
    /// As [`TestAuth::make_user`].
    pub async fn make_superuser(&self) -> TestUser {
        self.make_user_with(NewTestUser { superuser: true, ..NewTestUser::default() }).await
    }

    /// A user of `new`, written by a system write (the ops come in Task 11): the `users` row and its credentials.
    ///
    /// # Panics
    ///
    /// As [`TestAuth::make_user`].
    pub async fn make_user_with(&self, new: NewTestUser) -> TestUser {
        let n = self.users_made.fetch_add(1, Ordering::SeqCst);
        // A test id name has at most 12 bytes: past 99 users the name is shorter (the ids still sort by `n`).
        let id = if n < 100 { test_id(&format!("test user {n}")) } else { test_id(&format!("test usr{n}")) };
        let email = names::email(&new.email.clone().unwrap_or_else(|| format!("user{n}@example.test"))).expect("a valid email");
        let username = new.username.as_deref().map(|name| names::username(name).expect("a valid username"));
        let phc = match (&new.phc, &new.password) {
            (Some(phc), _) => Some(phc.clone()),
            (None, Some(password)) => Some(self.auth.hasher().hash(password).await.expect("a hash")),
            (None, None) => None,
        };
        let row: Row = [
            ("id".to_string(), DataValue::Text(id.clone())),
            ("role".to_string(), DataValue::Text(new.role.clone())),
            ("email".to_string(), DataValue::Text(email.clone())),
            ("username".to_string(), username.clone().map_or(DataValue::Null, DataValue::Text)),
            ("disabled".to_string(), DataValue::Bool(new.disabled)),
            ("superuser".to_string(), DataValue::Bool(new.superuser)),
        ]
        .into_iter()
        .collect();
        let users = CollectionName::parse("users").expect("users");
        let database = self.database.clone();
        let (credential_id, credential_email, credential_username) = (id.clone(), email.clone(), username.clone());
        ferrobase_spawn::spawn_blocking(move || {
            database.system_write(vec![Op::Insert { collection: users, row }], move |tx| {
                tx.execute(
                    "INSERT INTO _credentials (user, email, username, password, password_at) VALUES (?1, ?2, ?3, ?4, 0)",
                    rusqlite::params![credential_id, credential_email, credential_username, phc],
                )?;
                Ok(())
            })
        })
        .await
        .expect("the write ends")
        .expect("the user is written");
        TestUser { id, email, username, password: new.password.unwrap_or_default() }
    }

    /// A sign-in of `user` with its email and password, as a native app (no `Origin`).
    ///
    /// # Panics
    ///
    /// When the sign-in does not answer a session.
    pub async fn sign_in(&self, user: &TestUser) -> Signed {
        let reply = self.http().post("/api/auth/sign-in", &json!({"name": user.email, "password": user.password})).await;
        assert_eq!(reply.status, 200, "the sign-in of the test user: {reply:?}");
        let body = reply.json();
        let text = |field: &str| body.pointer(field).and_then(Value::as_str).unwrap_or_else(|| panic!("no {field}: {body}")).to_string();
        Signed { access_token: text("/accessToken"), refresh_token: text("/refreshToken"), session: text("/session/id"), body }
    }

    /// A new API token of `user` with `scopes` (30 days), made through R30 with a new session of the user.
    ///
    /// # Panics
    ///
    /// When the sign-in or R30 does not answer a token.
    pub async fn api_token(&self, user: &TestUser, scopes: &[&str]) -> String {
        let signed = self.sign_in(user).await;
        let body = json!({"name": "a script", "scopes": scopes, "expiresInDays": 30});
        let reply = self.http().with_bearer(&signed.access_token).post("/api/auth/tokens", &body).await;
        assert_eq!(reply.status, 200, "the API token of the test user: {reply:?}");
        reply.json()["token"].as_str().unwrap_or_else(|| panic!("no token: {reply:?}")).to_string()
    }

    /// The id of a new live session of `user`, written straight into `_sessions` with no sign-in and no token, for a
    /// test that needs a session that a row is bound to.
    ///
    /// # Panics
    ///
    /// When the session cannot be written.
    pub fn live_session(&self, user: &str) -> String {
        let now = self.clock.now_ms();
        let session = data_encoding::BASE64URL_NOPAD.encode(&crate::random::bytes::<16>().expect("random bytes"));
        let (id, user) = (session.clone(), user.to_string());
        self.database
            .system_write(Vec::new(), move |tx| {
                let seq = crate::sessions::next_session_seq(tx)?;
                tx.execute(
                    "INSERT INTO _sessions (id, user, kind, method, created_at, last_used_at, proved_at, expires_at, \
                     user_agent, ip, tokens_until, seq) \
                     VALUES (?1, ?2, 'user', 'password', ?3, ?3, ?3, ?4, '', '', ?3, ?5)",
                    rusqlite::params![id, user, now, now.saturating_add(24 * 60 * 60 * 1000), seq],
                )?;
                Ok(())
            })
            .expect("the session is written");
        session
    }

    /// [`Auth::push_device_register`] with a new [`TestAuth::live_session`] of `user`.
    ///
    /// # Errors
    ///
    /// As the register.
    pub fn register_device(
        &self,
        user: &str,
        device: crate::push_devices::NewPushDevice,
        apns_topic: Option<&str>,
    ) -> crate::AuthResult<crate::push_devices::PushDeviceView> {
        self.auth.push_device_register(user, &self.live_session(user), device, apns_topic)
    }

    /// An impersonation session of `actor` on `target` (spec 21), written straight into `_sessions`, with its access
    /// token and no refresh token. Task 31 makes the route that starts one.
    ///
    /// # Panics
    ///
    /// When the session cannot be written.
    pub async fn impersonation_session(&self, target: &TestUser, actor: &TestUser) -> Signed {
        let now = self.clock.now_ms();
        let session = data_encoding::BASE64URL_NOPAD.encode(&crate::random::bytes::<16>().expect("random bytes"));
        let (access_token, expires_at) =
            self.auth.access_token_of(&target.id, &session, ferrobase_sync::auth::SessionKind::Impersonation, 0, now);
        let (id, user, by) = (session.clone(), target.id.clone(), actor.id.clone());
        let database = self.database.clone();
        ferrobase_spawn::spawn_blocking(move || {
            database.system_write(Vec::new(), move |tx| {
                let seq = crate::sessions::next_session_seq(tx)?;
                tx.execute(
                    "INSERT INTO _sessions (id, user, kind, actor, method, created_at, last_used_at, proved_at, expires_at, \
                     user_agent, ip, tokens_until, seq) \
                     VALUES (?1, ?2, 'impersonation', ?3, 'impersonation', ?4, ?4, ?4, ?5, '', '', ?5, ?6)",
                    rusqlite::params![id, user, by, now, expires_at, seq],
                )?;
                Ok(())
            })
        })
        .await
        .expect("the write ends")
        .expect("the session is written");
        Signed { access_token, refresh_token: String::new(), session, body: Value::Null }
    }

    /// A package session of `user` for `package` with `reason` and `proof` (the package-sessions design), started
    /// through the grant `PackageStart` with no other check: no installed package, no role bound and no proof slot.
    /// The request is a native app on 127.0.0.1 with no user agent.
    ///
    /// # Panics
    ///
    /// When the session does not start.
    pub async fn package_session(
        &self,
        user: &TestUser,
        package: &str,
        reason: &str,
        proof: crate::package_sessions::Proof,
    ) -> crate::service::SessionAnswer {
        let auth = self.auth.clone();
        let (user, package, reason) = (ferrobase_data::UserId::from(user.id.clone()), package.to_string(), reason.to_string());
        ferrobase_spawn::spawn_blocking(move || {
            let request = crate::service::Request { ip: std::net::IpAddr::from([127, 0, 0, 1]), user_agent: "", browser: false };
            let new = crate::sessions::NewSession {
                user: &user,
                kind: ferrobase_sync::auth::SessionKind::Package,
                method: proof.as_str(),
                mfa: false,
                request: &request,
                actor: None,
                package: Some(crate::sessions::PackageStart { package: &package, reason: &reason, ttl_ms: None }),
            };
            auth.start_session(crate::sessions::Grant::PackageStart(proof), new)
        })
        .await
        .expect("the start ends")
        .unwrap_or_else(|error| panic!("the package session: {error:?}"))
    }

    /// The patch of R43 (`patch`, its JSON body) of the user `id` by `actor`, with no HTTP: how many sessions it ended.
    ///
    /// # Errors
    ///
    /// As R43.
    ///
    /// # Panics
    ///
    /// When `patch` is not a body of R43.
    pub async fn patch_user(&self, actor: &crate::service::Actor, id: &str, patch: &Value) -> crate::AuthResult<usize> {
        let patch: crate::ops::UserPatch = serde_json::from_value(patch.clone()).expect("a body of R43");
        let (auth, actor, id) = (self.auth.clone(), actor.clone(), id.to_string());
        ferrobase_spawn::spawn_blocking(move || auth.update_user(&actor, None, &id, &patch, &crate::events::Source::default()))
            .await
            .expect("the patch ends")
            .map(|(_, ended)| ended)
    }

    /// The stored password text of `user`, if any.
    ///
    /// # Panics
    ///
    /// When the database cannot be read.
    #[must_use]
    pub fn stored_password(&self, user: &str) -> Option<String> {
        let user = user.to_string();
        self.database
            .auth_read(move |conn| {
                conn.query_row("SELECT password FROM _credentials WHERE user = ?1", [user], |row| row.get::<_, Option<String>>(0))
                    .optional()
            })
            .expect("the credentials")
            .flatten()
    }

    /// The port of the server: the routes and the sync endpoint `/ws`.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.address.port()
    }

    /// A sync test client (plan Task 13): it opens `/ws`, sends `hello` with `token`, and gives the client and the first
    /// answer (`ready`, or a refusal).
    pub async fn socket(&self, token: &str) -> (Client, Value) {
        Client::hello_with_token(self.port(), token).await
    }

    /// A client of this server with no header of its own.
    #[must_use]
    pub fn http(&self) -> HttpClient {
        HttpClient { address: self.address, headers: Vec::new() }
    }

    /// The clock of the server.
    #[must_use]
    pub fn clock(&self) -> &TestClock {
        &self.clock
    }

    /// The database of the server.
    #[must_use]
    pub fn database(&self) -> &Arc<Database> {
        &self.database
    }

    /// Each note of a mail that auth did not send ([`Mailer::dropped`]), in order; none with a mailer of the test's own.
    #[must_use]
    pub fn dropped_mails(&self) -> Vec<DroppedMail> {
        self.dropped_mails.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// A complete TOTP enrolment of `user` with a new secret, sealed on the writer with the current master key (plan
    /// Correction 22). Returns the secret.
    ///
    /// # Panics
    ///
    /// When the secret cannot be made or the write fails.
    pub async fn enrol_totp(&self, user: &str) -> zeroize::Zeroizing<[u8; 20]> {
        let secret = crate::totp::new_secret().expect("a new secret");
        let (auth, user, kept, now) =
            (self.auth.clone(), ferrobase_data::UserId::from(user.to_string()), secret.clone(), self.clock.now_ms());
        ferrobase_spawn::spawn_blocking(move || {
            let database = auth.database().clone();
            database.system_write(Vec::new(), move |tx| {
                let master = auth.master();
                crate::totp::store(tx, master.wrap_key(crate::secrets::WrapLabel::Totp), &user, kept.as_slice(), Some(now))
                    .map_err(|error| ferrobase_data::WriteError::Storage(error.message))
            })
        })
        .await
        .expect("the write ends")
        .expect("the enrolment is written");
        secret
    }

    /// [`crate::totp::verify_and_mark`] of `code` for `user` at `now`, in one write transaction on the writer.
    ///
    /// # Panics
    ///
    /// When the write fails.
    pub async fn totp_verify(&self, user: &str, code: &str, now: i64) -> bool {
        let (auth, user, code) = (self.auth.clone(), ferrobase_data::UserId::from(user.to_string()), code.to_string());
        ferrobase_spawn::spawn_blocking(move || {
            let database = auth.database().clone();
            database.system_write(Vec::new(), move |tx| {
                let master = auth.master();
                crate::totp::verify_and_mark(tx, master.wrap_key(crate::secrets::WrapLabel::Totp), &user, &code, now)
                    .map_err(|error| ferrobase_data::WriteError::Storage(error.message))
            })
        })
        .await
        .expect("the write ends")
        .expect("the check runs")
        .1
    }

    /// Each row of `_auth_events`, the oldest first.
    ///
    /// # Panics
    ///
    /// When the database cannot be read.
    #[must_use]
    pub fn events(&self) -> Vec<TestEvent> {
        self.database
            .auth_read(|conn| {
                conn.prepare("SELECT id, at, event, user, actor, session, api_token, ip, user_agent, detail FROM _auth_events ORDER BY id")?
                    .query_map([], |row| {
                        let detail: String = row.get(9)?;
                        Ok(TestEvent {
                            id: row.get(0)?,
                            at: row.get(1)?,
                            event: row.get(2)?,
                            user: row.get(3)?,
                            actor: row.get(4)?,
                            session: row.get(5)?,
                            api_token: row.get(6)?,
                            ip: row.get(7)?,
                            user_agent: row.get(8)?,
                            detail: serde_json::from_str(&detail).unwrap_or(Value::Null),
                        })
                    })?
                    .collect()
            })
            .expect("the events")
    }

    /// The `users` changes that the writer gave so far (ruling R-f).
    #[must_use]
    pub fn user_changes(&self) -> Vec<UserChange> {
        self.user_changes.lock().map_or_default(|changes| changes.clone())
    }

    /// The address of the server.
    #[must_use]
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// The data directory of the server: the database, the key file and the control socket are there.
    ///
    /// # Panics
    ///
    /// Never while the value lives: the directory goes only in [`TestAuth::restart`].
    #[must_use]
    pub fn data_dir(&self) -> &Path {
        self.dir.as_ref().map(tempfile::TempDir::path).expect("the directory")
    }

    /// The home of the control socket of this server ([`TestHome`]).
    #[must_use]
    pub fn home(&self) -> &TestHome {
        &self.home
    }

    /// One request of `request` (one JSON line) on the control socket, and the answer.
    ///
    /// # Panics
    ///
    /// When the socket fails or the answer is not JSON.
    pub async fn control(&self, request: &Value) -> Value {
        let mut line = request.to_string().into_bytes();
        line.push(b'\n');
        self.control_bytes(&line).await
    }

    /// `bytes` as they are on the control socket, then the end of the writes, and the answer.
    ///
    /// # Panics
    ///
    /// As [`TestAuth::control`].
    pub async fn control_bytes(&self, bytes: &[u8]) -> Value {
        let path =
            crate::control::socket_path_with(self.data_dir(), &self.home.short_dirs()).expect("the socket path").expect("a control socket");
        let mut stream = tokio::net::UnixStream::connect(&path).await.expect("a connection to the control socket");
        // The server may answer before it read each byte (a line that is too long); the answer is read all the same.
        let _ = stream.write_all(bytes).await;
        let _ = stream.shutdown().await;
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer).await;
        serde_json::from_slice(&answer).unwrap_or_else(|_| panic!("no JSON answer: {}", String::from_utf8_lossy(&answer)))
    }

    /// Sets or clears a gate inside `control::dispatch`.
    pub fn set_control_gate(&self, gate: Option<ControlGate>) {
        self.auth.set_control_gate(gate);
    }

    /// Sets or clears the gate that each password hash of this server calls before it starts.
    pub fn set_hash_gate(&self, gate: Option<crate::password::Gate>) {
        self.auth.set_hash_gate(gate);
    }

    /// Holds each password hash of this server that starts after this call, until [`HashHold::open`] or its drop.
    #[must_use]
    pub fn hold_hashes(&self) -> HashHold {
        let (reached_tx, reached) = tokio::sync::mpsc::unbounded_channel();
        let open: Arc<(Mutex<bool>, std::sync::Condvar)> = Arc::default();
        let held = open.clone();
        self.set_hash_gate(Some(Arc::new(move || {
            let _ = reached_tx.send(());
            let (open, opened) = &*held;
            let mut is_open = open.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            while !*is_open {
                is_open = opened.wait(is_open).unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        })));
        HashHold { reached, open }
    }
}

impl Drop for TestAuth {
    fn drop(&mut self) {
        if let Some(running) = &self.server {
            running.task.abort();
            running.control.abort();
        }
    }
}

/// The offboard source of the test server: no step, so a user delete runs the core reassign only.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoOffboardSteps;

impl ferrobase_data::OffboardSource for NoOffboardSteps {
    fn plan(&self) -> Result<ferrobase_data::OffboardPlan, ferrobase_data::Busy> {
        Ok(ferrobase_data::OffboardPlan::default())
    }
}

fn open_database(dir: &Path, clock: &TestClock, user_changes: Arc<Mutex<Vec<UserChange>>>, patch: &SettingsPatch) -> Database {
    open_database_with(dir, clock, user_changes, None, patch)
}

/// The callback of a [`UserChanges`] cell and the hub's `on_commit`, for a server's database.
type ServerCallbacks = (Box<dyn Fn(Vec<UserChange>) + Send>, Box<dyn Fn(Arc<ferrobase_data::Commit>) + Send>);

/// As `open_database`; with `server`, the changes also go to the cell and the commits to the hub.
/// The compiled schema of the package `demo` of the test server: one collection, `notes`.
pub const APP_SCHEMA: &str = r#"{"formatVersion":7,"collections":{"notes":{"fields":{"title":{"type":"text","required":true}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

fn open_database_with(
    dir: &Path,
    clock: &TestClock,
    user_changes: Arc<Mutex<Vec<UserChange>>>,
    server: Option<ServerCallbacks>,
    patch: &SettingsPatch,
) -> Database {
    // The server puts the roles of `auth.managerRoles` in place of the marker at start; so does this test server, from the
    // patch (a later flag wins). With no flag the list is empty and no role is a manager.
    let managers = patch.flags.iter().rev().find(|(key, _)| key == "auth.managerRoles").map_or("", |(_, value)| value.as_str());
    let roles: Vec<String> = managers.split(',').map(str::trim).filter(|role| !role.is_empty()).map(|role| format!("\"{role}\"")).collect();
    let core = CORE_SCHEMA.replace("\"$managerRoles\"", &roles.join(","));
    let mut schema = Schema::from_compiled(&PackageName::builtin(), &core).expect("the core schema");
    // One app collection that each signed-in user writes, for the tests of the writes of a socket (the commit marks of
    // impersonation, spec 21): `demo/notes` with a text `title` and rules that allow each user. A patch can give the
    // schema of the package `demo` (or of the package that it names) instead.
    let app_schema = patch.app_schema.as_deref().unwrap_or(APP_SCHEMA);
    let package = PackageName::parse(patch.app_package.as_deref().unwrap_or("demo")).expect("a package name");
    let app = Schema::from_compiled(&package, app_schema).expect("the app schema");
    schema.merge(app).expect("the schemas merge");
    let audit = patch.audit.iter().map(|(collection, fields)| {
        let entry = ferrobase_data::AuditEntry {
            fields: fields.clone(),
            redact: Vec::new(),
            parent: None,
            readers: ferrobase_data::AuditReaders::Rule,
        };
        (CollectionName::parse(collection).expect("an audit collection address"), entry)
    });
    let mut audit = ferrobase_data::AuditSet::new(audit);
    for registration in &patch.audit_registrations {
        audit.add(&schema, registration, false).unwrap_or_else(|error| panic!("the audit registration of the patch: {}", error.reason));
    }
    // As the loader of the app: the roles that `is_manager` accepts.
    schema.set_audit(audit.with_managers(crate::manage::manager_roles(&patch.settings())));
    schema.validate().expect("a valid core schema");
    let (forward, on_commit) = match server {
        Some((forward, on_commit)) => (Some(forward), on_commit),
        None => (None, Box::new(|_: Arc<ferrobase_data::Commit>| {}) as Box<dyn Fn(Arc<ferrobase_data::Commit>) + Send>),
    };
    let options = Options {
        on_commit,
        on_user_changes: Box::new(move |found| {
            if let Ok(mut changes) = user_changes.lock() {
                changes.extend(found.iter().cloned());
            }
            if let Some(forward) = &forward {
                forward(found);
            }
        }),
        clock: Arc::new(clock.clone()),
        durability: ferrobase_data::Durability::Off,
        max_change_bytes: patch.max_change_bytes.unwrap_or(ferrobase_data::DEFAULT_MAX_CHANGE_BYTES),
        ..Options::default()
    };
    let database = Database::open(&dir.join("db"), schema.clone(), options).expect("the database opens");
    let mut statements = Vec::new();
    for name in schema.collections.keys() {
        statements.extend(ferrobase_migrate::create_statements(&schema, &name.table()).expect("the DDL of a collection"));
    }
    // Before the guard: the test stands for the migrations of `serve`.
    database
        .with_writer(move |conn| -> rusqlite::Result<()> {
            // A restart finds the table.
            let made: bool = conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'users')", [], |row| row.get(0))?;
            if made {
                return Ok(());
            }
            statements.iter().try_for_each(|statement| conn.execute_batch(statement))
        })
        .expect("the writer")
        .expect("the users table");
    crate::schema::install(&database).expect("the auth tables");
    database
}

/// Puts each field of the object `more` into the object `body`.
fn merge(body: &mut Value, more: Value) {
    if let (Some(body), Value::Object(more)) = (body.as_object_mut(), more) {
        body.extend(more);
    }
}

/// A raw HTTP/1.1 client of a [`TestAuth`]: one connection for each request.
#[derive(Debug, Clone)]
pub struct HttpClient {
    address: SocketAddr,
    headers: Vec<(String, Vec<u8>)>,
}

impl HttpClient {
    /// The client with one more header, of any bytes.
    #[must_use]
    pub fn with_header(mut self, name: &str, value: impl AsRef<[u8]>) -> HttpClient {
        self.headers.push((name.to_string(), value.as_ref().to_vec()));
        self
    }

    /// The client with `Authorization: Bearer <token>`.
    #[must_use]
    pub fn with_bearer(self, token: &str) -> HttpClient {
        self.with_header("Authorization", format!("Bearer {token}"))
    }

    /// The client with an `Origin`.
    #[must_use]
    pub fn with_origin(self, origin: &str) -> HttpClient {
        self.with_header("Origin", origin)
    }

    /// The client with a `Cookie`.
    #[must_use]
    pub fn with_cookie(self, cookie: &str) -> HttpClient {
        self.with_header("Cookie", cookie)
    }

    /// `POST` of `body` as JSON.
    pub async fn post(&self, path: &str, body: &Value) -> Reply {
        let bytes = serde_json::to_vec(body).unwrap_or_default();
        self.send("POST", path, Some("application/json"), bytes).await
    }

    /// `GET`.
    pub async fn get(&self, path: &str) -> Reply {
        self.send("GET", path, None, Vec::new()).await
    }

    /// A request with `Content-Length`.
    pub async fn send(&self, method: &str, path: &str, content_type: Option<&str>, body: Vec<u8>) -> Reply {
        let mut head = self.head(method, path, content_type);
        head.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
        head.extend_from_slice(&body);
        self.exchange(head).await
    }

    /// A request with `Transfer-Encoding: chunked` and no length, in chunks of 4 KiB.
    pub async fn send_chunked(&self, method: &str, path: &str, content_type: Option<&str>, body: Vec<u8>) -> Reply {
        let mut head = self.head(method, path, content_type);
        head.extend_from_slice(b"Transfer-Encoding: chunked\r\n\r\n");
        for chunk in body.chunks(4096) {
            head.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
            head.extend_from_slice(chunk);
            head.extend_from_slice(b"\r\n");
        }
        head.extend_from_slice(b"0\r\n\r\n");
        self.exchange(head).await
    }

    fn head(&self, method: &str, path: &str, content_type: Option<&str>) -> Vec<u8> {
        let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n", self.address).into_bytes();
        if let Some(content_type) = content_type {
            head.extend_from_slice(format!("Content-Type: {content_type}\r\n").as_bytes());
        }
        for (name, value) in &self.headers {
            head.extend_from_slice(name.as_bytes());
            head.extend_from_slice(b": ");
            head.extend_from_slice(value);
            head.extend_from_slice(b"\r\n");
        }
        head
    }

    async fn exchange(&self, request: Vec<u8>) -> Reply {
        let mut stream = tokio::net::TcpStream::connect(self.address).await.expect("a connection to the test server");
        stream.write_all(&request).await.expect("the request is sent");
        let mut raw = Vec::new();
        // The server may close before it read the whole body (413); the answer is read all the same.
        let _ = stream.read_to_end(&mut raw).await;
        Reply::parse(&raw)
    }
}

/// An answer of the test server.
#[derive(Debug, Clone)]
pub struct Reply {
    /// The status.
    pub status: u16,
    /// The headers, with names in lower case.
    pub headers: Vec<(String, String)>,
    /// The body, with chunks joined.
    pub body: Vec<u8>,
}

impl Reply {
    fn parse(raw: &[u8]) -> Reply {
        let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or_else(|| panic!("no answer head: {raw:?}"));
        let head = String::from_utf8_lossy(&raw[..split]).into_owned();
        let mut lines = head.split("\r\n");
        let status = lines.next().and_then(|line| line.split(' ').nth(1)).and_then(|code| code.parse().ok()).expect("a status line");
        let headers: Vec<(String, String)> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
            .collect();
        let rest = &raw[split + 4..];
        let chunked = headers.iter().any(|(name, value)| name == "transfer-encoding" && value.eq_ignore_ascii_case("chunked"));
        let body = if chunked { dechunk(rest) } else { rest.to_vec() };
        Reply { status, headers, body }
    }

    /// The first header `name` (lower case).
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(found, _)| found == name).map(|(_, value)| value.as_str())
    }

    /// The body as JSON.
    ///
    /// # Panics
    ///
    /// When the body is not JSON.
    #[must_use]
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&self.body)))
    }
}

fn dechunk(mut rest: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    while let Some(end) = rest.windows(2).position(|w| w == b"\r\n") {
        let size = usize::from_str_radix(String::from_utf8_lossy(&rest[..end]).trim(), 16).unwrap_or(0);
        if size == 0 {
            break;
        }
        let start = end + 2;
        body.extend_from_slice(&rest[start..(start + size).min(rest.len())]);
        rest = rest.get(start + size + 2..).unwrap_or_default();
    }
    body
}

/// The shifted clock of the binary `ferrobase-test` (plan Task 16): the one type of `ferrobase-data` (ruling 36 of 3b).
/// Wrap it in [`WallTimer`](ferrobase_sync::time::WallTimer) to get a timer: a relative wait stays on the monotonic
/// clock, and a wait for a point of time ends at its next step after a move.
pub use ferrobase_data::ShiftedClock;

/// The test routes, with the feature `test-routes`.
#[cfg(feature = "test-routes")]
fn test_routes() -> axum::Router<HttpState> {
    echo::routes()
}

/// No test route: the feature `test-routes` is off.
#[cfg(not(feature = "test-routes"))]
fn test_routes() -> axum::Router<HttpState> {
    axum::Router::new()
}

/// The test route `POST /api/auth/_test/echo` (feature `test-routes`).
#[cfg(feature = "test-routes")]
mod echo {
    use axum::{Json, Router, extract::State, routing::post};
    use serde::Deserialize;
    use serde_json::{Value, json};

    use crate::{
        AuthResult,
        http::{
            HttpState,
            address::stored,
            guard::{Bearer, ClientInfo, JsonBody, UlidId, limit_text},
        },
    };

    /// The two paths of the test route, and the route that calls `Auth::bearer`.
    pub(super) fn routes() -> Router<HttpState> {
        Router::new()
            .route("/_test/echo", post(echo))
            .route("/_test/echo/{id}", post(echo_id))
            .route("/_test/whoami", post(whoami))
            .route("/_test/step", post(step))
    }

    /// `POST /api/auth/_test/step`: a `step` route (spec 19.3) for the tests of step-up: `Auth::bearer`, then
    /// `Auth::require_step_up`.
    async fn step(State(state): State<HttpState>, bearer: Bearer) -> AuthResult<Json<Value>> {
        let caller = state.auth.bearer(bearer.0.as_ref().map(crate::http::guard::BearerToken::expose)).await?;
        let session = caller.session.clone();
        state.auth.blocking(move |auth| auth.require_step_up(&caller)).await?;
        Ok(Json(json!({"session": session})))
    }

    /// `POST /api/auth/_test/whoami`: the caller of the bearer token, as `Auth::bearer` finds it.
    async fn whoami(State(state): State<HttpState>, bearer: Bearer) -> AuthResult<Json<Value>> {
        let caller = state.auth.bearer(bearer.0.as_ref().map(crate::http::guard::BearerToken::expose)).await?;
        Ok(Json(json!({"user": caller.user.as_str(), "session": caller.session, "kind": caller.kind.as_str()})))
    }

    /// The body of the test route.
    #[derive(Deserialize)]
    struct EchoBody {
        name: String,
        password: Option<String>,
        /// Any text, to make a body of a given size.
        #[serde(default)]
        note: Option<String>,
    }

    /// `POST /api/auth/_test/echo`: it stands for the routes of later tasks. It takes a bearer, the client, and a JSON
    /// body with `name` (at most 1024 bytes) and `password` (at most 256 bytes), and answers what it read.
    async fn echo(bearer: Bearer, client: ClientInfo, JsonBody(body): JsonBody<EchoBody>) -> AuthResult<Json<Value>> {
        answer(None, &bearer, &client, &body)
    }

    /// `POST /api/auth/_test/echo/{id}`: as [`echo`], with a ULID in the path.
    async fn echo_id(
        UlidId(id): UlidId,
        bearer: Bearer,
        client: ClientInfo,
        JsonBody(body): JsonBody<EchoBody>,
    ) -> AuthResult<Json<Value>> {
        answer(Some(id), &bearer, &client, &body)
    }

    fn answer(id: Option<String>, bearer: &Bearer, client: &ClientInfo, body: &EchoBody) -> AuthResult<Json<Value>> {
        limit_text("name", &body.name, 1024)?;
        if let Some(password) = &body.password {
            limit_text("password", password, 256)?;
        }
        Ok(Json(json!({
            "name": body.name,
            "id": id,
            "clientAddress": client.ip.to_string(),
            "storedAddress": stored(client.ip),
            "userAgent": client.user_agent,
            "browser": client.browser,
            "bearer": bearer.0.is_some(),
            "noteBytes": body.note.as_ref().map_or(0, String::len),
        })))
    }
}
